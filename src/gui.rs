//! Desktop editor (egui). Layout: account tree on the left, a table of the selected
//! level in the middle, the inspector of the focused entity on the right, and the log
//! / last results at the bottom. Network work runs on a background thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Sense, TextEdit, Ui};
use egui_extras::{Column, TableBuilder};
use serde_json::{Value, json};

use crate::api::{self, AdAccountInfo, Graph, TokenInfo};
use crate::settings::{AppSettings, Theme};
use crate::library::{self, AudienceUse, CustomerList, LibOp, Library, PixelStats, text};
use crate::session::{self, FavKind, Favorite, Session, Tab, TabView};
use crate::theme::{self, BtnKind, PanelKind, Skin};
use crate::edit::{self, Case, TextLayout, TextSlot};
use crate::history::History;
use crate::insights::{self, ChartMetric, Level, Metrics, Period};
use crate::model::{self, Entity, FieldSpec, FieldType, FileStamp, Kind, OnDisk, PullOptions, SaveOutcome, Workspace};
use crate::sync::{self, Op, Outcome, PullReport, RunReport};
use crate::thumbs::{ThumbView, Thumbs};
use crate::view::{self, Media, RowShow, SortSpec, TreeShow, TreeSort, ViewSettings};
use crate::{csv_io, token};

mod adset;
mod analytics;
mod datetime;
mod keys;
mod push;
mod status;

use keys::{Cmd, Move};

// Text colors come from the theme's palette, which keeps them readable on that
// theme's backgrounds (see theme::Palette).
fn gray() -> Color32 {
    theme::palette().weak
}
fn green() -> Color32 {
    theme::palette().ok
}
fn amber() -> Color32 {
    theme::palette().warn
}
fn red() -> Color32 {
    theme::palette().bad
}
fn blue() -> Color32 {
    theme::palette().accent
}

/// A status color inside a table cell. On a selected row egui sets the row's text
/// color (white on a dark selection), and the status colors would not show on it.
fn cell_color(ui: &Ui, c: Color32) -> Color32 {
    ui.visuals().override_text_color.unwrap_or(c)
}

/// The editor's id on the Linux desktop: Wayland's app id and X11's window class. It is
/// the name of packaging/linux/meta-ads-editor.desktop, which gives the dock its name and
/// icon (Wayland ignores the icon a window sets).
pub const APP_ID: &str = "meta-ads-editor";

/// `account`: open (or download) this account. `focus`: entity id to select.
pub fn run(account: Option<String>, focus: Option<String>) -> eframe::Result<()> {
    crate::crash::install();
    let options = eframe::NativeOptions {
        viewport: window_with_icon()
            .with_title("Meta Ads Offline Editor")
            // Linux: the dock matches the window to meta-ads-editor.desktop (its name and
            // icon) by this id. Windows and macOS ignore it.
            .with_app_id(APP_ID)
            .with_inner_size([1480.0, 900.0])
            .with_min_inner_size([960.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Meta Ads Offline Editor",
        options,
        Box::new(move |cc| {
            let mut app = EditorApp::new(cc, account);
            if let Some(f) = focus {
                app.focus_entity(&f);
            }
            Ok(Box::new(app))
        }),
    )
}

// ---------------------------------------------------------------------------
// Background jobs
// ---------------------------------------------------------------------------

enum JobMsg {
    Log(String),
    Graph(Graph),
    Accounts(Result<Vec<AdAccountInfo>, String>),
    Pulled(Result<Box<(Workspace, PullReport)>, String>),
    Checked(Result<RunReport, String>),
    /// The account pushed, its report, and the file as the push left it.
    Pushed(Result<Box<(Workspace, RunReport, OnDisk)>, String>),
}

/// Writes the workspace on a background thread, so autosave never freezes the UI.
/// Only the newest snapshot of each file is written; `flush` waits until it is on disk.
///
/// Another program can save the same file: an AI agent through `mae mcp`, or `mae`. A
/// save never writes over that: when the file is no longer as this window last read or
/// wrote it, the saver reports `Changed`, and the window merges the file in
/// (`check_disk`) and saves again.
struct Saver {
    tx: Sender<SaveMsg>,
    events: Receiver<SaveEvent>,
    /// For events of saves made on this thread once the saver thread is gone.
    ev_tx: Sender<SaveEvent>,
    told_gone: std::cell::Cell<bool>,
    /// Saves queued and not finished yet.
    queued: Arc<AtomicUsize>,
}

enum SaveMsg {
    Save(PathBuf, Box<Workspace>),
    Flush(Sender<()>),
    /// The file is as this stamp now (just read, or merged): later saves are checked
    /// against it, and a save of it queued before was made from older content.
    Known(PathBuf, Option<FileStamp>),
}

/// What the saver reports back.
enum SaveEvent {
    Error(String),
    /// Written: the file now holds this workspace.
    Saved(FileStamp, Box<Workspace>),
    /// Not written: another program saved the file since this window read or wrote it.
    Changed(PathBuf),
}

impl Saver {
    fn new() -> Self {
        let (tx, rx) = channel::<SaveMsg>();
        let (ev_tx, events) = channel();
        let thread_tx = ev_tx.clone();
        let queued = Arc::new(AtomicUsize::new(0));
        let done = queued.clone();
        std::thread::spawn(move || {
            let mut known: HashMap<PathBuf, Option<FileStamp>> = HashMap::new();
            while let Ok(first) = rx.recv() {
                // Collapse a burst of saves into the newest one of each file.
                let mut pending = vec![first];
                while let Ok(m) = rx.try_recv() {
                    pending.push(m);
                }
                let mut latest: Vec<(PathBuf, Workspace)> = Vec::new();
                let mut flushes = Vec::new();
                let mut saves = 0;
                for m in pending {
                    match m {
                        SaveMsg::Save(p, w) => {
                            saves += 1;
                            latest.retain(|(q, _)| *q != p);
                            latest.push((p, *w));
                        }
                        SaveMsg::Flush(ack) => flushes.push(ack),
                        SaveMsg::Known(p, s) => {
                            latest.retain(|(q, _)| *q != p);
                            known.insert(p, s);
                        }
                    }
                }
                for (p, w) in latest {
                    let expected = known.get(&p).copied().flatten();
                    let ev = match w.save_unless_changed(&p, expected) {
                        Ok(SaveOutcome::Written(stamp)) => {
                            known.insert(p, Some(stamp));
                            SaveEvent::Saved(stamp, Box::new(w))
                        }
                        Ok(SaveOutcome::Changed) => SaveEvent::Changed(p),
                        Err(e) => SaveEvent::Error(format!("Save failed: {e:#}")),
                    };
                    let _ = thread_tx.send(ev);
                }
                done.fetch_sub(saves, Ordering::SeqCst);
                for ack in flushes {
                    let _ = ack.send(());
                }
            }
        });
        Saver { tx, events, ev_tx, told_gone: std::cell::Cell::new(false), queued }
    }

    /// Queue a save. Copying the workspace is cheap (entities share their data).
    fn save(&self, path: PathBuf, ws: Workspace) {
        self.queued.fetch_add(1, Ordering::SeqCst);
        let Err(std::sync::mpsc::SendError(SaveMsg::Save(path, ws))) = self.tx.send(SaveMsg::Save(path, Box::new(ws))) else { return };
        self.queued.fetch_sub(1, Ordering::SeqCst);
        // The saver thread is gone (it panicked, see crash.log): save here instead.
        if !self.told_gone.replace(true) {
            let _ = self.ev_tx.send(SaveEvent::Error(format!(
                "The background saver stopped; saving directly. Report: {}",
                crate::crash::log_path().display()
            )));
        }
        let ev = match ws.save(&path).map(|()| FileStamp::of(&path)) {
            Ok(Some(stamp)) => SaveEvent::Saved(stamp, ws),
            Ok(None) => return,
            Err(e) => SaveEvent::Error(format!("Save failed: {e:#}")),
        };
        let _ = self.ev_tx.send(ev);
    }

    /// The file is as `stamp` now: check later saves against it.
    fn known(&self, path: PathBuf, stamp: Option<FileStamp>) {
        let _ = self.tx.send(SaveMsg::Known(path, stamp));
    }

    /// No save is waiting or being written.
    fn idle(&self) -> bool {
        self.queued.load(Ordering::SeqCst) == 0
    }

    /// Wait (up to a few seconds) until every queued save is written.
    fn flush(&self) {
        let (ack_tx, ack_rx) = channel();
        if self.tx.send(SaveMsg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(10));
        }
    }
}

/// Results of small background tasks that do not block the UI.
enum AuxMsg {
    OpenUrl(String),
    Status(String),
    Graph(Graph),
    /// Result of testing the token: (info, where it came from, masked token).
    Token(Result<(TokenInfo, String, String), String>),
    /// Meta answered a token check: kept, so the next start need not ask again.
    TokenChecked(crate::settings::TokenCheck),
    TokenSaved(Result<(), String>),
    TokenDeleted(Result<(), String>),
    /// "Log in with Facebook" finished: the token is stored. `Ok(note)` says why it
    /// stayed short-lived, if it did.
    LoginDone(Result<Option<String>, String>),
    /// Pixels, conversions and audiences downloaded again.
    /// (account id, result)
    Library(String, Result<Library, String>),
    PixelStats(String, Result<PixelStats, String>),
    AudienceDetails(String, Result<crate::model::Obj, String>),
    /// A library write finished (create, rename, delete): its sentence for the log, and
    /// the list it changed.
    LibDone(Result<(String, library::Part), String>),
    /// An Instagram account's @username: (account id, result).
    InstagramName(String, Result<String, String>),
    /// The pages an ad account can advertise as: (ad account, result).
    Identities(String, Result<Vec<sync::PromotePage>, String>),
    /// The account's newest images and videos: (ad account, items and image details).
    MediaLibrary(String, Result<sync::MediaLibrary, String>),
    /// Places or detailed targeting found: the request, the search, its result.
    TargetingFound { req: u64, key: crate::targeting::SearchKey, result: Result<Vec<crate::targeting::Found>, String> },
    /// Analytics mode: the numbers of one level in a period (account, period key, level),
    /// read with that API version.
    Numbers { account: String, period: String, level: Level, rows: insights::Rows, version: String },
    /// A round of reading numbers ended (its key), with the first error and why it
    /// failed (`ReadFailure`).
    NumbersDone { key: String, error: Option<String>, why: ReadFailure },
    /// One item's numbers step by step (account, period key, item id or the account).
    Daily { account: String, period: String, id: String, result: Result<insights::Daily, String>, why: ReadFailure, version: String },
}

/// Why reading numbers failed, which decides when they are read again by themselves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReadFailure {
    /// Anything else: again after 1, 2, 4, 8 minutes, then every 15.
    #[default]
    Other,
    /// Meta's rate limit: after 15 minutes.
    Limited,
    /// The token is expired or revoked: not until it changes (⟳ still tries).
    Token,
}

impl ReadFailure {
    fn of(e: &api::GraphError) -> ReadFailure {
        if e.is_rate_limit() {
            ReadFailure::Limited
        } else if e.api().is_some_and(api::ApiError::is_token_problem) {
            ReadFailure::Token
        } else {
            ReadFailure::Other
        }
    }
}

/// "Log in with Facebook" waiting for the browser: the listener Meta's answer comes back
/// to, and the PKCE verifier that proves this editor started the login.
struct LoginFlow {
    bridge: crate::bridge::Bridge,
    pkce: crate::login::Pkce,
    cfg: crate::login::LoginConfig,
    /// Meta's login dialog, to open again.
    url: String,
}

struct Job {
    label: String,
    rx: Receiver<JobMsg>,
    started: Instant,
    /// The job saves the workspace as it goes (push): if it dies, reload from disk.
    reload_on_crash: bool,
}

/// The account's newest images and videos, read when the media picker asks.
enum MediaLib {
    Loading,
    Ready(Vec<crate::media::LibItem>),
    Failed(String),
}

/// The pages an ad account can advertise as, with their Instagram accounts.
enum Identities {
    Loading,
    Ready(Vec<sync::PromotePage>),
    Failed(String),
}

/// The levels the editor shows, as Ads Manager does: a creative is part of its ad.
const LEVELS: [Kind; 3] = [Kind::Campaign, Kind::AdSet, Kind::Ad];

/// Screens at least this tall (in points) start with the Log panel open: a desktop's
/// 1080, not a laptop's 720–900.
const TALL_SCREEN: f32 = 1000.0;

/// What can be discarded at once (Push ▾ and the discard window): a name, and the kinds
/// of items whose changes it ticks. A creative's change counts as its ad's.
const DISCARD_GROUPS: [(&str, &[Kind]); 4] = [
    ("All changes", &[Kind::Campaign, Kind::AdSet, Kind::Ad, Kind::Creative]),
    ("Campaigns", &[Kind::Campaign]),
    ("Ad sets", &[Kind::AdSet]),
    ("Ads", &[Kind::Ad, Kind::Creative]),
];

/// A level saved by an older version, when creatives had their own: they open as ads.
fn shown_level(k: Kind) -> Kind {
    if k == Kind::Creative { Kind::Ad } else { k }
}

/// Things the UI asks for while drawing; applied after the frame's widgets.
enum Act {
    Focus { id: String, row: Option<usize> },
    /// A campaign or ad set clicked in the tree (None: "All campaigns"); Ctrl adds or
    /// removes it.
    TreePick(Option<String>),
    /// Clear what is selected at one level ("N selected ✖").
    ClearSelection(Kind),
    SetField(String, &'static str, Option<Value>),
    RevertField(String, &'static str),
    /// An ad's texts (kept in its creative; the ad gets its own copy on the first edit).
    SetAdTexts { ad: String, slot: TextSlot, values: Vec<String>, structural: bool },
    /// A field of an ad's creative (URL parameters, specs), set or put back as on Meta.
    SetCreativeField(String, &'static str, Option<Value>),
    RevertCreativeField(String, &'static str),
    /// The ad takes the content of another ad.
    CopyContent { ad: String, from: String },
    Status(Vec<String>, &'static str),
    Delete(Vec<String>),
    Revert(Vec<String>),
    RevertAll,
    Duplicate(Vec<String>, bool),
    NewCampaign,
    NewAdSet(String),
    NewAd(String),
    ScaleBudget(Vec<String>, f64),
    SetBudget(Vec<String>, String),
    Rename(Vec<String>),
    ExportCsv { kind: Kind, only: Option<Vec<String>> },
    ImportCsv(Kind),
    /// Rows pasted as text (Import from text, Make multiple changes, Ctrl+V of rows
    /// from a spreadsheet).
    ImportText { kind: Kind, text: String },
    /// Ctrl+V of what Ctrl+C / Ctrl+X took: copies in the selected campaigns or ad sets.
    Paste(Clip),
    Pull,
    /// Validate with Meta: every change, or with `only` the upload window's ticked items.
    Check { only: Option<HashSet<String>> },
    OpenPush,
    /// Push what the upload window has ticked.
    Push,
    /// Open the discard window with the changes of these kinds ticked (a group of
    /// `DISCARD_GROUPS`).
    OpenDiscard(&'static [Kind]),
    /// Throw away the changes of these rows; `all`: every change, those the plan does not
    /// list too (inside an item that is deleted on push).
    Discard { ids: Vec<String>, all: bool },
    /// Open a downloaded account: (account, in a new tab).
    OpenAccount(String, bool),
    /// Download (or refresh) an account, then show it: (account, in a new tab).
    Download(String, bool),
    SwitchTab(usize),
    NewTab(NewTab),
    CloseTab(usize),
    CloseOtherTabs(usize),
    MoveTab(usize, isize),
    /// Custom tab name (None = automatic title).
    RenameTab(usize, Option<String>),
    /// Open a favorite: (index, in a new tab).
    OpenFavorite(usize, bool),
    AddFavorite(FavKind),
    /// Replace a favorite with the current selection or filters.
    UpdateFavorite(usize),
    RenameFavorite(usize, String),
    MoveFavorite(usize, isize),
    DeleteFavorite(usize),
    /// Stop limiting the tab to a favorite's items.
    ClearOnly,
    LoadAccounts,
    Save,
    /// Open Meta's own preview of an ad/creative in the browser (ad_format).
    MetaPreview(String, &'static str),
    /// Show an entity in the main window.
    Reveal(String),
    /// Include/exclude/remove an audience in the ad sets selected in the main window.
    AudienceUse { id: String, name: String, mode: AudienceUse },
    LibRefresh,
    /// Read one list of the library again (after a change to it).
    LibRefreshPart(library::Part),
    PixelStats(String),
    AudienceDetails(String),
    LibOp(LibOp),
    /// Look up an Instagram account's @username (once per session).
    InstagramName(String),
    /// List the pages the open ad account can advertise as (once per session).
    LoadIdentities,
    /// Run an ad as a page, with that page's Instagram account (None: use the page).
    SetPage { ad: String, page: String, instagram: Option<String> },
    /// The Instagram account an ad runs with (None: Instagram shows the page).
    SetInstagram { ad: String, instagram: Option<String> },
    /// Page and Instagram account back to what the ad has on Meta.
    RevertIdentity(String),
    /// An image or video on one line of an ad's media (rule None: every placement).
    SetAdMedia { ad: String, rule: Option<usize>, media: crate::media::MediaRef },
    /// "Different media for Stories & Reels".
    SplitAdMedia(String),
    /// Read the open account's newest images and videos (once per session).
    LoadMediaLibrary,
    /// Search Meta for places or detailed targeting for an ad set's Targeting.
    TargetingSearch { adset: String, what: crate::targeting::SearchWhat, query: String },
    /// Edit mode (false: the settings) or Analytics mode (true: the numbers).
    SetAnalytics(bool),
    /// The period Analytics mode shows.
    SetPeriod(Period),
    /// Read the numbers again now (⟳, F5).
    RefreshNumbers,
}

/// The editor's icon, on its main window and its tool windows: the logo (assets/logo.svg, a
/// white M whose first stroke is a green check, on a glossy blue tile), at 64 px, which
/// Windows scales down well for the title bar and the taskbar. The .exe files carry the
/// same logo at 16 to 256 px (build.rs).
fn app_icon() -> std::sync::Arc<egui::IconData> {
    static ICON: std::sync::OnceLock<std::sync::Arc<egui::IconData>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let img = image::load_from_memory_with_format(include_bytes!("../assets/logo-64.png"), image::ImageFormat::Png)
            .expect("assets/logo-64.png is a PNG")
            .into_rgba8();
        let (width, height) = img.dimensions();
        std::sync::Arc::new(egui::IconData { rgba: img.into_raw(), width, height })
    })
    .clone()
}

/// A new window with the editor's icon. Not on a Mac: there the window icon is the Dock's,
/// and eframe would put this 64 px picture over the app bundle's own icon (Assets.car and
/// assets/mae.icns, sharp at every size). There the icon is the empty one, which tells
/// eframe to leave the Dock alone: with none at all it puts egui's own logo in the Dock.
fn window_with_icon() -> egui::ViewportBuilder {
    let builder = egui::ViewportBuilder::default();
    if cfg!(target_os = "macos") {
        builder.with_icon(std::sync::Arc::new(egui::IconData::default()))
    } else {
        builder.with_icon(app_icon())
    }
}

/// Tools that open in their own window, beside the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Events,
    Audiences,
}

impl Tool {
    fn viewport(self) -> egui::ViewportId {
        egui::ViewportId::from_hash_of(match self {
            Tool::Events => "mae-events-manager",
            Tool::Audiences => "mae-audiences",
        })
    }

    fn title(self) -> &'static str {
        match self {
            Tool::Events => "Events Manager",
            Tool::Audiences => "Audiences",
        }
    }

    fn size(self) -> [f32; 2] {
        match self {
            Tool::Events => [1000.0, 680.0],
            Tool::Audiences => [1120.0, 700.0],
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum NewTab {
    /// The active tab's account, all campaigns.
    SameAccount,
    /// A copy of the active tab.
    Duplicate,
}

/// What the tab strip shows for a tab.
struct TabInfo {
    title: String,
    tip: String,
    active: bool,
    pending: usize,
}

#[derive(Default)]
struct NewConversion {
    name: String,
    pixel: String,
    event: String,
    url: String,
    category: String,
    value: String,
}

#[derive(Default)]
struct EventsUi {
    tab: u8,
    pixel: Option<String>,
    conversion: Option<String>,
    loading: HashSet<String>,
    errors: HashMap<String, String>,
    /// Pixels whose activity was loaded automatically this session.
    auto: HashSet<String>,
    new_conv: Option<NewConversion>,
    rename: Option<(String, String)>,
    confirm_delete: Option<String>,
}

enum NewAudience {
    Website { name: String, pixel: String, who: u8, event: String, url: String, days: u32, prefill: bool },
    Lookalike { name: String, origin: String, country: String, percent: u32 },
    CustomerList { name: String, description: String, file: Option<PathBuf>, preview: Option<Result<CustomerList, String>> },
}

/// Which row of a table the pointer is over, found by position. egui_extras highlights
/// the row whose `Response::hovered` was set in the previous frame, but that flag goes to
/// the label or button under the pointer rather than to the row, and the highlight
/// waited for the next mouse event: rows blinked. This highlights the row under the
/// pointer and asks for the frame that shows it.
struct RowHover {
    /// The row highlighted this frame.
    shown: Option<usize>,
    /// The row under the pointer, found while drawing this frame.
    next: Option<usize>,
    /// Where the rows can be seen: below the header, inside the table's area.
    body: egui::Rect,
}

impl Default for RowHover {
    fn default() -> Self {
        RowHover { shown: None, next: None, body: egui::Rect::NOTHING }
    }
}

impl RowHover {
    /// Before the table, with the `Ui` it is drawn in and the height of its header.
    fn start(&mut self, ui: &Ui, header: f32) {
        self.next = None;
        let mut body = ui.clip_rect();
        body.min.y = body.min.y.max(ui.cursor().top() + header);
        self.body = body;
    }

    /// Whether to highlight this row (call before adding its cells).
    fn is(&self, row: usize) -> bool {
        self.shown == Some(row)
    }

    /// After a row's cells: note the row if the pointer is over it, and not over a menu
    /// or window on top of the table (`layer_id_at` knows only those floating layers:
    /// over a panel it gives None).
    fn check(&mut self, row: usize, r: &egui::Response) {
        if let Some(p) = r.ctx.pointer_hover_pos()
            && self.body.contains(p)
            && r.rect.contains(p)
            && r.ctx.layer_id_at(p).is_none_or(|l| l == r.layer_id)
        {
            self.next = Some(row);
        }
    }

    /// After the table: when the row under the pointer changed, draw again at once.
    fn finish(&mut self, ctx: &egui::Context) {
        if self.next != self.shown {
            self.shown = self.next;
            ctx.request_repaint();
        }
    }
}

#[derive(Default)]
struct AudiencesUi {
    /// The row under the pointer in the list.
    hover: RowHover,
    search: String,
    filter: String,
    /// Column and descending.
    sort: Option<(usize, bool)>,
    selected: Option<String>,
    /// Audiences whose rule is loading / was requested this session / failed.
    loading: HashSet<String>,
    requested: HashSet<String>,
    errors: HashMap<String, String>,
    new: Option<NewAudience>,
    rename: Option<(String, String)>,
    confirm_delete: Option<String>,
}

#[derive(Default)]
struct BulkState {
    budget: String,
    find: String,
    replace: String,
    prefix: String,
    suffix: String,
    /// Capitalization applied with the rename (back to "as it is" after each use).
    case: Case,
}

/// What Ctrl+C or Ctrl+X took, for Ctrl+V.
#[derive(Clone)]
struct Clip {
    account: String,
    kind: Kind,
    ids: Vec<String>,
    /// Cut: the paste moves them (copies made there, these deleted on push).
    cut: bool,
    /// What went to the system clipboard. A paste of this same text pastes the items;
    /// other text is rows from somewhere else, to import.
    text: String,
}

/// A menu of the selection bar opened from the keyboard (Ctrl+H, Ctrl+B…), with the box
/// it puts the cursor in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenMenu {
    Rename(RenameBox),
    Budget,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameBox {
    Find,
    Suffix,
    Case,
}

/// Pasted rows as read: (column names, the first rows, how many rows there are).
type PastedTable = (Vec<String>, Vec<Vec<String>>, usize);

/// Import from text (Ctrl+Shift+I) and Make multiple changes (Ctrl+Shift+B): rows
/// pasted from a spreadsheet, or copied in the editor.
#[derive(Default)]
struct PasteImport {
    open: bool,
    title: &'static str,
    text: String,
    table: Option<Result<PastedTable, String>>,
    /// The level the column names point to (the import takes that one).
    found: Option<Kind>,
    /// The level picked when the column names do not tell.
    kind: Option<Kind>,
    /// Why the last import did not run.
    error: Option<String>,
}

impl PasteImport {
    fn set_text(&mut self, text: String) {
        self.table = (!text.trim().is_empty()).then(|| {
            csv_io::parse_table(&text).map(|(h, rows)| {
                let n = rows.len();
                (h, rows.into_iter().take(6).collect(), n)
            })
            .map_err(|e| e.to_string())
        });
        self.found = csv_io::detect_kind_text(&text).ok();
        self.text = text;
    }
}

/// What the upload window shows: the plan, as the push would run it now, and as a tree.
struct PushPreview {
    notes: Vec<String>,
    ops: Vec<Op>,
    ws: Workspace,
    tree: Vec<push::Node>,
    /// `EditorApp::rev` it was made at: a change since then makes it again.
    rev: u64,
}

impl PushPreview {
    fn new(ws: &Workspace, rev: u64) -> PushPreview {
        let mut preview = ws.clone();
        let notes = sync::normalize_creative_forks(&mut preview);
        let ops = sync::plan(&preview);
        let tree = push::tree(&preview, &ops);
        PushPreview { notes, ops, ws: preview, tree, rev }
    }

    /// The changes as they are, for the discard window: without the push's own step that
    /// turns an edited creative into a new one, so every row is an item of `ws` itself.
    fn plain(ws: &Workspace, rev: u64) -> PushPreview {
        let ops = sync::plan(ws);
        let tree = push::tree(ws, &ops);
        PushPreview { notes: Vec::new(), ops, ws: ws.clone(), tree, rev }
    }

    /// Still what a push of `ws` would send.
    fn current(&self, ws: &Workspace, rev: u64) -> bool {
        self.rev == rev && self.ws.account.id == ws.account.id
    }
}

struct LastRun {
    title: String,
    report: RunReport,
}

pub struct EditorApp {
    ws: Option<Workspace>,
    path: Option<PathBuf>,
    dirty: bool,
    last_change: Instant,
    /// Bumped on every change (row cache).
    rev: u64,
    level: Kind,
    search: String,
    /// Columns, sort and quick filters (saved in view.json).
    view: ViewSettings,
    /// Filter typed under each column header, per level.
    col_filters: HashMap<(Kind, String), String>,
    stats: view::Stats,
    stats_rev: u64,
    tree_search: String,
    /// Rows of the current level before the quick/column filters (for "N of M").
    rows_total: usize,
    selected: HashSet<String>,
    anchor: Option<usize>,
    focus: Option<String>,
    /// Text being edited in the inspector, keyed by "id|field".
    buffers: HashMap<String, String>,
    buffer_errors: HashMap<String, String>,
    rows: Vec<String>,
    rows_key: Option<u64>,
    acts: Vec<Act>,
    job: Option<Job>,
    graph: Option<Graph>,
    /// The last client, kept when `graph` is dropped for a new token: the next one
    /// carries on what it knew about Meta's limits (`Graph::with_token`).
    graph_base: Option<Graph>,
    log: Vec<String>,
    show_open: bool,
    local_list: Vec<(PathBuf, model::Account, Option<String>, usize)>,
    /// The ad accounts the token can see, as last read (kept for the session: "⟳ Reload"
    /// reads them again).
    remote_accounts: Option<Result<Vec<AdAccountInfo>, String>>,
    /// The Facebook user whose accounts those are (a token of someone else drops them).
    remote_accounts_user: Option<String>,
    account_filter: String,
    pull_archived: bool,
    pull_campaigns: String,
    show_push: bool,
    push_preview: Option<PushPreview>,
    /// Items unticked in the upload window: their changes stay for a later push. Kept
    /// while the editor runs.
    push_skip: HashSet<String>,
    push_force: bool,
    /// The discard window (Push ▾ → Discard changes): its tree, and the rows ticked to go.
    show_discard: bool,
    discard_preview: Option<PushPreview>,
    discard_pick: HashSet<String>,
    last_run: Option<LastRun>,
    bottom_tab: u8,
    /// The Log / Results panel shows in full; folded, only its line (with the status).
    bottom_open: bool,
    /// The screen's size in points, once the system said it (`fit_window`).
    screen: Option<egui::Vec2>,
    /// Startup: frames spent waiting for the screen's size; None once done.
    fit_frames: Option<u8>,
    bulk: BulkState,
    status: String,
    title: String,
    thumbs: Thumbs,
    /// Which image/video of a creative the preview shows.
    media_sel: HashMap<String, usize>,
    aux_tx: Sender<AuxMsg>,
    aux_rx: Receiver<AuxMsg>,
    settings: AppSettings,
    /// Hand-painted theme (Aero), `None` for egui's own light/dark.
    skin: Option<Skin>,
    show_settings: bool,
    /// The welcome / connect screen: shown on first run, after logging out, or from the
    /// File menu. It hosts the browser bridge and the paste box.
    show_welcome: bool,
    /// While connecting from the welcome screen, the localhost listener waiting for a
    /// token from the browser (see `bridge`).
    bridge: Option<crate::bridge::Bridge>,
    /// "Log in with Facebook" waiting for the browser (see `login`).
    login: Option<LoginFlow>,
    /// The login came back and the token is being fetched and stored.
    login_finishing: bool,
    /// Why the last Facebook login failed, shown on its card.
    login_error: Option<String>,
    /// Settings: your own Meta app's secret, typed in to store it.
    app_secret_input: String,
    /// The welcome screen shows the bookmark and paste ways under the Facebook login.
    welcome_more: bool,
    /// The token's expiry was checked once at startup (for the "login ends soon" button).
    startup_token_checked: bool,
    /// The raw token last brought in for this session (bridge or paste), kept so the
    /// welcome screen can offer to save it in the password store.
    pending_token: Option<String>,
    /// On the welcome screen while already connected: show the "use a different token"
    /// controls anyway.
    welcome_switch: bool,
    token_input: String,
    token_check: Option<Result<(TokenInfo, String, String), String>>,
    token_busy: bool,
    confirm_delete_token: bool,
    cache_size: Option<u64>,
    workspace_count: Option<usize>,
    saver: Saver,
    /// Each account in memory as last read from or written to its file. Another program
    /// (an AI agent through `mae mcp`, or `mae`) may save the file too: what it changed
    /// is merged in (`check_disk`) instead of being written over.
    on_disk: HashMap<String, OnDisk>,
    /// When the active account's file was last looked at.
    disk_check: Instant,
    /// The saver found the active account's file changed by another program: look now.
    disk_changed: bool,
    show_events: bool,
    show_audiences: bool,
    events_ui: EventsUi,
    audiences_ui: AudiencesUi,
    /// A library download or write in progress (label).
    lib_busy: Option<String>,
    /// Account whose library was downloaded automatically this session (once).
    lib_auto: Option<String>,
    /// Open tabs. The active tab's view lives in the fields above (level, scope,
    /// selection, filters); `tabs[active_tab].view` is refreshed from them when needed.
    tabs: Vec<Tab>,
    active_tab: usize,
    /// Accounts shown by other tabs, kept in memory (saved when they were parked).
    parked: HashMap<String, (Workspace, Option<PathBuf>)>,
    /// Favorite items the active tab is limited to, and the favorite's name.
    only: Vec<String>,
    only_name: String,
    /// (key, campaigns, ad sets) of `only`, for the tree.
    only_tree: Option<(u64, HashSet<String>, HashSet<String>)>,
    favorites: Vec<Favorite>,
    /// Name typed in the "Add to favorites" menu.
    fav_name: String,
    /// Rename dialogs: (index, text being typed).
    fav_rename: Option<(usize, String)>,
    tab_rename: Option<(usize, String)>,
    /// Accounts window: open accounts in a new tab.
    open_in_new_tab: bool,
    /// Account being downloaded to show in a new tab.
    pending_new_tab: Option<String>,
    /// When the open tabs were last compared with session.json.
    session_check: Instant,
    /// session.json / favorites.json could not be read at start and are still in
    /// place: they are not written until the editor restarts.
    session_hold: bool,
    favorites_hold: bool,
    /// The latest targeting search of Properties.
    tsearch: adset::Search,
    /// Instagram usernames asked this session: None while asking, Some(error) if it failed.
    ig_lookup: HashMap<String, Option<String>>,
    /// Pages each ad account can advertise as, asked once per session (the first time an
    /// ad's page or Instagram list is opened).
    identities: HashMap<String, Identities>,
    /// The preview in an ad's Properties shows it as on Instagram (or as on Facebook).
    preview_on_instagram: bool,
    /// Each ad account's newest images and videos, read once per session for the picker.
    media_lib: HashMap<String, MediaLib>,
    /// The row under the pointer in the main table.
    table_hover: RowHover,
    /// Undo and redo, per account in memory (a download or push starts it over).
    history: HashMap<String, History>,
    clip: Option<Clip>,
    open_menu: Option<OpenMenu>,
    paste_import: PasteImport,
    show_keys: bool,
    /// The table scrolls to this row (moved to with the keyboard).
    scroll_to_row: Option<usize>,
    /// Rows the table shows at once, for Page Up / Page Down.
    page_rows: usize,
    /// Analytics mode: the numbers read from Meta, per account (loaded from the data
    /// folder the first time an account shows them).
    numbers: HashMap<String, insights::Cache>,
    /// Rounds of reading numbers under way: "account|period", or "account|period|id" for
    /// an item's day by day.
    numbers_busy: HashSet<String>,
    /// Rounds that failed: the error, and when to try again by itself (`ReadFailure`; ⟳
    /// tries at once).
    numbers_failed: HashMap<String, (String, Instant)>,
    /// Failures in a row of each round, for the growing wait.
    numbers_failures: HashMap<String, u32>,
    /// "account|period" → when ⟳ asked for that period's numbers again: what was read
    /// before is read again as it is shown.
    numbers_wanted: HashMap<String, chrono::DateTime<chrono::Local>>,
    /// The period shown and since when: a period is read once it stays a moment, so
    /// picking periods one after another reads only the last one.
    numbers_period: (String, Instant),
    /// Bumped when the period shown changes: a round reading another period stops.
    numbers_gen: Arc<AtomicU64>,
    /// Bumped when numbers come in (the rows are filtered and sorted by them).
    numbers_rev: u64,
    /// The header's totals: (key, what they add up, the totals).
    numbers_totals: Option<(u64, String, Metrics)>,
    /// What the day-by-day chart of Properties shows.
    chart_metric: ChartMetric,
    /// The item Properties shows the numbers of, and since when (its day by day is read
    /// once it stays a moment).
    numbers_target: (String, Instant),
    /// MAE_PERF=1: (last, max) time spent building a frame, in ms, and when the
    /// title last showed it (updated once a second so it does not cause repaints).
    perf: Option<(f32, f32)>,
    perf_shown: (Instant, String),
    /// MAE_PERF=1: how long each part of this frame took (ms), and the part that took
    /// longest in the slowest frame so far.
    perf_parts: Vec<(&'static str, f32)>,
    perf_worst: &'static str,
}

impl EditorApp {
    fn new(cc: &eframe::CreationContext<'_>, account: Option<String>) -> Self {
        let (aux_tx, aux_rx) = channel();
        let settings = AppSettings::load();
        theme::apply(&cc.egui_ctx, &settings);
        theme::follow_desktop_color_scheme(&cc.egui_ctx);
        let skin = Skin::new(&cc.egui_ctx, settings.theme);
        let fav_loaded = session::load_favorites();
        let view = ViewSettings::load();
        let bottom_open = view.log_open.unwrap_or(true);
        let mut app = EditorApp {
            ws: None,
            path: None,
            dirty: false,
            last_change: Instant::now(),
            rev: 0,
            level: Kind::Campaign,
            search: String::new(),
            view,
            col_filters: HashMap::new(),
            stats: view::Stats::default(),
            stats_rev: u64::MAX,
            tree_search: String::new(),
            rows_total: 0,
            selected: HashSet::new(),
            anchor: None,
            focus: None,
            buffers: HashMap::new(),
            buffer_errors: HashMap::new(),
            rows: Vec::new(),
            rows_key: None,
            acts: Vec::new(),
            job: None,
            graph: None,
            graph_base: None,
            log: Vec::new(),
            show_open: false,
            local_list: model::list_workspaces(),
            remote_accounts: None,
            remote_accounts_user: None,
            account_filter: String::new(),
            pull_archived: settings.include_archived,
            pull_campaigns: String::new(),
            show_push: false,
            push_preview: None,
            push_skip: HashSet::new(),
            push_force: false,
            show_discard: false,
            discard_preview: None,
            discard_pick: HashSet::new(),
            last_run: None,
            bottom_tab: 0,
            bottom_open,
            screen: None,
            fit_frames: Some(0),
            bulk: BulkState::default(),
            status: String::new(),
            title: String::new(),
            thumbs: Thumbs::new(cc.egui_ctx.clone()),
            media_sel: HashMap::new(),
            aux_tx,
            aux_rx,
            settings,
            skin,
            show_settings: false,
            show_welcome: false,
            bridge: None,
            login: None,
            login_finishing: false,
            login_error: None,
            app_secret_input: String::new(),
            welcome_more: false,
            startup_token_checked: false,
            pending_token: None,
            welcome_switch: false,
            token_input: String::new(),
            token_check: None,
            token_busy: false,
            confirm_delete_token: false,
            cache_size: None,
            workspace_count: None,
            saver: Saver::new(),
            on_disk: HashMap::new(),
            disk_check: Instant::now(),
            disk_changed: false,
            perf: std::env::var_os("MAE_PERF").map(|_| (0.0, 0.0)),
            show_events: false,
            show_audiences: false,
            events_ui: EventsUi::default(),
            audiences_ui: AudiencesUi::default(),
            lib_busy: None,
            lib_auto: None,
            perf_shown: (Instant::now(), String::new()),
            perf_parts: Vec::new(),
            perf_worst: "",
            tabs: Vec::new(),
            active_tab: 0,
            parked: HashMap::new(),
            only: Vec::new(),
            only_name: String::new(),
            only_tree: None,
            favorites: fav_loaded.0,
            fav_name: String::new(),
            fav_rename: None,
            tab_rename: None,
            open_in_new_tab: true,
            pending_new_tab: None,
            session_check: Instant::now(),
            session_hold: false,
            favorites_hold: fav_loaded.1.as_ref().is_some_and(|u| u.hold),
            tsearch: adset::Search::default(),
            ig_lookup: HashMap::new(),
            identities: HashMap::new(),
            preview_on_instagram: true,
            media_lib: HashMap::new(),
            table_hover: RowHover::default(),
            history: HashMap::new(),
            clip: None,
            open_menu: None,
            paste_import: PasteImport::default(),
            show_keys: false,
            scroll_to_row: None,
            page_rows: 20,
            numbers: HashMap::new(),
            numbers_busy: HashSet::new(),
            numbers_failed: HashMap::new(),
            numbers_failures: HashMap::new(),
            numbers_wanted: HashMap::new(),
            numbers_period: (String::new(), Instant::now()),
            numbers_gen: Arc::new(AtomicU64::new(0)),
            numbers_rev: 0,
            numbers_totals: None,
            chart_metric: ChartMetric::default(),
            numbers_target: (String::new(), Instant::now()),
        };
        if let Some(u) = fav_loaded.1 {
            app.push_log(u.message.clone());
            app.status = u.message;
        }
        if let Some((summary, report)) = crate::crash::take_unseen() {
            app.push_log(format!("The editor stopped unexpectedly last time: {summary}"));
            app.push_log(format!("Full report: {}", report.display()));
            app.status = format!("The editor stopped unexpectedly last time. Report: {}", report.display());
        }
        // The tabs of the last session, then the account asked for on the command line.
        app.restore_session();
        match account.map(|a| if a.starts_with("act_") { a } else { format!("act_{a}") }) {
            Some(a) => {
                if let Some(i) = app.tabs.iter().position(|t| t.view.account == a) {
                    app.switch_tab(i);
                } else if model::workspace_path(&a).exists() {
                    let v = app.fresh_view(&a);
                    app.open_tab(v);
                } else {
                    app.acts.push(Act::Download(a, true));
                }
            }
            None if !app.tabs.is_empty() => {}
            // First run, or logged out: greet the user and help them connect a token.
            None if app.settings.logged_out || app.local_list.is_empty() => app.show_welcome = true,
            // A returning user with one downloaded account: open it straight away.
            None if app.local_list.len() == 1 => {
                let a = app.local_list[0].1.id.clone();
                let v = app.fresh_view(&a);
                app.open_tab(v);
            }
            // A returning user with several accounts: let them pick one.
            None => app.show_open = true,
        }
        app
    }

    // -----------------------------------------------------------------------
    // Tabs
    // -----------------------------------------------------------------------

    /// The active tab's view, from the editor's fields.
    fn capture_view(&self) -> TabView {
        let mut col_filters: Vec<(Kind, String, String)> =
            self.col_filters.iter().filter(|(_, f)| !f.trim().is_empty()).map(|((k, c), f)| (*k, c.clone(), f.clone())).collect();
        col_filters.sort();
        let mut selected: Vec<String> = self.selected.iter().cloned().collect();
        selected.sort();
        TabView {
            account: match &self.ws {
                Some(w) => w.account.id.clone(),
                None => self.tabs.get(self.active_tab).map(|t| t.view.account.clone()).unwrap_or_default(),
            },
            level: self.level,
            scope: self.parent_pick(),
            search: self.search.clone(),
            tree_search: self.tree_search.clone(),
            col_filters,
            show: self.view.show,
            hide_deleted: self.view.hide_deleted,
            sort: self.view.sort.clone(),
            selected,
            focus: self.focus.clone(),
            only: self.only.clone(),
            only_name: self.only_name.clone(),
            analytics: self.view.analytics,
            period: self.view.period.clone(),
            stats_sort: self.view.stats_sort.clone(),
            only_delivered: self.view.only_delivered,
        }
    }

    /// Show `v` in the editor (its account is the active workspace). Ids that no
    /// longer exist are dropped.
    fn restore_view(&mut self, v: &TabView) {
        self.level = shown_level(v.level);
        self.search = v.search.clone();
        self.tree_search = v.tree_search.clone();
        self.col_filters = v.col_filters.iter().map(|(k, c, f)| ((*k, c.clone()), f.clone())).collect();
        self.view.show = v.show;
        self.view.hide_deleted = v.hide_deleted;
        self.view.sort = v.sort.clone();
        self.view.analytics = v.analytics;
        self.view.period = v.period.clone();
        self.view.stats_sort = v.stats_sort.clone();
        self.view.only_delivered = v.only_delivered;
        self.selected = v.selected.iter().cloned().collect();
        self.focus = v.focus.clone();
        self.only = v.only.clone();
        self.only_name = v.only_name.clone();
        self.anchor = None;
        if let Some(ws) = &self.ws {
            // A view saved with a campaign or ad set picked in the tree: it is picked
            // like a selection now (with its campaign), which limits the levels below.
            if let Some(e) = v.scope.as_deref().and_then(|s| ws.get(s)) {
                self.selected.insert(e.id.clone());
                if e.kind == Kind::AdSet
                    && let Some(c) = e.parent_id()
                {
                    self.selected.insert(c.to_string());
                }
            }
            if self.focus.as_ref().is_some_and(|f| ws.get(f).is_none()) {
                self.focus = None;
            }
            self.selected.retain(|id| ws.get(id).is_some());
        }
        self.rows_key = None;
        self.changed_external();
    }

    /// A new view of `account` that keeps this tab's mode, period, sorts and "hide
    /// archived" choices.
    fn fresh_view(&self, account: &str) -> TabView {
        TabView {
            account: account.to_string(),
            hide_deleted: self.view.hide_deleted,
            sort: self.view.sort.clone(),
            analytics: self.view.analytics,
            period: self.view.period.clone(),
            stats_sort: self.view.stats_sort.clone(),
            only_delivered: self.view.only_delivered,
            ..Default::default()
        }
    }

    fn account_name(&self, account: &str) -> String {
        if let Some(ws) = self.ws.as_ref().filter(|w| w.account.id == account) {
            return ws.account.name.clone();
        }
        if let Some((ws, _)) = self.parked.get(account) {
            return ws.account.name.clone();
        }
        self.local_list
            .iter()
            .find(|(_, a, _, _)| a.id == account)
            .map(|(_, a, _, _)| a.name.clone())
            .unwrap_or_else(|| account.to_string())
    }

    /// Title of the active tab, from the live view.
    fn live_title(&self) -> String {
        let Some(ws) = &self.ws else { return String::new() };
        let v = TabView {
            account: ws.account.id.clone(),
            level: self.level,
            scope: self.parent_pick(),
            search: self.search.clone(),
            only: self.only.clone(),
            only_name: self.only_name.clone(),
            analytics: self.view.analytics,
            ..Default::default()
        };
        session::tab_title(&ws.account.name, Some(ws), &v)
    }

    /// Copy the live view into the active tab.
    fn store_active_tab(&mut self) {
        if self.ws.is_none() || self.active_tab >= self.tabs.len() {
            return;
        }
        let v = self.capture_view();
        let title = self.live_title();
        let t = &mut self.tabs[self.active_tab];
        t.view = v;
        t.title = title;
    }

    fn save_session(&mut self) {
        self.store_active_tab();
        if self.session_hold {
            return;
        }
        let s = Session { active: self.active_tab, tabs: self.tabs.clone() };
        if let Err(e) = s.save() {
            self.push_log(format!("Could not save the open tabs: {e:#}"));
        }
    }

    /// Reopen the tabs of the last session. Only the active one is loaded now; the
    /// others load when they are shown.
    fn restore_session(&mut self) {
        let (s, problem) = Session::load();
        if let Some(u) = problem {
            self.session_hold = u.hold;
            self.push_log(u.message.clone());
            self.status = u.message;
        }
        let mut active = 0;
        let mut kept = Vec::new();
        for (i, t) in s.tabs.into_iter().enumerate() {
            // Accounts deleted from this computer drop out; the file is only looked
            // for, not read, so a passing read error cannot drop a tab here.
            if model::workspace_path(&t.view.account).exists() {
                if i == s.active {
                    active = kept.len();
                }
                kept.push(t);
            }
        }
        if kept.is_empty() {
            return;
        }
        self.tabs = kept;
        self.show_tab(active);
    }

    /// Make `account` the active workspace. The current one is saved and kept in
    /// memory; the target comes from memory or disk. False when it cannot be opened.
    fn activate_account(&mut self, account: &str) -> bool {
        if self.ws.as_ref().is_some_and(|w| w.account.id == account) {
            return true;
        }
        let (mut ws, path) = match self.parked.remove(account) {
            Some(t) => {
                // Another program may have saved its file while it waited in memory.
                self.disk_changed = true;
                t
            }
            None => {
                // A save of this account may still be on its way to the disk.
                self.flush_saves();
                let p = model::workspace_path(account);
                match OnDisk::load(&p) {
                    Ok(d) => {
                        let ws = d.ws.clone();
                        self.remember_disk(&p, d);
                        (ws, Some(p))
                    }
                    Err(e) => {
                        self.push_log(format!("Could not open {account}: {e:#}"));
                        return false;
                    }
                }
            }
        };
        if self.dirty {
            self.save();
        }
        if let Some(cur) = self.ws.take() {
            self.parked.insert(cur.account.id.clone(), (cur, self.path.take()));
        }
        let notes = edit::creatives_into_ads(&mut ws);
        self.ws = Some(ws);
        self.path = path;
        self.dirty = false;
        self.stats_rev = u64::MAX;
        self.changed_external();
        self.note_creatives_into_ads(notes);
        true
    }

    /// Forget accounts that no tab shows any more (they were saved when parked).
    fn gc_accounts(&mut self) {
        let used: HashSet<String> = self.tabs.iter().map(|t| t.view.account.clone()).collect();
        self.parked.retain(|a, _| used.contains(a));
        // Undo steps and the file's last known state live with the account in memory.
        let active = self.ws.as_ref().map(|w| w.account.id.clone());
        self.history.retain(|a, _| active.as_ref() == Some(a) || self.parked.contains_key(a));
        self.on_disk.retain(|a, _| active.as_ref() == Some(a) || self.parked.contains_key(a));
    }

    /// Load tab `i` into the editor, without storing the current tab first. Tabs whose
    /// account can no longer be opened are closed.
    fn show_tab(&mut self, mut i: usize) {
        while i < self.tabs.len() {
            let account = self.tabs[i].view.account.clone();
            if self.activate_account(&account) {
                self.active_tab = i;
                let v = self.tabs[i].view.clone();
                self.restore_view(&v);
                self.gc_accounts();
                self.save_session();
                return;
            }
            self.tabs.remove(i);
            if i >= self.tabs.len() {
                if self.tabs.is_empty() {
                    break;
                }
                i = self.tabs.len() - 1;
            }
        }
        self.close_all_tabs();
    }

    fn switch_tab(&mut self, i: usize) {
        if i >= self.tabs.len() || (i == self.active_tab && self.ws.is_some()) {
            return;
        }
        self.store_active_tab();
        self.show_tab(i);
    }

    /// Open `view` in a new tab next to the active one.
    fn open_tab(&mut self, view: TabView) -> bool {
        self.store_active_tab();
        if !self.activate_account(&view.account) {
            return false;
        }
        let at = if self.tabs.is_empty() { 0 } else { (self.active_tab + 1).min(self.tabs.len()) };
        self.tabs.insert(at, Tab::new(view.clone()));
        self.active_tab = at;
        self.restore_view(&view);
        self.gc_accounts();
        self.save_session();
        true
    }

    /// Show `view` in the active tab (another account, or a favorite).
    fn navigate(&mut self, view: TabView) -> bool {
        if self.tabs.is_empty() {
            return self.open_tab(view);
        }
        self.store_active_tab();
        if !self.activate_account(&view.account) {
            return false;
        }
        let t = &mut self.tabs[self.active_tab];
        if t.view.account != view.account {
            t.name = None;
        }
        t.view = view.clone();
        self.restore_view(&view);
        self.gc_accounts();
        self.save_session();
        true
    }

    fn close_tab(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        self.store_active_tab();
        self.tabs.remove(i);
        if self.tabs.is_empty() {
            self.close_all_tabs();
        } else if i == self.active_tab {
            self.show_tab(i.min(self.tabs.len() - 1));
        } else {
            if i < self.active_tab {
                self.active_tab -= 1;
            }
            self.gc_accounts();
            self.save_session();
        }
    }

    fn close_all_tabs(&mut self) {
        if self.dirty {
            self.save();
        }
        self.tabs.clear();
        self.active_tab = 0;
        self.ws = None;
        self.path = None;
        self.dirty = false;
        self.parked.clear();
        self.history.clear();
        self.on_disk.clear();
        self.restore_view(&TabView::default());
        self.save_session();
        self.local_list = model::list_workspaces();
        self.show_open = true;
    }

    /// A finished download: refresh the account where it is open, or open it.
    fn show_downloaded(&mut self, ws: Workspace, path: PathBuf, new_tab: bool) {
        let account = ws.account.id.clone();
        self.history.remove(&account);
        if self.ws.as_ref().is_some_and(|w| w.account.id == account) {
            self.set_workspace(ws, Some(path));
            return;
        }
        self.parked.insert(account.clone(), (ws, Some(path)));
        if let Some(i) = self.tabs.iter().position(|t| t.view.account == account) {
            self.switch_tab(i);
            return;
        }
        let v = self.fresh_view(&account);
        if new_tab || self.tabs.is_empty() {
            self.open_tab(v);
        } else {
            self.navigate(v);
        }
    }

    /// Titles, tooltips and pending changes of every tab, for the tab strip.
    fn tab_infos(&self) -> Vec<TabInfo> {
        let mut pending: HashMap<&str, usize> = self.local_list.iter().map(|(_, a, _, n)| (a.id.as_str(), *n)).collect();
        for (a, (ws, _)) in &self.parked {
            pending.insert(a.as_str(), ws.change_count());
        }
        if let Some(ws) = &self.ws {
            pending.insert(ws.account.id.as_str(), ws.change_count());
        }
        let live = self.live_title();
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let active = i == self.active_tab && self.ws.is_some();
                let auto = if active {
                    live.clone()
                } else if t.title.is_empty() {
                    session::tab_title(&self.account_name(&t.view.account), None, &t.view)
                } else {
                    t.title.clone()
                };
                let n = pending.get(t.view.account.as_str()).copied().unwrap_or(0);
                let mut tip = format!("{} ({})", self.account_name(&t.view.account), t.view.account);
                if t.name.is_some() {
                    tip.push_str(&format!("\n{auto}"));
                }
                if n > 0 {
                    tip.push_str(&format!("\n{n} pending change{} in this account", if n == 1 { "" } else { "s" }));
                }
                if i < 8 {
                    tip.push_str(&format!("\n{}", keys::key_text(Cmd::Tab(i))));
                }
                TabInfo { title: t.name.clone().unwrap_or(auto), tip, active, pending: n }
            })
            .collect()
    }

    // -----------------------------------------------------------------------
    // Favorites
    // -----------------------------------------------------------------------

    fn save_favorites(&mut self) {
        if self.favorites_hold {
            self.status = "Favorites are not saved: favorites.json could not be read when the editor started. Restart the editor.".into();
            return;
        }
        if let Err(e) = session::save_favorites(&self.favorites) {
            self.status = format!("Could not save favorites: {e:#}");
        }
    }

    /// The one campaign or ad set that limits the level shown, when exactly one does
    /// (tab titles, "in campaign …", where "➕ New" goes).
    fn parent_pick(&self) -> Option<String> {
        let ws = self.ws.as_ref()?;
        view::ParentFilter::of(ws, &self.selected).single(self.level).map(str::to_string)
    }

    /// Selected rows of the current level, in table order; then those the filters hide.
    fn selection_in_level(&self) -> Vec<String> {
        let Some(ws) = &self.ws else { return Vec::new() };
        // Linear: after Ctrl+A thousands are selected, and this runs every frame.
        let mut v = self.visible_selection();
        let shown: HashSet<&str> = v.iter().map(String::as_str).collect();
        let mut hidden: Vec<String> = self
            .selected
            .iter()
            .filter(|id| !shown.contains(id.as_str()) && ws.get(id).is_some_and(|e| e.kind == self.level))
            .cloned()
            .collect();
        hidden.sort();
        v.extend(hidden);
        v
    }

    /// Selected rows the table shows, in its order: what the selection bar and the
    /// keyboard act on.
    fn visible_selection(&self) -> Vec<String> {
        self.rows.iter().filter(|id| self.selected.contains(*id)).cloned().collect()
    }

    fn add_favorite(&mut self, kind: FavKind) {
        let name = std::mem::take(&mut self.fav_name);
        let view = self.capture_view();
        let ids = self.selection_in_level();
        let Some(ws) = &self.ws else { return };
        let fav = match kind {
            FavKind::Items if ids.is_empty() => {
                self.status = format!("Select rows first ({}/Shift+click to pick several)", keys::CLICK_MOD);
                return;
            }
            FavKind::Items => Favorite::items(ws, &ids, &name),
            FavKind::Filters => Some(Favorite::filters(ws, &view, &name)),
        };
        if let Some(f) = fav {
            self.status = format!("Added “{}” to favorites", f.name);
            self.favorites.push(f);
            self.save_favorites();
        }
    }

    fn update_favorite(&mut self, i: usize) {
        let view = self.capture_view();
        let ids = self.selection_in_level();
        let (Some(ws), Some(old)) = (&self.ws, self.favorites.get(i)) else { return };
        let new = match old.kind {
            FavKind::Items if ids.is_empty() => {
                self.status = "Select the rows the favorite should have first".into();
                return;
            }
            FavKind::Items => Favorite::items(ws, &ids, &old.name),
            FavKind::Filters => Some(Favorite::filters(ws, &view, &old.name)),
        };
        if let Some(f) = new {
            self.status = format!("Favorite “{}” updated", f.name);
            self.favorites[i] = f;
            self.save_favorites();
        }
    }

    fn open_favorite(&mut self, i: usize, new_tab: bool) {
        let Some(f) = self.favorites.get(i).cloned() else { return };
        let account = f.view.account.clone();
        let known = self.ws.as_ref().is_some_and(|w| w.account.id == account)
            || self.parked.contains_key(&account)
            || self.local_list.iter().any(|(_, a, _, _)| a.id == account);
        if !known {
            self.status = format!("“{}” is for {} ({account}), which is not downloaded on this computer", f.name, f.account_name);
            return;
        }
        let mut view = f.view.clone();
        if f.kind == FavKind::Items {
            // Picked items open in the mode and period being looked at.
            view.analytics = self.view.analytics;
            view.period = self.view.period.clone();
            view.stats_sort = self.view.stats_sort.clone();
            view.only_delivered = self.view.only_delivered;
        }
        let ok = if new_tab { self.open_tab(view) } else { self.navigate(view) };
        if !ok {
            return;
        }
        self.status = format!("Favorite “{}”", f.name);
        if f.kind == FavKind::Items
            && let Some(ws) = &self.ws
        {
            let left = f.view.only.iter().filter(|id| ws.get(id).is_some()).count();
            if left < f.view.only.len() {
                self.status = format!("Favorite “{}”: {left} of its {} items are still in the account", f.name, f.view.only.len());
            }
        }
    }

    /// Select an entity and show it in context (its parent in the tree, its level).
    fn focus_entity(&mut self, id: &str) {
        let Some(ws) = &self.ws else { return };
        let Some(mut e) = ws.get(id) else { return };
        // A creative is shown as part of its ad.
        if e.kind == Kind::Creative {
            match ws.of_kind(Kind::Ad).find(|a| a.creative_id() == Some(id)) {
                Some(ad) => e = ad,
                None => return,
            }
        }
        // Shown among its siblings: its campaign (and ad set) picked above it.
        let mut picked: HashSet<String> = [e.id.clone()].into_iter().collect();
        if e.kind != Kind::Campaign
            && let Some(c) = ws.campaign_of(e)
        {
            picked.insert(c.to_string());
        }
        if e.kind == Kind::Ad
            && let Some(set) = e.parent_id()
        {
            picked.insert(set.to_string());
        }
        let (level, id) = (e.kind, e.id.clone());
        self.level = level;
        self.selected = picked;
        self.focus = Some(id);
    }

    /// Image links the previews got fresh from Meta go into the account, so they work
    /// again after a restart (until they expire) without another call.
    fn keep_learned_images(&mut self) {
        let mut learned = false;
        for (account, hash, url, permalink) in self.thumbs.take_learned() {
            if let Some(ws) = self.ws.as_mut().filter(|w| w.account.id == account) {
                let info = ws.images.entry(hash).or_default();
                if !url.is_empty() && info.url != url {
                    info.url = url;
                    info.permalink_url = permalink;
                    learned = true;
                }
            }
        }
        if learned {
            self.mark_dirty();
        }
    }

    fn set_graph(&mut self, g: Graph) {
        *self.thumbs.graph.lock().unwrap() = Some(g.detached());
        self.graph_base = Some(g.clone());
        self.graph = Some(g);
        // A token that works again: what failed is tried again by itself.
        self.numbers_failed.clear();
        self.numbers_failures.clear();
    }

    fn poll_aux(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.aux_rx.try_recv() {
            match m {
                AuxMsg::OpenUrl(u) => {
                    ctx.open_url(egui::OpenUrl::new_tab(&u));
                    self.status = "Opened Meta's preview in your browser".into();
                }
                AuxMsg::Status(st) => {
                    self.push_log(st.clone());
                    self.status = st;
                }
                AuxMsg::Graph(g) => {
                    self.set_graph(g);
                }
                AuxMsg::Token(r) => {
                    self.token_busy = false;
                    if let Err(e) = &r {
                        self.push_log(format!("Token: {e}"));
                    }
                    // Someone else's token: the ad accounts listed are not theirs.
                    if let Ok((info, _, _)) = &r
                        && self.remote_accounts.is_some()
                        && self.remote_accounts_user.as_deref() != Some(info.user_id.as_str())
                    {
                        self.remote_accounts = None;
                    }
                    self.token_check = Some(r);
                }
                AuxMsg::TokenChecked(c) => {
                    self.settings.token_check = Some(c);
                    self.save_settings();
                }
                AuxMsg::TokenSaved(r) => match r {
                    Ok(()) => {
                        self.settings.logged_out = false;
                        self.token_input.clear();
                        self.pending_token = None;
                        self.graph = None;
                        self.thumbs.reset_token();
                        self.status = format!("Token saved in {}", crate::keychain::STORE_NAME);
                        self.push_log(self.status.clone());
                        // Usually the token just checked: that check stands.
                        self.check_token(ctx, None, true);
                    }
                    Err(e) => {
                        self.token_busy = false;
                        self.status = e.clone();
                        self.token_check = Some(Err(e));
                    }
                },
                AuxMsg::LoginDone(r) => {
                    self.login_finishing = false;
                    match r {
                        Ok(note) => {
                            self.login_error = None;
                            self.settings.logged_out = false;
                            self.pending_token = None;
                            self.welcome_switch = false;
                            self.graph = None;
                            self.thumbs.reset_token();
                            self.status = match note {
                                Some(n) => format!("Connected through Facebook, but {n}"),
                                None => format!("Connected through Facebook. The token is saved in {}", crate::keychain::STORE_NAME),
                            };
                            self.push_log(self.status.clone());
                            self.start_token_check(ctx, None);
                        }
                        Err(e) => {
                            self.status = format!("Facebook login: {e}");
                            self.push_log(self.status.clone());
                            self.login_error = Some(e);
                        }
                    }
                }
                AuxMsg::Library(account, r) => {
                    self.lib_busy = None;
                    match r {
                        Ok(mut lib) => {
                            // Another account may have been opened meanwhile.
                            if let Some(ws) = self.ws.as_mut().filter(|w| w.account.id == account) {
                                lib.carry_over(std::mem::take(&mut ws.library));
                                for e in &lib.errors {
                                    self.log.push(format!("{}  could not read {e}", chrono::Local::now().format("%H:%M:%S")));
                                }
                                ws.library = lib;
                                self.status = "Pixels, conversions and audiences updated".into();
                                self.mark_dirty();
                            }
                        }
                        Err(e) => {
                            self.status = format!("Could not download the library: {e}");
                            self.push_log(self.status.clone());
                        }
                    }
                }
                AuxMsg::PixelStats(id, r) => {
                    self.events_ui.loading.remove(&id);
                    match r {
                        Ok(st) => {
                            self.events_ui.errors.remove(&id);
                            if let Some(ws) = self.ws.as_mut().filter(|w| w.library.pixels.iter().any(|p| text(p, "id") == id)) {
                                ws.library.stats.insert(id, st);
                                self.mark_dirty();
                            }
                        }
                        Err(e) => {
                            self.events_ui.errors.insert(id, e);
                        }
                    }
                }
                AuxMsg::AudienceDetails(id, r) => {
                    self.audiences_ui.loading.remove(&id);
                    match r {
                        Ok(d) => {
                            if let Some(ws) = self.ws.as_mut().filter(|w| w.library.audience(&id).is_some()) {
                                ws.library.details.insert(id, d);
                                self.mark_dirty();
                            }
                        }
                        Err(e) => {
                            self.audiences_ui.errors.insert(id, e);
                        }
                    }
                }
                AuxMsg::MediaLibrary(account, r) => match r {
                    Ok(found) => {
                        // The images' links and sizes also serve the previews.
                        if let Some(ws) = self.ws.as_mut().filter(|w| w.account.id == account) {
                            let mut learned = false;
                            for (hash, info) in found.images {
                                if let std::collections::hash_map::Entry::Vacant(slot) = ws.images.entry(hash) {
                                    slot.insert(info);
                                    learned = true;
                                }
                            }
                            if learned {
                                self.mark_dirty();
                            }
                        }
                        self.media_lib.insert(account, MediaLib::Ready(found.items));
                    }
                    Err(e) => {
                        self.media_lib.insert(account, MediaLib::Failed(e));
                    }
                },
                AuxMsg::Identities(account, r) => match r {
                    Ok(pages) => {
                        // Their names label the pickers, and their profile pictures the
                        // previews (both are kept with the account).
                        if let Some(ws) = self.ws.as_mut().filter(|w| w.account.id == account)
                            && sync::learn_identities(ws, &pages)
                        {
                            self.mark_dirty();
                        }
                        self.identities.insert(account, Identities::Ready(pages));
                    }
                    Err(e) => {
                        self.identities.insert(account, Identities::Failed(e));
                    }
                },
                AuxMsg::InstagramName(id, r) => match r {
                    Ok(name) => {
                        self.ig_lookup.remove(&id);
                        if let Some(ws) = self.ws.as_mut() {
                            ws.instagram.insert(id, name);
                            self.mark_dirty();
                        }
                    }
                    Err(e) => {
                        self.ig_lookup.insert(id, Some(e));
                    }
                },
                AuxMsg::TargetingFound { req, key, result } => {
                    self.tsearch.in_flight.remove(&key);
                    // Every answer is kept, also one the typing went past: typing back to
                    // it shows it without another call.
                    if let Ok(found) = &result {
                        self.tsearch.cache.put(key, found.clone());
                    }
                    // Only the answer to the latest search is shown.
                    if req == self.tsearch.request {
                        self.tsearch.busy = false;
                        match result {
                            Ok(found) => {
                                self.tsearch.results = found;
                            }
                            Err(e) => {
                                self.tsearch.results.clear();
                                self.tsearch.error = Some(format!("Could not search Meta: {e}"));
                            }
                        }
                    }
                }
                AuxMsg::Numbers { account, period, level, rows, version } => {
                    if let Some(c) = self.numbers.get_mut(&account) {
                        c.note_refused(&version, &rows.missing);
                        c.put_rows(&period, level, rows);
                    }
                    self.numbers_rev += 1;
                }
                AuxMsg::NumbersDone { key, error, why } => {
                    self.numbers_busy.remove(&key);
                    match error {
                        None => {
                            self.numbers_failed.remove(&key);
                            self.numbers_failures.remove(&key);
                        }
                        Some(e) => self.numbers_failed_now(key, e, why),
                    }
                }
                AuxMsg::Daily { account, period, id, result, why, version } => {
                    let key = format!("{account}|{period}|{id}");
                    self.numbers_busy.remove(&key);
                    match result {
                        Ok(d) => {
                            if let Some(c) = self.numbers.get_mut(&account) {
                                c.note_refused(&version, &d.missing);
                                c.put_daily(&period, &id, d);
                            }
                            self.numbers_failed.remove(&key);
                            self.numbers_failures.remove(&key);
                        }
                        Err(e) => self.numbers_failed_now(key, e, why),
                    }
                }
                AuxMsg::LibDone(r) => {
                    self.lib_busy = None;
                    match r {
                        Ok((msg, part)) => {
                            self.push_log(msg.clone());
                            self.status = msg;
                            self.events_ui.new_conv = None;
                            self.events_ui.rename = None;
                            self.events_ui.confirm_delete = None;
                            self.audiences_ui.new = None;
                            self.audiences_ui.rename = None;
                            self.audiences_ui.confirm_delete = None;
                            // Only the list the change touched is read again.
                            self.acts.push(Act::LibRefreshPart(part));
                        }
                        Err(e) => {
                            self.status = format!("Meta refused it: {e}");
                            self.push_log(self.status.clone());
                        }
                    }
                }
                AuxMsg::TokenDeleted(r) => {
                    self.token_busy = false;
                    match r {
                        Ok(()) => {
                            self.graph = None;
                            *self.thumbs.graph.lock().unwrap() = None;
                            self.token_check = None;
                            self.settings.token_check = None;
                            self.save_settings();
                            self.status = format!("Token deleted from {}", crate::keychain::STORE_NAME);
                        }
                        Err(e) => self.status = e,
                    }
                    let st = self.status.clone();
                    self.push_log(st);
                }
            }
        }
    }

    fn push_log(&mut self, m: impl Into<String>) {
        let m = m.into();
        self.log.push(format!("{}  {}", chrono::Local::now().format("%H:%M:%S"), m));
        if self.log.len() > 2000 {
            self.log.drain(..500);
        }
    }

    fn open_path(&mut self, p: PathBuf) {
        match OnDisk::load(&p) {
            Ok(d) => {
                let ws = d.ws.clone();
                self.remember_disk(&p, d);
                self.push_log(format!("Opened {} ({})", ws.account.name, ws.account.id));
                self.set_workspace(ws, Some(p));
            }
            Err(e) => self.push_log(format!("Could not open {}: {e:#}", p.display())),
        }
    }

    fn set_workspace(&mut self, mut ws: Workspace, path: Option<PathBuf>) {
        // New data from Meta or from the disk: the undo steps were taken from the old one.
        self.history.remove(&ws.account.id);
        let notes = edit::creatives_into_ads(&mut ws);
        let same_account = self.ws.as_ref().is_some_and(|w| w.account.id == ws.account.id);
        self.ws = Some(ws);
        if path.is_some() {
            self.path = path;
        }
        if !same_account {
            self.level = Kind::Campaign;
            self.focus = None;
            self.selected.clear();
        }
        if let Some(f) = &self.focus
            && self.ws.as_ref().is_some_and(|w| w.get(f).is_none()) {
                self.focus = None;
            }
        self.selected.retain(|id| self.ws.as_ref().is_some_and(|w| w.get(id).is_some()));
        self.changed_external();
        self.dirty = false;
        self.note_creatives_into_ads(notes);
    }

    /// Log what `edit::creatives_into_ads` changed in a workspace just opened, and save it.
    fn note_creatives_into_ads(&mut self, notes: Vec<String>) {
        if notes.is_empty() {
            return;
        }
        for n in notes {
            self.push_log(n);
        }
        self.mark_dirty();
    }

    /// Status, log and view after rows came in (a CSV file or pasted text).
    fn after_import(&mut self, kind: Kind, rep: &csv_io::ImportReport, notes: Vec<String>) {
        self.status = format!("Import {}: {}", kind.plural(), rep.summary());
        for e in &rep.errors {
            self.push_log(format!("import: {e}"));
        }
        for n in notes {
            self.push_log(n);
        }
        self.level = shown_level(kind);
        if rep.entities_changed > 0 {
            self.view.show = RowShow::Changed;
        }
    }

    /// A change that did not come from the inspector text fields: refresh buffers.
    fn changed_external(&mut self) {
        self.rev += 1;
        self.buffers.clear();
        self.buffer_errors.clear();
    }

    /// MAE_PERF=1: note how long a part of the frame took.
    fn part(&mut self, name: &'static str, since: Instant) {
        if self.perf.is_some() {
            self.perf_parts.push((name, since.elapsed().as_secs_f32() * 1000.0));
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.last_change = Instant::now();
        self.rev += 1;
    }

    /// Save in the background (the UI never waits for the disk).
    fn save(&mut self) {
        if let (Some(ws), Some(p)) = (&self.ws, &self.path) {
            self.saver.save(p.clone(), ws.clone());
            self.dirty = false;
        }
    }

    /// Save now, on this thread (the window is closing), merging in what another program
    /// saved meanwhile.
    fn save_now(&mut self) {
        let (Some(ws), Some(p)) = (self.ws.as_mut(), self.path.clone()) else { return };
        let mut disk = self.on_disk.get(&ws.account.id).cloned().unwrap_or_else(|| OnDisk::new_file(ws.clone()));
        match model::save_merging(&p, ws, &mut disk) {
            Ok(_) => {
                self.dirty = false;
                self.on_disk.insert(disk.ws.account.id.clone(), disk);
            }
            Err(e) => {
                let m = format!("Save failed: {e:#}");
                self.status = m.clone();
                self.push_log(m);
            }
        }
    }

    /// The file is as `d` now: remember it, and have saves checked against it.
    fn remember_disk(&mut self, path: &Path, d: OnDisk) {
        self.saver.known(path.to_path_buf(), d.stamp);
        self.on_disk.insert(d.ws.account.id.clone(), d);
    }

    /// Take in what the saver reported: saves done, failed, or refused because another
    /// program saved the file first.
    fn drain_saver_events(&mut self) {
        while let Ok(ev) = self.saver.events.try_recv() {
            match ev {
                SaveEvent::Error(e) => {
                    self.status = e.clone();
                    self.push_log(e);
                }
                SaveEvent::Saved(stamp, ws) => {
                    self.on_disk.insert(ws.account.id.clone(), OnDisk { stamp: Some(stamp), ws: *ws });
                }
                SaveEvent::Changed(p) if self.path.as_ref() == Some(&p) => {
                    // Not written: those changes still have to be saved, after the merge.
                    self.dirty = true;
                    self.disk_changed = true;
                }
                SaveEvent::Changed(p) => self.merge_parked(&p),
            }
        }
    }

    /// Wait for the queued saves and take in what the saver reported.
    fn flush_saves(&mut self) {
        self.saver.flush();
        self.drain_saver_events();
    }

    /// Bring in what another program saved to the active account's file since this
    /// window read or wrote it: an AI agent through `mae mcp`, or `mae`. Changes made here
    /// and not saved yet are kept; where both changed the same field, this window's value
    /// wins. Ctrl+Z takes the other program's changes back out.
    fn check_disk(&mut self) {
        let due = self.disk_changed || self.disk_check.elapsed() >= Duration::from_secs(1);
        // Not during a download or push, nor while someone types (the field being typed
        // in would start over): the autosave moment comes soon after.
        let typing = self.dirty && self.last_change.elapsed() < Duration::from_millis(1200);
        if !due || self.busy() || typing {
            return;
        }
        self.disk_check = Instant::now();
        let Some(path) = self.path.clone() else { return };
        let Some(account) = self.ws.as_ref().map(|w| w.account.id.clone()) else { return };
        let Some(known) = self.on_disk.get(&account).map(|d| d.stamp) else { return };
        let now = FileStamp::of(&path);
        self.disk_changed = false;
        if now.is_none() || now == known {
            return;
        }
        let theirs = match OnDisk::load(&path) {
            Ok(d) => d,
            Err(e) => {
                self.push_log(format!("{} was changed by another program but could not be read: {e:#}", path.display()));
                return;
            }
        };
        let (Some(ws), Some(base)) = (self.ws.as_ref(), self.on_disk.get(&account)) else { return };
        let before = ws.entities.clone();
        let (mut merged, rep) = model::merge(&base.ws, ws, &theirs.ws);
        // As when an account opens: creative edits made elsewhere become the ad's own creative.
        let notes = edit::creatives_into_ads(&mut merged);
        self.remember_disk(&path, theirs);
        if rep.server_changed {
            // A download or a push over there: the undo steps were taken from the old copy.
            self.history.remove(&account);
        } else {
            let h = self.history.entry(account.clone()).or_default();
            h.record("Changes from another program", None, before, &merged.entities, Instant::now());
        }
        self.selected.retain(|id| merged.get(id).is_some());
        if self.focus.as_ref().is_some_and(|f| merged.get(f).is_none()) {
            self.focus = None;
        }
        self.ws = Some(merged);
        self.stats_rev = u64::MAX;
        self.changed_external();
        self.push_log(format!(
            "{}: {} item(s) changed by another program came in (an AI agent through `mae mcp`, or `mae`)",
            account, rep.theirs
        ));
        for n in rep.notes() {
            self.push_log(n);
        }
        self.status = if rep.server_changed {
            format!("Updated: {} item(s) changed by another program", rep.theirs)
        } else {
            format!("Updated: {} item(s) changed by another program ({} takes them out)", rep.theirs, keys::key_text(Cmd::Undo))
        };
        // What was made here and not saved yet is in the merge: save it.
        if rep.ours > 0 || !rep.renamed.is_empty() {
            self.mark_dirty();
        }
        self.note_creatives_into_ads(notes);
    }

    /// A save of an account waiting in another tab was refused because another program
    /// saved its file: merge that in and save again.
    fn merge_parked(&mut self, path: &Path) {
        let Some(account) = self.parked.iter().find(|(_, (_, p))| p.as_deref() == Some(path)).map(|(a, _)| a.clone()) else {
            return;
        };
        let Some(base) = self.on_disk.get(&account).map(|d| d.ws.clone()) else { return };
        let theirs = match OnDisk::load(path) {
            Ok(d) => d,
            Err(e) => {
                self.push_log(format!("{} was changed by another program but could not be read: {e:#}", path.display()));
                return;
            }
        };
        let Some((ws, _)) = self.parked.get_mut(&account) else { return };
        let (merged, rep) = model::merge(&base, ws, &theirs.ws);
        *ws = merged.clone();
        if rep.server_changed {
            self.history.remove(&account);
        }
        self.remember_disk(path, theirs);
        self.saver.save(path.to_path_buf(), merged);
        for n in rep.notes() {
            self.push_log(n);
        }
    }

    fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn api_version(&self) -> String {
        self.settings.api_version.clone()
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.settings.save() {
            self.status = format!("Could not save settings: {e:#}");
        }
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        theme::apply(ctx, &self.settings);
        self.skin = Skin::new(ctx, self.settings.theme);
    }

    /// Test the token (stored, or `session_token` for this session only) in the background.
    fn start_token_check(&mut self, ctx: &egui::Context, session_token: Option<String>) {
        self.check_token(ctx, session_token, false);
    }

    /// Test the token; with `reuse`, a check of the same token from the last day stands
    /// (`TokenCheck`) and Meta is not asked: at each start, and when a token that was
    /// just checked is saved.
    fn check_token(&mut self, ctx: &egui::Context, session_token: Option<String>, reuse: bool) {
        self.token_busy = true;
        self.token_check = None;
        let tx = self.aux_tx.clone();
        let version = self.settings.api_version.clone();
        let ctx2 = ctx.clone();
        // The new client keeps what the old one knew about Meta's limits (and its Cancel).
        let base = self.graph.clone().or_else(|| self.graph_base.clone());
        let last = if reuse { self.settings.token_check.clone() } else { None };
        std::thread::spawn(move || {
            let r = (|| -> Result<(TokenInfo, String, String), String> {
                let (t, src) = match session_token {
                    Some(t) => (t, "this session only (not saved)".to_string()),
                    None => {
                        let (t, src) = token::resolve_token_with_source().map_err(|e| format!("{e:#}"))?;
                        (t, src.to_string())
                    }
                };
                let masked = token::mask(&t);
                let known = last.as_ref().and_then(|c| c.reusable_for(&t)).cloned();
                let check = known.is_none().then(|| crate::settings::TokenCheck::new(&t, TokenInfo::default()));
                let g = match &base {
                    Some(b) => b.with_token(t, &version),
                    None => Graph::new(t, &version).map_err(|e| e.to_string())?,
                };
                let info = match known {
                    Some(info) => info,
                    None => {
                        let info = api::token_info(&g).map_err(|e| e.to_string())?;
                        if let Some(c) = check {
                            let _ = tx.send(AuxMsg::TokenChecked(crate::settings::TokenCheck { info: info.clone(), ..c }));
                        }
                        info
                    }
                };
                let _ = tx.send(AuxMsg::Graph(g));
                Ok((info, src, masked))
            })();
            let _ = tx.send(AuxMsg::Token(r));
            ctx2.request_repaint();
        });
    }

    /// Run a small Meta call on a thread (the UI stays usable). `work` gets the Graph
    /// client or the reason there is none.
    fn spawn_aux<F>(&mut self, ctx: &egui::Context, work: F)
    where
        F: FnOnce(Result<Graph, String>, &Sender<AuxMsg>) -> AuxMsg + Send + 'static,
    {
        let tx = self.aux_tx.clone();
        let graph = self.graph.as_ref().map(Graph::detached);
        let version = self.settings.api_version.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let g = match graph {
                Some(g) => Ok(g),
                None => match token::resolve_token().and_then(|t| Graph::new(t, &version)) {
                    Ok(g) => {
                        let _ = tx.send(AuxMsg::Graph(g.clone()));
                        Ok(g)
                    }
                    Err(e) => Err(format!("{e:#}")),
                },
            };
            let msg = work(g, &tx);
            let _ = tx.send(msg);
            ctx2.request_repaint();
        });
    }

    // -----------------------------------------------------------------------
    // Analytics mode: reading the numbers
    // -----------------------------------------------------------------------

    /// Edit mode (the settings) or Analytics mode (the numbers).
    fn set_analytics(&mut self, on: bool) {
        if self.view.analytics == on {
            return;
        }
        self.view.analytics = on;
        self.rows_key = None;
        self.numbers_totals = None;
        self.view.save();
        self.status = if on {
            format!("Analytics mode: {}", Period::from_key(&self.view.period).label().to_lowercase())
        } else {
            "Edit mode".into()
        };
    }

    /// A round of reading failed: log it, and wait before it runs again by itself, the
    /// longer the more often it failed (`ReadFailure`).
    fn numbers_failed_now(&mut self, key: String, error: String, why: ReadFailure) {
        let n = self.numbers_failures.entry(key.clone()).or_insert(0);
        *n += 1;
        let wait = match why {
            ReadFailure::Token => Duration::from_secs(365 * 24 * 3600),
            ReadFailure::Limited => Duration::from_secs(15 * 60),
            ReadFailure::Other => Duration::from_secs((60u64 << (*n - 1).min(4)).min(15 * 60)),
        };
        self.push_log(format!("Numbers: {error}"));
        self.numbers_failed.insert(key, (error, Instant::now() + wait));
    }

    /// A round may start: it is not under way, and did not fail a moment ago.
    fn may_read(&self, key: &str, force: bool) -> bool {
        !self.numbers_busy.contains(key) && (force || self.numbers_failed.get(key).is_none_or(|(_, again)| Instant::now() >= *again))
    }

    /// A download of `account`, begun at `started`, ended with the account in Analytics
    /// mode: the numbers shown are read again too, as after ⟳ Refresh numbers, so that ⬇
    /// Download is never the wrong button for "the latest from Meta". Numbers read since
    /// the download began stay, and, not forced, they wait from 75% of the API limit.
    fn numbers_after_download(&mut self, account: &str, started: Instant) {
        if !self.view.analytics || self.ws.as_ref().is_none_or(|w| w.account.id != account) {
            return;
        }
        let since = chrono::Local::now() - chrono::Duration::from_std(started.elapsed()).unwrap_or_default();
        let round = format!("{account}|{}", Period::from_key(&self.view.period).key());
        let wanted = self.numbers_wanted.entry(round).or_insert(since);
        *wanted = (*wanted).max(since);
    }

    /// What is kept of an account's numbers (read from the data folder the first time).
    fn numbers_cache(&mut self, account: &str) -> &insights::Cache {
        self.numbers.entry(account.to_string()).or_insert_with(|| insights::Cache::load(account))
    }

    /// Meta's reading of the account's API use (%), from the last 10 minutes.
    fn api_use(&self, account: &str) -> Option<u32> {
        let u = self.graph.as_ref().and_then(|g| g.usage_of(account))?;
        (chrono::Local::now() - u.at < chrono::Duration::minutes(10)).then_some(u.pct)
    }

    /// Analytics mode: read what the window shows and has no numbers for: the period's
    /// numbers of the level shown and of the whole account, and the day by day of what
    /// Properties shows (when it is open). Nothing is read again just because time passed:
    /// numbers read for these days stay until ⟳ (`force`, F5), which reads what is shown
    /// at once and the rest as it is shown. The first read of a period also brings the
    /// other levels while the account is under half of Meta's API limit, so switching to
    /// them is instant. From 75% nothing is read by itself (the account's other tools
    /// count too, and at 100% Meta locks them all out).
    fn ensure_numbers(&mut self, ctx: &egui::Context, force: bool) {
        if !self.view.analytics || self.settings.logged_out {
            return;
        }
        let Some(ws) = &self.ws else { return };
        let account = ws.account.id.clone();
        let today = insights::account_today(ws);
        // What Properties shows: the item in focus, or the whole account.
        let target = self
            .focus
            .clone()
            .filter(|f| !model::is_temp_id(f) && ws.get(f).is_some_and(|e| e.kind != Kind::Creative))
            .unwrap_or_else(|| account.clone());
        let use_now = self.api_use(&account);
        if !force && use_now.is_some_and(|u| u >= 75) {
            return;
        }
        // Moving through rows with the arrows reads only the row stopped at, and picking
        // periods one after another only the period stopped at.
        if self.numbers_target.0 != target {
            self.numbers_target = (target.clone(), Instant::now());
        }
        if self.numbers_period.0 != self.view.period {
            self.numbers_period = (self.view.period.clone(), Instant::now());
            self.numbers_gen.fetch_add(1, Ordering::SeqCst);
        }
        let settled = force || self.numbers_target.1.elapsed() >= Duration::from_millis(600);
        let period_settled = force || self.numbers_period.1.elapsed() >= Duration::from_millis(600);
        if !settled || !period_settled {
            ctx.request_repaint_after(Duration::from_millis(650));
        }
        if !period_settled {
            return;
        }
        let period = Period::from_key(&self.view.period);
        let key = period.key();
        let round = format!("{account}|{key}");
        let wanted = self.numbers_wanted.get(&round).copied();
        let first = Level::of(self.level);
        let others = use_now.is_some_and(|u| u < 50);
        let show_daily = self.view.show_properties;
        let cache = self.numbers_cache(&account);
        let levels = insights::levels_to_read(cache, &period, today, first, others, wanted);
        let days = cache.rows(&key, Level::Account).and_then(insights::Rows::days);
        let daily_good = cache.daily(&key, &target).is_some_and(|d| insights::still_good(&d.day, d.fetched(), &period, today, wanted));
        let refused = cache.refused.clone();

        if !levels.is_empty() && self.may_read(&round, force) {
            self.numbers_busy.insert(round.clone());
            let ctx2 = ctx.clone();
            let (account, period) = (account.clone(), period.clone());
            let (generation, mine) = (self.numbers_gen.clone(), self.numbers_gen.load(Ordering::SeqCst));
            let refused = refused.clone();
            self.spawn_aux(ctx, move |g, tx| {
                let g = match g {
                    Ok(g) => g,
                    Err(e) => return AuxMsg::NumbersDone { key: round, error: Some(e), why: ReadFailure::Other },
                };
                let skip = refused.get(&g.version).cloned().unwrap_or_default();
                let (mut error, mut why) = (None, ReadFailure::Other);
                for level in levels {
                    // Another period was picked meanwhile: the rest is not shown any more.
                    if generation.load(Ordering::SeqCst) != mine {
                        break;
                    }
                    match insights::fetch(&g, &account, level, &period, today, &skip) {
                        Ok(rows) => {
                            let kept = insights::store(&account, |c| {
                                c.note_refused(&g.version, &rows.missing);
                                c.put_rows(&period.key(), level, rows.clone());
                            });
                            if let Err(e) = kept {
                                error.get_or_insert(format!("could not keep them on this computer: {e:#}"));
                            }
                            let version = g.version.clone();
                            let _ = tx.send(AuxMsg::Numbers { account: account.clone(), period: period.key(), level, rows, version });
                            ctx2.request_repaint();
                        }
                        Err(e) => {
                            if error.is_none() {
                                why = ReadFailure::of(&e);
                            }
                            error.get_or_insert(e.to_string());
                            if e.is_fatal() {
                                break;
                            }
                        }
                    }
                }
                AuxMsg::NumbersDone { key: round, error, why }
            });
        }

        let dkey = format!("{account}|{key}|{target}");
        if show_daily && settled && !daily_good && self.may_read(&dkey, force) {
            self.numbers_busy.insert(dkey);
            self.spawn_aux(ctx, move |g, _| {
                let (result, why, version) = match g {
                    Err(e) => (Err(e), ReadFailure::Other, String::new()),
                    Ok(g) => {
                        let skip = refused.get(&g.version).cloned().unwrap_or_default();
                        match insights::fetch_daily(&g, &target, &period, today, days, &skip) {
                            Ok(d) => {
                                let _ = insights::store(&account, |c| {
                                    c.note_refused(&g.version, &d.missing);
                                    c.put_daily(&period.key(), &target, d.clone());
                                });
                                (Ok(d), ReadFailure::Other, g.version.clone())
                            }
                            Err(e) => (Err(e.to_string()), ReadFailure::of(&e), g.version.clone()),
                        }
                    }
                };
                AuxMsg::Daily { account, period: period.key(), id: target, result, why, version }
            });
        }
    }

    fn log_out(&mut self) {
        self.settings.logged_out = true;
        self.save_settings();
        self.graph = None;
        *self.thumbs.graph.lock().unwrap() = None;
        self.token_check = None;
        self.pending_token = None;
        self.remote_accounts = None;
        self.welcome_switch = false;
        self.show_welcome = true;
        self.status = "Logged out: the editor will not use the access token until you log in again".into();
        self.push_log(self.status.clone());
    }

    // -----------------------------------------------------------------------
    // Welcome screen and the browser token bridge
    // -----------------------------------------------------------------------

    /// Start the localhost listener and open the helper page in the browser.
    fn start_bridge(&mut self, ctx: &egui::Context) {
        match crate::bridge::Bridge::start(Duration::from_secs(600)) {
            Ok(b) => {
                let url = b.landing_url();
                self.bridge = Some(b);
                ctx.open_url(egui::OpenUrl::new_tab(url));
                self.status = "Opened your browser — generate a token and click the bookmark".into();
                self.push_log(self.status.clone());
                ctx.request_repaint();
            }
            Err(e) => {
                self.status = format!("Could not start the local listener: {e}");
                self.push_log(self.status.clone());
            }
        }
    }

    /// Check whether the browser sent a token (or the wait ran out).
    fn poll_bridge(&mut self, ctx: &egui::Context) {
        let Some(b) = &self.bridge else { return };
        // Keep checking and keep the spinner moving while we wait.
        ctx.request_repaint_after(Duration::from_millis(400));
        match b.poll() {
            Some(crate::bridge::BridgeMsg::Token(t)) => {
                self.bridge = None;
                self.receive_token(ctx, t);
            }
            Some(crate::bridge::BridgeMsg::TimedOut) => {
                self.bridge = None;
                self.status = "The browser connection timed out — press “Connect via your browser” to try again.".into();
                self.push_log(self.status.clone());
            }
            // A Facebook login never comes back through the bookmark's listener.
            Some(crate::bridge::BridgeMsg::Code(_) | crate::bridge::BridgeMsg::LoginFailed(_)) | None => {}
        }
    }

    /// Open the login server's token page in the browser, for a token to paste: the way
    /// when "Log in with Facebook" can't bring the token back by itself.
    fn open_token_page(&mut self, ctx: &egui::Context) {
        ctx.open_url(egui::OpenUrl::new_tab(crate::login::token_page_url(&self.settings)));
        self.status = "Opened the token page in your browser: log in with Facebook there, copy the token and paste it here".into();
        self.push_log(self.status.clone());
    }

    /// "Log in with Facebook": start the listener and open Meta's login dialog.
    fn start_login(&mut self, ctx: &egui::Context) {
        let Some(cfg) = crate::login::LoginConfig::from_settings(&self.settings) else {
            self.status = "Log in with Facebook is not set up: no Meta app (see Settings)".into();
            return;
        };
        let flow = (|| -> anyhow::Result<LoginFlow> {
            let bridge = crate::bridge::Bridge::start(Duration::from_secs(600))?;
            let pkce = crate::login::Pkce::new()?;
            let url = crate::login::dialog_url(&cfg, &bridge.oauth_state(), &pkce, &crate::login::random_nonce()?);
            Ok(LoginFlow { bridge, pkce, cfg, url })
        })();
        match flow {
            Ok(f) => {
                ctx.open_url(egui::OpenUrl::new_tab(f.url.clone()));
                self.login = Some(f);
                self.bridge = None;
                self.login_error = None;
                self.status = "Opened Facebook in your browser: approve Offline Ads Editor there".into();
                self.push_log(self.status.clone());
                ctx.request_repaint();
            }
            Err(e) => {
                self.status = format!("Could not start the login: {e:#}");
                self.push_log(self.status.clone());
            }
        }
    }

    /// Check whether Meta's login came back (or the wait ran out). When a code arrives,
    /// fetch and store the token on a thread.
    fn poll_login(&mut self, ctx: &egui::Context) {
        let Some(f) = &self.login else { return };
        ctx.request_repaint_after(Duration::from_millis(400));
        let msg = f.bridge.poll();
        if matches!(msg, Some(crate::bridge::BridgeMsg::Code(_) | crate::bridge::BridgeMsg::LoginFailed(_))) {
            // The browser is back from Facebook: bring the user back to the editor, where
            // the token arrives by itself.
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        match msg {
            Some(crate::bridge::BridgeMsg::Code(code)) => {
                let Some(LoginFlow { cfg, pkce, .. }) = self.login.take() else { return };
                self.login_finishing = true;
                self.status = "Logged in on Facebook: getting your token…".into();
                self.push_log(self.status.clone());
                let tx = self.aux_tx.clone();
                let ctx2 = ctx.clone();
                std::thread::spawn(move || {
                    let r = crate::login::finish(&cfg, &code, &pkce)
                        .and_then(|t| token::store_token(&t.token).map(|()| t.note))
                        .map_err(|e| format!("{e:#}"));
                    let _ = tx.send(AuxMsg::LoginDone(r));
                    ctx2.request_repaint();
                });
            }
            Some(crate::bridge::BridgeMsg::LoginFailed(why)) => {
                self.login = None;
                self.status = format!("The Facebook login did not finish: {why}");
                self.push_log(self.status.clone());
                self.login_error = Some(why);
            }
            Some(crate::bridge::BridgeMsg::TimedOut) => {
                self.login = None;
                self.status = "The Facebook login timed out: press \u{201c}Log in with Facebook\u{201d} to try again".into();
                self.push_log(self.status.clone());
            }
            Some(crate::bridge::BridgeMsg::Token(t)) => {
                self.login = None;
                self.receive_token(ctx, t);
            }
            None => {}
        }
    }

    /// Days until the token in use stops working (its expiry or Meta's data access
    /// window), if the last check knows.
    fn login_days_left(&self) -> Option<i64> {
        let Some(Ok((info, _, _))) = &self.token_check else { return None };
        crate::login::days_left(info.expires_at, info.data_access_expires_at, chrono::Utc::now().timestamp())
    }

    /// Use a token for this session (from the bridge or a paste) and validate it. It is
    /// remembered so the welcome screen can offer to save it.
    fn receive_token(&mut self, ctx: &egui::Context, token: String) {
        self.pending_token = Some(token.clone());
        self.token_input = token.clone();
        self.welcome_switch = false;
        self.settings.logged_out = false;
        self.thumbs.reset_token();
        self.status = "Token received — checking it with Meta…".into();
        self.push_log(self.status.clone());
        // Validates it and, on success, makes it the active client for this session.
        self.start_token_check(ctx, Some(token));
    }

    /// Store a token in the password store (and start using it) in the background.
    fn save_token(&mut self, ctx: &egui::Context, token: String) {
        self.token_busy = true;
        let tx = self.aux_tx.clone();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(AuxMsg::TokenSaved(token::store_token(&token).map_err(|e| format!("{e:#}"))));
            ctx2.request_repaint();
        });
    }

    fn draw_welcome(&mut self, ctx: &egui::Context) {
        let mut open = self.show_welcome;
        let skin = self.skin.clone();

        // When the screen opens, look up the stored token once to see if we're already
        // connected. If logged out, we know we aren't: show the connect flow straight away.
        if self.token_check.is_none() && !self.token_busy && !self.settings.logged_out && self.pending_token.is_none() {
            self.start_token_check(ctx, None);
        }

        // Snapshots, so the closure can mutate self without fighting the borrow checker.
        let checking = self.token_busy;
        let result = self.token_check.clone();
        let logged_out = self.settings.logged_out;
        let has_pending = self.pending_token.is_some();
        let bridge = self.bridge.as_ref().map(|b| (b.started.elapsed().as_secs(), b.bookmarklet(), b.landing_url()));
        let switch = self.welcome_switch;
        let login_ready = crate::login::LoginConfig::from_settings(&self.settings).is_some();
        let login_wait = self.login.as_ref().map(|l| (l.bridge.started.elapsed().as_secs(), l.url.clone()));
        let login_finishing = self.login_finishing;
        let login_error = self.login_error.clone();
        let days_left = self.login_days_left();
        // The connect card (Log in with Facebook, the token page) comes first; the other ways
        // wait behind "Other ways to connect" unless one of them is under way.
        let show_other = self.welcome_more || bridge.is_some();
        let page_url = crate::login::token_page_url(&self.settings);
        let app_name = if self.settings.login_app_id.trim().is_empty() { "Offline Ads Editor" } else { "your Meta app" };

        theme::window(ctx, skin.as_ref(), "Welcome", &mut open, 680.0, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                let info = result.as_ref().and_then(|r| r.as_ref().ok());
                let connected = info.is_some_and(|(i, _, _)| i.valid);

                ui.heading("Connect your Meta account");
                ui.label(
                    RichText::new(
                        "The editor works offline, but it needs a Meta access token (it starts with EAA) to download your ad accounts and push changes back.",
                    )
                    .color(gray()),
                );
                ui.add_space(10.0);

                if connected && !switch {
                    // ---------------------------------------------------- connected
                    if let Some((i, source, masked)) = info {
                        ui.group(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new("✔ Connected").color(green()).strong());
                                ui.label(format!("as {} ({})", i.user_name, i.user_id));
                            });
                            egui::Grid::new("welcome_info").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                                if !i.app_name.is_empty() {
                                    ui.label("App");
                                    ui.label(&i.app_name);
                                    ui.end_row();
                                }
                                ui.label("Token");
                                ui.label(format!("{masked} · from {source}"));
                                ui.end_row();
                                ui.label("Expires");
                                ui.label(expiry_text(i.expires_at));
                                ui.end_row();
                                if i.data_access_expires_at.is_some() {
                                    ui.label("Data access until");
                                    ui.label(expiry_text(i.data_access_expires_at));
                                    ui.end_row();
                                }
                            });
                            let missing = i.missing_scopes();
                            if !missing.is_empty() {
                                ui.label(RichText::new(format!("Missing {}: downloads or uploads will fail.", missing.join(", "))).color(red()));
                            }
                        });
                        if let Some(d) = days_left.filter(|d| *d <= 14) {
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                let text = if d < 0 { "This login has ended.".to_string() } else { format!("This login ends in {d} days.") };
                                ui.label(RichText::new(text).color(amber()));
                                if ui.button("Log in again").on_hover_text("Opens Facebook in your browser; the new token comes back here by itself").clicked() {
                                    self.welcome_switch = true;
                                    if login_ready {
                                        self.start_login(&ui.ctx().clone());
                                    } else {
                                        self.open_token_page(ui.ctx());
                                    }
                                }
                            });
                        }
                        if has_pending && source.starts_with("this session") {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if ui.button(format!("💾 Save to {}", crate::keychain::STORE_SHORT)).on_hover_text("Keep this token so the editor and your other tools find it next time").clicked()
                                    && let Some(t) = self.pending_token.clone()
                                {
                                    self.save_token(&ui.ctx().clone(), t);
                                }
                                ui.label(RichText::new("so you don't reconnect next time").color(gray()).small());
                            });
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui.add(egui::Button::new(RichText::new("Open your ad accounts").strong())).clicked() {
                                self.local_list = model::list_workspaces();
                                // Read once a session; "⟳ Reload" in the window reads them again.
                                if !matches!(self.remote_accounts, Some(Ok(_))) {
                                    self.acts.push(Act::LoadAccounts);
                                }
                                self.show_open = true;
                                self.show_welcome = false;
                            }
                            if ui.button("Use a different token").clicked() {
                                self.welcome_switch = true;
                            }
                            if ui.button("Log out").clicked() {
                                self.log_out();
                            }
                        });
                    }
                } else {
                    // ---------------------------------------------------- connect
                    if checking {
                        ui.horizontal(|ui| {
                            ui.add(egui::Spinner::new());
                            ui.label("Looking for a saved token…");
                        });
                        ui.add_space(6.0);
                    } else if let Some(Err(e)) = result.as_ref()
                        && !logged_out
                        && !e.starts_with(token::NO_TOKEN)
                    {
                        ui.label(RichText::new(format!("No saved token in use: {e}")).color(amber()).small());
                        ui.add_space(4.0);
                    }
                    if logged_out {
                        ui.horizontal(|ui| {
                            if ui.button("Use my saved token").on_hover_text("You logged out earlier; start using the stored token again").clicked() {
                                self.settings.logged_out = false;
                                self.save_settings();
                                self.thumbs.reset_token();
                                self.start_token_check(&ui.ctx().clone(), None);
                            }
                            ui.label(RichText::new("if you logged out earlier").color(gray()).small());
                        });
                        ui.add_space(8.0);
                    }

                    // Log in with Facebook, the main and recommended way; the token page and a
                    // paste field under it.
                    let step = if !login_ready {
                        LoginStep::Off
                    } else if login_finishing {
                        LoginStep::Finishing
                    } else if let Some((secs, _)) = &login_wait {
                        LoginStep::Waiting(*secs)
                    } else {
                        LoginStep::Ready(login_error.as_deref())
                    };
                    match connect_card(ui, skin.as_ref(), app_name, step, &page_url, &mut self.token_input, checking) {
                        Some(CardAct::LogIn) => self.start_login(&ui.ctx().clone()),
                        Some(CardAct::Reopen) => {
                            if let Some((_, url)) = &login_wait {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(url.as_str()));
                            }
                        }
                        Some(CardAct::Cancel) => self.login = None,
                        Some(CardAct::OpenPage) => self.open_token_page(ui.ctx()),
                        Some(CardAct::Save(t)) => self.save_token(&ui.ctx().clone(), t),
                        Some(CardAct::Session(t)) => self.receive_token(&ui.ctx().clone(), t),
                        None => {}
                    }
                    ui.add_space(8.0);
                    if !show_other && ui.link("Other ways to connect").clicked() {
                        self.welcome_more = true;
                    }
                    if show_other {
                        // The browser bridge.
                        ui.group(|ui| {
                            ui.label(RichText::new("⚡ Connect through your browser").strong());
                            match &bridge {
                                None => {
                                    ui.label(
                                        RichText::new("Opens a page with a one-click bookmark that sends your token straight into the editor — no copy and paste.")
                                            .color(gray())
                                            .small(),
                                    );
                                    ui.add_space(6.0);
                                    if ui.add(egui::Button::new(RichText::new("Connect via your browser").strong())).clicked() {
                                        self.start_bridge(&ui.ctx().clone());
                                    }
                                }
                                Some((secs, mark, url)) => {
                                    ui.horizontal(|ui| {
                                        ui.add(egui::Spinner::new());
                                        ui.label(format!("Waiting for your token from the browser… ({secs}s)"));
                                    });
                                    ui.add_space(4.0);
                                    ui.label("1.  On the page that opened, drag “⚡ Send token to editor” up to your bookmarks bar.");
                                    ui.label("2.  Open the Graph API Explorer, pick your app, add ads_read + ads_management, click Generate.");
                                    ui.label("3.  On that page, click the ⚡ bookmark. The token lands here automatically.");
                                    ui.add_space(6.0);
                                    ui.horizontal_wrapped(|ui| {
                                        if ui.button("Open the page again").clicked() {
                                            ui.ctx().open_url(egui::OpenUrl::new_tab(url.as_str()));
                                        }
                                        if ui.button("Open Graph API Explorer").clicked() {
                                            ui.ctx().open_url(egui::OpenUrl::new_tab(crate::bridge::EXPLORER_URL));
                                        }
                                        if ui.button("Copy bookmarklet").on_hover_text("Can't drag it? Make a new bookmark and paste this as its address").clicked() {
                                            ui.ctx().copy_text(mark.clone());
                                        }
                                        if ui.button("Cancel").clicked() {
                                            self.bridge = None;
                                        }
                                    });
                                }
                            }
                        });
                        ui.add_space(6.0);
                        ui.collapsing(format!("Other ways (environment variable, {})", crate::keychain::STORE_SHORT), |ui| {
                            ui.label(
                                RichText::new("You can also set the META_ACCESS_TOKEN environment variable or store the secret yourself. Settings and the online guide have the details.")
                                    .color(gray())
                                    .small(),
                            );
                            if ui.button("Open Settings").clicked() {
                                self.show_settings = true;
                            }
                        });
                    }
                    if switch {
                        ui.add_space(6.0);
                        if ui.button("← Back").clicked() {
                            self.welcome_switch = false;
                        }
                    }
                }
            });
        });
        self.show_welcome = open && self.show_welcome;
    }

    // -----------------------------------------------------------------------
    // Jobs
    // -----------------------------------------------------------------------

    fn spawn<F>(&mut self, ctx: &egui::Context, label: &str, work: F)
    where
        F: FnOnce(&Graph, &mut dyn FnMut(String)) -> JobMsg + Send + 'static,
    {
        if self.busy() {
            return;
        }
        let (tx, rx) = channel();
        let ctx2 = ctx.clone();
        if let Some(g) = &self.graph {
            g.reset_cancel();
        }
        let graph = self.graph.clone();
        let version = self.api_version();
        std::thread::spawn(move || {
            let g = match graph {
                Some(g) => g,
                None => match token::resolve_token().and_then(|t| Graph::new(t, &version)) {
                    Ok(g) => {
                        let _ = tx.send(JobMsg::Graph(g.clone()));
                        g
                    }
                    Err(e) => {
                        let _ = tx.send(JobMsg::Log(format!("Token: {e:#}")));
                        let _ = tx.send(JobMsg::Checked(Err(format!("{e:#}"))));
                        ctx2.request_repaint();
                        return;
                    }
                },
            };
            let tx_log = tx.clone();
            let ctx_log = ctx2.clone();
            let mut log = move |m: String| {
                let _ = tx_log.send(JobMsg::Log(m));
                ctx_log.request_repaint();
            };
            let msg = work(&g, &mut log);
            let _ = tx.send(msg);
            ctx2.request_repaint();
        });
        self.job = Some(Job { label: label.to_string(), rx, started: Instant::now(), reload_on_crash: false });
        self.push_log(format!("{label}…"));
    }

    fn poll_job(&mut self) {
        let Some(job) = &self.job else { return };
        let mut msgs = Vec::new();
        let mut gone = false;
        loop {
            match job.rx.try_recv() {
                Ok(m) => msgs.push(m),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    gone = true;
                    break;
                }
            }
        }
        let label = job.label.clone();
        let reload_on_crash = job.reload_on_crash;
        let started = job.started;
        let mut finished = false;
        for m in msgs {
            match m {
                JobMsg::Log(s) => self.push_log(s),
                JobMsg::Graph(g) => self.set_graph(g),
                JobMsg::Accounts(r) => {
                    finished = true;
                    if let Err(e) = &r {
                        self.push_log(format!("Accounts: {e}"));
                    }
                    self.remote_accounts = Some(r);
                    self.remote_accounts_user = self.token_check.as_ref().and_then(|c| c.as_ref().ok()).map(|(i, _, _)| i.user_id.clone());
                }
                JobMsg::Pulled(r) => {
                    finished = true;
                    match r {
                        Ok(done) => {
                            let (ws, rep) = *done;
                            for c in &rep.conflicts {
                                self.push_log(format!("conflict: {c}"));
                            }
                            for o in &rep.orphans {
                                self.push_log(format!("warning: {o}"));
                            }
                            self.push_log(format!("Download finished: {}", rep.summary()));
                            self.status = format!("Downloaded: {}", rep.summary());
                            let path = model::workspace_path(&ws.account.id);
                            let path = self.path.clone().filter(|p| {
                                self.ws.as_ref().is_some_and(|w| w.account.id == ws.account.id) && p.exists()
                            }).unwrap_or(path);
                            self.saver.save(path.clone(), ws.clone());
                            self.local_list = model::list_workspaces();
                            let new_tab = self.pending_new_tab.take().is_some_and(|a| a == ws.account.id);
                            let account = ws.account.id.clone();
                            self.show_downloaded(ws, path, new_tab);
                            self.show_open = false;
                            self.numbers_after_download(&account, started);
                        }
                        Err(e) => {
                            self.pending_new_tab = None;
                            self.status = format!("Download failed: {e}");
                            self.push_log(format!("Download failed: {e}"));
                        }
                    }
                }
                JobMsg::Checked(r) => {
                    finished = true;
                    match r {
                        Ok(rep) => {
                            self.status = format!("Check: {}", rep.summary());
                            self.push_log(self.status.clone());
                            self.last_run = Some(LastRun { title: "Check (validate only)".into(), report: rep });
                            self.bottom_tab = 1;
                            self.bottom_open = true;
                        }
                        Err(e) => self.status = format!("{label} failed: {e}"),
                    }
                }
                JobMsg::Pushed(r) => {
                    finished = true;
                    match r {
                        Ok(done) => {
                            let (ws, rep, disk) = *done;
                            self.status = format!("Push: {}", rep.summary());
                            self.push_log(self.status.clone());
                            // The push saved as it went: the file is as it left it.
                            if let Some(p) = self.path.clone() {
                                self.remember_disk(&p, disk);
                            }
                            self.set_workspace(ws, None);
                            self.save();
                            self.last_run = Some(LastRun { title: "Push".into(), report: rep });
                            self.bottom_tab = 1;
                            self.bottom_open = true;
                        }
                        Err(e) => {
                            self.status = format!("Push failed: {e}");
                            self.push_log(self.status.clone());
                            // The thread saved after every write; reload what it saved.
                            if let Some(p) = self.path.clone() {
                                self.open_path(p);
                            }
                        }
                    }
                }
            }
        }
        // The thread ended without sending its result: it panicked (see crash.log).
        if gone && !finished {
            finished = true;
            self.status = format!("{label} stopped unexpectedly. Report: {}", crate::crash::log_path().display());
            self.push_log(self.status.clone());
            if reload_on_crash && let Some(p) = self.path.clone() {
                self.open_path(p);
            }
        }
        if finished {
            self.job = None;
        }
    }

    fn start_pull(&mut self, ctx: &egui::Context, mut ws: Workspace) {
        let opts = PullOptions {
            include_archived: self.pull_archived || ws.pull_options.include_archived,
            campaigns: if self.pull_campaigns.trim().is_empty() {
                ws.pull_options.campaigns.clone()
            } else {
                self.pull_campaigns
                    .split([',', ' ', ';', '\n'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            },
        };
        let label = format!("Downloading {}", if ws.account.name.is_empty() { &ws.account.id } else { &ws.account.name });
        self.spawn(ctx, &label, move |g, log| {
            let r = sync::pull(g, &mut ws, &opts, log);
            JobMsg::Pulled(r.map(|rep| Box::new((ws, rep))).map_err(|e| format!("{e:#}")))
        });
    }

    // -----------------------------------------------------------------------
    // Rows
    // -----------------------------------------------------------------------

    /// Column filters in use at `level`: those typed under a column the mode shows.
    fn active_filters(&self, level: Kind) -> Vec<(String, String)> {
        let cols = self.view.columns_in(level, self.view.analytics);
        let mut f: Vec<(String, String)> = self
            .col_filters
            .iter()
            .filter(|((k, c), v)| *k == level && !v.trim().is_empty() && cols.contains(c))
            .map(|((_, c), v)| (c.clone(), v.clone()))
            .collect();
        f.sort();
        f
    }

    /// Analytics mode: the numbers of the level shown, for the period (None in Edit
    /// mode, or before they are read).
    fn level_numbers(&self) -> Option<&insights::Rows> {
        let ws = self.ws.as_ref().filter(|_| self.view.analytics)?;
        self.numbers.get(&ws.account.id)?.rows(&self.view.period, Level::of(self.level))
    }

    /// Analytics mode leaves out what did not deliver (once the numbers are read).
    fn hides_undelivered(&self) -> bool {
        self.view.analytics && self.view.only_delivered && self.level_numbers().is_some()
    }

    fn refresh_rows(&mut self) {
        use std::hash::{Hash, Hasher};
        let filters = self.active_filters(self.level);
        let parents = self.ws.as_ref().map(|ws| view::ParentFilter::of(ws, &self.selected)).unwrap_or_default();
        let analytics = self.view.analytics;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.rev.hash(&mut h);
        self.level.hash(&mut h);
        // Only the selection above the level shown changes which rows it has.
        parents.limiting(self.level).hash(&mut h);
        self.search.hash(&mut h);
        (self.view.show as u8).hash(&mut h);
        self.only.hash(&mut h);
        self.view.hide_deleted.hash(&mut h);
        let sort = self.view.sort_in(self.level, analytics).cloned();
        sort.as_ref().map(|s| (s.column.clone(), s.ascending)).hash(&mut h);
        filters.hash(&mut h);
        analytics.hash(&mut h);
        if analytics {
            self.view.period.hash(&mut h);
            self.view.only_delivered.hash(&mut h);
            self.numbers_rev.hash(&mut h);
        }
        let key = h.finish();
        if self.rows_key == Some(key) {
            return;
        }
        self.rows_key = Some(key);
        let Some(ws) = &self.ws else {
            self.rows.clear();
            return;
        };
        if self.stats_rev != self.rev {
            self.stats = view::Stats::compute(ws);
            self.stats_rev = self.rev;
        }
        let q = self.search.trim().to_lowercase();
        // A favorite of picked items: only them and what is inside them.
        let only: Option<HashSet<String>> = (!self.only.is_empty()).then(|| session::only_ids(ws, &self.only, self.level));
        let in_scope: Vec<&Entity> = ws
            .of_kind(self.level)
            .filter(|e| only.as_ref().is_none_or(|o| o.contains(&e.id)))
            // Like Ads Manager: what is selected at the levels above limits this one.
            .filter(|e| parents.keeps(ws, e))
            .collect();
        self.rows_total = in_scope.len();
        let show = self.view.show;
        let hide_deleted = self.view.hide_deleted;
        let stats = &self.stats;
        let numbers = self.level_numbers();
        let undelivered = self.hides_undelivered();
        let (currency, lib) = (ws.account.currency.as_str(), &ws.library);
        let cell_of = |e: &Entity, col: &str| -> view::Cell {
            if insights::is_metric(col) {
                insights::cell(numbers.and_then(|n| n.rows.get(&e.id)), col, currency, lib)
            } else {
                view::cell(ws, stats, e, col)
            }
        };
        let mut rows: Vec<String> = in_scope
            .into_iter()
            // "With pending changes" also shows what has changes inside it.
            .filter(|e| show.matches(e) || matches!(show, RowShow::Changed) && stats.inside.contains_key(&e.id))
            .filter(|e| !hide_deleted || !view::is_archived_or_deleted(e))
            .filter(|e| !undelivered || numbers.and_then(|n| n.rows.get(&e.id)).is_some_and(Metrics::delivered))
            .filter(|e| q.is_empty() || e.id.contains(&q) || e.name().to_lowercase().contains(&q))
            .filter(|e| filters.iter().all(|(col, f)| view::cell_matches(&cell_of(e, col), f)))
            .map(|e| e.id.clone())
            .collect();
        if let Some(spec) = sort {
            view::sort_ids_by(&mut rows, spec.ascending, |id| ws.get(id).map_or(view::SortKey::Empty, |e| cell_of(e, &spec.column).sort));
        }
        self.rows = rows;
    }

    /// Analytics mode: the totals the table's header shows, over the selected rows (two
    /// or more) or else every row shown: (what they add up, the totals).
    fn header_totals(&mut self, sel: &[String]) -> Option<(String, Metrics)> {
        use std::hash::{Hash, Hasher};
        let numbers = self.level_numbers()?;
        let over: &[String] = if sel.len() >= 2 { sel } else { &self.rows };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.rows_key.hash(&mut h);
        self.numbers_rev.hash(&mut h);
        over.hash(&mut h);
        let key = h.finish();
        if let Some((k, what, t)) = &self.numbers_totals
            && *k == key
        {
            return Some((what.clone(), t.clone()));
        }
        let t = Metrics::total(over.iter().filter_map(|id| numbers.rows.get(id)));
        let what = if sel.len() >= 2 { format!("{} selected", sel.len()) } else { n_of(over.len(), self.level) };
        self.numbers_totals = Some((key, what.clone(), t.clone()));
        Some((what, t))
    }

    // -----------------------------------------------------------------------
    // Applying actions
    // -----------------------------------------------------------------------

    fn apply_acts(&mut self, ctx: &egui::Context) {
        let acts = std::mem::take(&mut self.acts);
        for act in acts {
            self.apply(ctx, act);
        }
    }

    fn apply(&mut self, ctx: &egui::Context, act: Act) {
        // Actions that do not need a workspace.
        match &act {
            Act::LoadAccounts => {
                self.spawn(ctx, "Loading ad accounts from Meta", |g, _| {
                    JobMsg::Accounts(api::list_ad_accounts(g).map_err(|e| e.to_string()))
                });
                return;
            }
            Act::Download(account, new_tab) => {
                if self.dirty {
                    self.save();
                }
                self.flush_saves();
                // Start from the copy in memory when the account is open.
                let ws = if let Some(w) = self.ws.as_ref().filter(|w| &w.account.id == account) {
                    w.clone()
                } else if let Some((w, _)) = self.parked.get(account) {
                    w.clone()
                } else {
                    let p = model::workspace_path(account);
                    if !p.exists() {
                        Workspace::new(account)
                    } else {
                        // Remembered, so saving the download keeps what another program
                        // saves to the file meanwhile.
                        match OnDisk::load(&p) {
                            Ok(d) => {
                                let w = d.ws.clone();
                                self.remember_disk(&p, d);
                                w
                            }
                            Err(e) => {
                                // Starting from an empty copy would write over the file
                                // and lose its local changes.
                                let msg = format!(
                                    "Download stopped: {} could not be read ({e:#}), and downloading would replace it. Move that file away to download the account fresh.",
                                    p.display()
                                );
                                self.status = msg.clone();
                                self.push_log(msg);
                                return;
                            }
                        }
                    }
                };
                self.pending_new_tab = new_tab.then(|| account.clone());
                self.start_pull(ctx, ws);
                return;
            }
            Act::MoveTab(i, d) => {
                let (i, j) = (*i, *i as isize + *d);
                if j >= 0 && (j as usize) < self.tabs.len() && i < self.tabs.len() {
                    let j = j as usize;
                    self.store_active_tab();
                    self.tabs.swap(i, j);
                    if self.active_tab == i {
                        self.active_tab = j;
                    } else if self.active_tab == j {
                        self.active_tab = i;
                    }
                    self.save_session();
                }
                return;
            }
            Act::RenameTab(i, name) => {
                if let Some(t) = self.tabs.get_mut(*i) {
                    t.name = name.as_ref().map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                }
                self.save_session();
                return;
            }
            Act::AddFavorite(kind) => {
                self.add_favorite(*kind);
                return;
            }
            Act::UpdateFavorite(i) => {
                self.update_favorite(*i);
                return;
            }
            Act::RenameFavorite(i, name) => {
                if let Some(f) = self.favorites.get_mut(*i).filter(|_| !name.trim().is_empty()) {
                    f.name = name.trim().to_string();
                    if f.kind == FavKind::Items {
                        f.view.only_name = f.name.clone();
                    }
                }
                self.save_favorites();
                return;
            }
            Act::MoveFavorite(i, d) => {
                let j = *i as isize + *d;
                if j >= 0 && (j as usize) < self.favorites.len() && *i < self.favorites.len() {
                    self.favorites.swap(*i, j as usize);
                    self.save_favorites();
                }
                return;
            }
            Act::DeleteFavorite(i) => {
                if *i < self.favorites.len() {
                    let f = self.favorites.remove(*i);
                    self.status = format!("Removed “{}” from favorites", f.name);
                    self.save_favorites();
                }
                return;
            }
            Act::ClearOnly => {
                self.only.clear();
                self.only_name.clear();
                self.rows_key = None;
                self.save_session();
                return;
            }
            Act::SetAnalytics(on) => {
                self.set_analytics(*on);
                return;
            }
            Act::SetPeriod(p) => {
                self.view.period = p.key();
                self.rows_key = None;
                self.numbers_totals = None;
                self.view.save();
                self.status = format!("Numbers for {}", p.label().to_lowercase());
                return;
            }
            Act::RefreshNumbers => {
                if self.view.analytics {
                    // What is shown now; the other levels and items as they are shown.
                    if let Some(ws) = &self.ws {
                        let round = format!("{}|{}", ws.account.id, Period::from_key(&self.view.period).key());
                        self.numbers_wanted.insert(round, chrono::Local::now());
                    }
                    self.ensure_numbers(ctx, true);
                } else {
                    self.status = format!("The numbers are in Analytics mode ({})", keys::key_text(Cmd::Analytics));
                }
                return;
            }
            // Something new is made in Edit mode, where its settings are.
            Act::NewCampaign | Act::NewAdSet(_) | Act::NewAd(_) | Act::Duplicate(..) | Act::Paste(_) if self.view.analytics => {
                self.set_analytics(false);
            }
            _ => {}
        }
        // Actions that change what the window shows wait for downloads and uploads.
        if matches!(
            act,
            Act::OpenAccount(..) | Act::SwitchTab(_) | Act::NewTab(_) | Act::CloseTab(_) | Act::CloseOtherTabs(_) | Act::OpenFavorite(..)
        ) {
            if self.busy() {
                self.status = "Wait for the current download or upload to finish".into();
                return;
            }
            match act {
                Act::OpenAccount(account, new_tab) => {
                    let v = self.fresh_view(&account);
                    let ok = if new_tab || self.tabs.is_empty() { self.open_tab(v) } else { self.navigate(v) };
                    if ok {
                        self.show_open = false;
                        if let Some(ws) = &self.ws {
                            let m = format!("Opened {} ({})", ws.account.name, ws.account.id);
                            self.push_log(m);
                        }
                    }
                }
                Act::SwitchTab(i) => self.switch_tab(i),
                Act::NewTab(kind) => {
                    let v = match (kind, &self.ws) {
                        (NewTab::SameAccount, Some(w)) => Some(self.fresh_view(&w.account.id)),
                        (NewTab::Duplicate, Some(_)) => Some(self.capture_view()),
                        _ => None,
                    };
                    match v {
                        Some(v) => {
                            let name = self.tabs.get(self.active_tab).and_then(|t| t.name.clone());
                            if self.open_tab(v) && matches!(kind, NewTab::Duplicate) {
                                self.tabs[self.active_tab].name = name;
                            }
                        }
                        None => {
                            self.local_list = model::list_workspaces();
                            self.open_in_new_tab = true;
                            self.show_open = true;
                        }
                    }
                }
                Act::CloseTab(i) => self.close_tab(i),
                Act::CloseOtherTabs(i) => {
                    if i < self.tabs.len() {
                        self.store_active_tab();
                        let keep = self.tabs[i].clone();
                        let was_active = i == self.active_tab;
                        self.tabs = vec![keep];
                        self.active_tab = 0;
                        if was_active {
                            self.gc_accounts();
                            self.save_session();
                        } else {
                            self.show_tab(0);
                        }
                    }
                }
                Act::OpenFavorite(i, new_tab) => self.open_favorite(i, new_tab),
                _ => {}
            }
            return;
        }
        // Edits can be undone: keep the entities as they are before this one (typing on
        // in the same field joins the step it started).
        let now = Instant::now();
        let undo_step = undo_label(&act).and_then(|(label, key)| {
            let ws = self.ws.as_ref()?;
            let h = self.history.entry(ws.account.id.clone()).or_default();
            let before = (!h.continues(key.as_deref(), now)).then(|| ws.entities.clone());
            Some((label, key, before))
        });
        let Some(ws) = self.ws.as_mut() else { return };
        let mut external = true;
        let mut dirty = true;
        match act {
            Act::Focus { id, row } => {
                let mods = ctx.input(|i| i.modifiers);
                if mods.command {
                    if !self.selected.remove(&id) {
                        self.selected.insert(id.clone());
                    }
                } else if mods.shift && self.anchor.is_some() && row.is_some() {
                    let (a, b) = (self.anchor.unwrap(), row.unwrap());
                    let (lo, hi) = (a.min(b), a.max(b));
                    // Only this level's selection changes: the levels above keep theirs.
                    clear_level(&mut self.selected, ws, self.level);
                    self.selected.extend(self.rows[lo..=hi.min(self.rows.len().saturating_sub(1))].iter().cloned());
                } else {
                    clear_level(&mut self.selected, ws, self.level);
                    self.selected.insert(id.clone());
                    self.anchor = row;
                }
                if row.is_some() && !mods.shift {
                    self.anchor = row;
                }
                if self.focus.as_deref() != Some(id.as_str()) {
                    self.buffers.clear();
                    self.buffer_errors.clear();
                }
                self.focus = Some(id);
                return;
            }
            Act::TreePick(id) => {
                let add = ctx.input(|i| i.modifiers.command);
                let picked = id.as_deref().and_then(|i| ws.get(i)).map(|e| (e.id.clone(), e.kind, ws.campaign_of(e).map(str::to_string)));
                match picked {
                    // "All campaigns": nothing picked above; back to the campaigns.
                    None => {
                        self.selected.clear();
                        self.level = Kind::Campaign;
                    }
                    Some((eid, kind, campaign)) => {
                        let campaigns_picked = !view::ParentFilter::of(ws, &self.selected).campaigns.is_empty();
                        if !add {
                            // Like opening it in Ads Manager: only it is picked (an ad set
                            // with its campaign), and the level below shows.
                            self.selected.clear();
                        }
                        if add && self.selected.contains(&eid) {
                            self.selected.remove(&eid);
                        } else {
                            self.selected.insert(eid.clone());
                            // An ad set counts inside the picked campaigns: pick its own.
                            if kind == Kind::AdSet
                                && (!add || campaigns_picked)
                                && let Some(c) = campaign
                            {
                                self.selected.insert(c);
                            }
                        }
                        self.level = if kind == Kind::Campaign { Kind::AdSet } else { Kind::Ad };
                        if self.focus.as_deref() != Some(eid.as_str()) {
                            self.buffers.clear();
                        }
                        self.focus = Some(eid);
                    }
                }
                self.anchor = None;
                return;
            }
            Act::ClearSelection(level) => {
                clear_level(&mut self.selected, ws, level);
                self.anchor = None;
                return;
            }
            Act::SetField(id, key, v) => {
                external = false;
                if let Err(e) = edit::set_value(ws, &id, key, v) {
                    self.buffer_errors.insert(format!("{id}|{key}"), e.to_string());
                    dirty = false;
                }
            }
            Act::RevertField(id, key) => edit::revert_field(ws, &id, key),
            Act::SetAdTexts { ad, slot, values, structural } => {
                external = structural;
                if let Err(e) = edit::set_ad_texts(ws, &ad, slot, &values) {
                    self.status = e.to_string();
                }
            }
            Act::SetCreativeField(ad, key, v) => {
                external = false;
                if let Err(e) = edit::set_ad_creative_value(ws, &ad, key, v) {
                    self.buffer_errors.insert(format!("{ad}|{key}"), e.to_string());
                    dirty = false;
                }
            }
            Act::RevertCreativeField(ad, key) => {
                if let Err(e) = edit::revert_ad_creative_value(ws, &ad, key) {
                    self.status = e.to_string();
                }
            }
            Act::SetAdMedia { ad, rule, media } => {
                if let Err(e) = edit::set_ad_media(ws, &ad, rule, &media) {
                    self.status = e.to_string();
                }
            }
            Act::SplitAdMedia(ad) => {
                if let Err(e) = edit::split_ad_media(ws, &ad) {
                    self.status = e.to_string();
                }
            }
            Act::SetPage { ad, page, instagram } => {
                if let Err(e) = edit::set_ad_page(ws, &ad, &page, instagram.as_deref()) {
                    self.status = e.to_string();
                }
            }
            Act::SetInstagram { ad, instagram } => {
                if let Err(e) = edit::set_ad_instagram(ws, &ad, instagram.as_deref()) {
                    self.status = e.to_string();
                }
            }
            Act::RevertIdentity(ad) => {
                if let Err(e) = edit::revert_ad_identity(ws, &ad) {
                    self.status = e.to_string();
                }
            }
            Act::CopyContent { ad, from } => match edit::copy_content(ws, &ad, &from) {
                Ok(()) => self.status = format!("This ad now has the content of “{}”", ws.display_name(&from)),
                Err(e) => self.status = e.to_string(),
            },
            Act::Status(ids, s) => {
                let n = edit::set_status(ws, &ids, s);
                let done = match s {
                    "ACTIVE" => "activated",
                    "PAUSED" => "paused",
                    "ARCHIVED" => "archived",
                    _ => "changed",
                };
                self.status = format!("{n} {done} (on Meta when you push)");
            }
            Act::Delete(ids) => {
                let n = edit::delete(ws, &ids);
                self.status = format!("{n} marked for deletion (applied on push)");
            }
            Act::Revert(ids) => {
                for id in &ids {
                    edit::revert_entity(ws, id);
                }
            }
            Act::RevertAll => edit::revert_all(ws),
            Act::Discard { ids, all } => {
                if all {
                    edit::revert_all(ws);
                } else {
                    for id in &ids {
                        edit::revert_entity(ws, id);
                    }
                }
                let n = ids.len();
                let (s, them) = if n == 1 { ("", "it") } else { ("s", "them") };
                self.status = format!("Discarded {n} change{s}. {} brings {them} back.", keys::key_text(Cmd::Undo));
                self.show_discard = false;
                self.discard_pick.clear();
            }
            Act::Duplicate(ids, deep) => {
                let mut last = None;
                for id in &ids {
                    match edit::duplicate(ws, id, deep, None) {
                        Ok(n) => last = Some(n),
                        Err(e) => self.status = e.to_string(),
                    }
                }
                if let Some(n) = last {
                    // The copy becomes this level's selection; the levels above keep theirs.
                    clear_level(&mut self.selected, ws, self.level);
                    self.focus = Some(n.clone());
                    self.selected.insert(n);
                }
            }
            Act::NewCampaign => {
                let id = edit::new_campaign(ws);
                self.focus = Some(id);
            }
            Act::NewAdSet(c) => match edit::new_adset(ws, &c) {
                Ok(id) => self.focus = Some(id),
                Err(e) => self.status = e.to_string(),
            },
            Act::NewAd(s) => match edit::new_ad(ws, &s) {
                Ok(id) => self.focus = Some(id),
                Err(e) => self.status = e.to_string(),
            },
            Act::ScaleBudget(ids, f) => {
                let n = edit::scale_budgets(ws, &ids, f);
                self.status = format!("{n} budget(s) changed");
            }
            Act::SetBudget(ids, amount) => match edit::set_budgets(ws, &ids, &amount) {
                Ok(n) => self.status = format!("{n} budget(s) set"),
                Err(e) => self.status = e.to_string(),
            },
            Act::Rename(ids) => {
                let b = &self.bulk;
                let before: Vec<String> = ids.iter().filter_map(|id| ws.get(id)).map(|e| e.name().to_string()).collect();
                edit::rename(ws, &ids, &b.find, &b.replace, &b.prefix, &b.suffix);
                edit::recase(ws, &ids, b.case);
                let n = ids.iter().filter_map(|id| ws.get(id)).zip(&before).filter(|(e, old)| e.name() != old.as_str()).count();
                self.status = format!("{n} renamed");
                self.bulk.case = Case::Keep;
            }
            Act::ExportCsv { kind, only } => {
                let name = format!("{}-{}.csv", ws.account.id, kind.plural().to_lowercase().replace(' ', ""));
                if let Some(p) = rfd::FileDialog::new()
                    .set_file_name(&name)
                    .add_filter("CSV", &["csv"])
                    .add_filter("Tab-separated", &["tsv", "txt"])
                    .save_file()
                {
                    match csv_io::export(ws, kind, &p, None, only.as_deref()) {
                        Ok(n) => self.status = format!("{n} rows written to {}", p.display()),
                        Err(e) => self.status = format!("Export failed: {e:#}"),
                    }
                }
                let s = self.status.clone();
                self.push_log(s);
                return;
            }
            Act::ImportCsv(kind) => {
                if let Some(p) = rfd::FileDialog::new().add_filter("CSV / TSV", &["csv", "tsv", "txt"]).pick_file() {
                    let kind = csv_io::detect_kind(&p).unwrap_or(kind);
                    match csv_io::import(ws, kind, &p) {
                        Ok(rep) => {
                            // A creatives file edits creatives: show that as their ads' content.
                            let notes = edit::creatives_into_ads(ws);
                            self.after_import(kind, &rep, notes);
                        }
                        Err(e) => self.status = format!("Import failed: {e:#}"),
                    }
                    let s = self.status.clone();
                    self.push_log(s);
                } else {
                    dirty = false;
                }
            }
            Act::ImportText { kind, text } => {
                let kind = csv_io::detect_kind_text(&text).unwrap_or(kind);
                match csv_io::import_text(ws, kind, &text) {
                    Ok(rep) => {
                        let notes = edit::creatives_into_ads(ws);
                        self.after_import(kind, &rep, notes);
                        self.paste_import = PasteImport::default();
                    }
                    Err(e) => {
                        self.status = format!("Import failed: {e:#}");
                        self.paste_import.error = Some(self.status.clone());
                        dirty = false;
                    }
                }
                let s = self.status.clone();
                self.push_log(s);
            }
            Act::Paste(clip) => {
                // Ad sets go into the selected campaigns, ads into the selected ad sets;
                // with none selected, next to the ones copied.
                let parents = view::ParentFilter::of(ws, &self.selected);
                let targets: Vec<String> = match clip.kind {
                    Kind::AdSet => parents.campaigns.iter().cloned().collect(),
                    Kind::Ad => parents.adsets.iter().cloned().collect(),
                    _ => Vec::new(),
                };
                let (made, errors) = edit::paste(ws, &clip.ids, &targets, clip.cut);
                let place = match targets.as_slice() {
                    [] => String::new(),
                    [one] => format!(" in “{}”", ws.display_name(one)),
                    many => format!(" in {}", n_of(many.len(), if clip.kind == Kind::Ad { Kind::AdSet } else { Kind::Campaign })),
                };
                if made.is_empty() {
                    self.status = errors.first().cloned().unwrap_or_else(|| "Nothing to paste: they are already there".into());
                } else {
                    let what = n_of(made.len(), clip.kind);
                    self.status = if clip.cut {
                        format!("Moved {what}{place}: the originals are deleted on push ({} undoes)", keys::key_text(Cmd::Undo))
                    } else {
                        format!("Pasted {what}{place}: new, created on push")
                    };
                    // Show the copies, selected.
                    self.level = clip.kind;
                    clear_level(&mut self.selected, ws, clip.kind);
                    self.selected.extend(made.iter().cloned());
                    self.focus = made.last().cloned();
                    self.anchor = None;
                    if clip.cut {
                        self.clip = None;
                    }
                }
                for e in errors {
                    self.push_log(format!("paste: {e}"));
                }
            }
            Act::Pull => {
                if self.dirty {
                    self.save();
                }
                self.flush_saves();
                let ws = self.ws.clone().unwrap();
                self.start_pull(ctx, ws);
                return;
            }
            Act::Check { only } => {
                let ws = self.ws.clone().unwrap();
                let delay = self.settings.push_delay_ms;
                self.spawn(ctx, "Checking changes with Meta (validate only)", move |g, log| {
                    JobMsg::Checked(Ok(sync::check(g, &ws, delay, only.as_ref(), log)))
                });
                return;
            }
            Act::OpenPush => {
                let preview = PushPreview::new(ws, self.rev);
                push::prune(&preview.tree, &mut self.push_skip);
                self.push_preview = Some(preview);
                self.show_push = true;
                self.show_discard = false;
                return;
            }
            Act::OpenDiscard(kinds) => {
                let preview = PushPreview::plain(ws, self.rev);
                let ids = push::of_kinds(&preview.tree, &preview.ops, kinds);
                self.discard_pick.clear();
                push::Tick::Discard.set(&preview.ops, &mut self.discard_pick, &ids, true);
                self.discard_preview = Some(preview);
                self.show_discard = true;
                self.show_push = false;
                return;
            }
            Act::Push => {
                self.show_push = false;
                // Only what is ticked; nothing unticked: everything, as before.
                let only = self.push_chosen();
                if only.as_ref().is_some_and(HashSet::is_empty) {
                    return;
                }
                if self.dirty {
                    self.save();
                }
                self.flush_saves();
                let mut ws = self.ws.clone().unwrap();
                let path = self.path.clone();
                let mut disk = self.on_disk.get(&ws.account.id).cloned().unwrap_or_else(|| OnDisk::new_file(ws.clone()));
                let opts = sync::PushOptions { force: self.push_force, delay_ms: self.settings.push_delay_ms, only };
                self.spawn(ctx, "Pushing changes to Meta", move |g, log| {
                    // Saved after every write, bringing in what another program saves meanwhile.
                    let mut save = |w: &mut Workspace| {
                        if let Some(p) = &path {
                            let _ = model::save_merging(p, w, &mut disk);
                        }
                    };
                    let r = sync::push(g, &mut ws, &opts, &mut save, log);
                    JobMsg::Pushed(r.map(|rep| Box::new((ws, rep, disk))).map_err(|e| format!("{e:#}")))
                });
                // Every write is saved to disk as it happens; memory would be behind.
                if let Some(j) = self.job.as_mut() {
                    j.reload_on_crash = true;
                }
                return;
            }
            Act::Save => {
                self.save();
                return;
            }
            Act::Reveal(id) => {
                self.focus_entity(&id);
                // Clicked in a tool window: the ad set shows in the main one.
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
                return;
            }
            Act::AudienceUse { id, name, mode } => {
                // The ad sets selected (inside the selected campaigns, if any).
                let adsets: Vec<String> = view::ParentFilter::of(ws, &self.selected).adsets.into_iter().collect();
                match library::set_audience_use(ws, &id, &name, &adsets, mode) {
                    Ok(n) => {
                        self.status = format!("{n} ad set(s) changed: check and push to apply");
                    }
                    Err(e) => self.status = e.to_string(),
                }
            }
            Act::LibRefresh => {
                if self.lib_busy.is_some() {
                    return;
                }
                let act = ws.account.id.clone();
                self.lib_busy = Some("Downloading pixels, conversions and audiences…".into());
                self.spawn_aux(ctx, move |g, tx| {
                    let r = g.map(|g| {
                        let tx = tx.clone();
                        library::fetch_library(&g, &act, &mut |m| {
                            let _ = tx.send(AuxMsg::Status(m.trim().to_string()));
                        })
                    });
                    AuxMsg::Library(act, r)
                });
                return;
            }
            Act::LibRefreshPart(part) => {
                if self.lib_busy.is_some() {
                    return;
                }
                let act = ws.account.id.clone();
                let mut lib = ws.library.clone();
                lib.errors.clear();
                self.lib_busy = Some("Updating from Meta…".into());
                self.spawn_aux(ctx, move |g, tx| {
                    let r = g.map(|g| {
                        let tx = tx.clone();
                        library::fetch_parts(&g, &act, &[part], &mut lib, &mut |m| {
                            let _ = tx.send(AuxMsg::Status(m.trim().to_string()));
                        });
                        lib
                    });
                    AuxMsg::Library(act, r)
                });
                return;
            }
            Act::PixelStats(id) => {
                if !self.events_ui.loading.insert(id.clone()) {
                    return;
                }
                self.spawn_aux(ctx, move |g, _| {
                    let r = g.and_then(|g| library::fetch_pixel_stats(&g, &id, 7).map_err(|e| e.to_string()));
                    AuxMsg::PixelStats(id, r)
                });
                return;
            }
            Act::LoadMediaLibrary => {
                let account = ws.account.id.clone();
                if matches!(self.media_lib.get(&account), Some(MediaLib::Loading | MediaLib::Ready(_))) {
                    return;
                }
                self.media_lib.insert(account.clone(), MediaLib::Loading);
                self.spawn_aux(ctx, move |g, _| {
                    let r = g.and_then(|g| sync::media_library(&g, &account).map_err(|e| e.to_string()));
                    AuxMsg::MediaLibrary(account, r)
                });
                return;
            }
            Act::LoadIdentities => {
                let account = ws.account.id.clone();
                if matches!(self.identities.get(&account), Some(Identities::Loading | Identities::Ready(_))) {
                    return;
                }
                self.identities.insert(account.clone(), Identities::Loading);
                self.spawn_aux(ctx, move |g, _| {
                    let r = g.and_then(|g| sync::promote_pages(&g, &account).map_err(|e| e.to_string()));
                    AuxMsg::Identities(account, r)
                });
                return;
            }
            Act::InstagramName(id) => {
                if self.ig_lookup.contains_key(&id) {
                    return;
                }
                self.ig_lookup.insert(id.clone(), None);
                self.spawn_aux(ctx, move |g, _| {
                    let r = g.and_then(|g| sync::instagram_username(&g, &id).map_err(|e| e.to_string()));
                    AuxMsg::InstagramName(id, r)
                });
                return;
            }
            Act::TargetingSearch { adset, what, query } => {
                self.tsearch.issued += 1;
                let req = self.tsearch.issued;
                self.tsearch.request = req;
                // Results of another box or ad set are not shown while this one searches.
                if self.tsearch.adset != adset || self.tsearch.what != Some(what) {
                    self.tsearch.results.clear();
                }
                self.tsearch.adset = adset;
                self.tsearch.what = Some(what);
                self.tsearch.query = query.clone();
                self.tsearch.account = ws.account.id.clone();
                self.tsearch.error = None;
                // Searched before this session: shown at once, without asking Meta again.
                let key = crate::targeting::search_key(what, &ws.account.id, &query);
                if let Some(found) = self.tsearch.cache.get(&key) {
                    self.tsearch.results = found.clone();
                    self.tsearch.busy = false;
                    return;
                }
                self.tsearch.busy = true;
                // The same search already on its way (Enter while it runs): its answer will do.
                if let Some(&pending) = self.tsearch.in_flight.get(&key) {
                    self.tsearch.request = pending;
                    return;
                }
                self.tsearch.in_flight.insert(key.clone(), req);
                let act = ws.account.id.clone();
                self.spawn_aux(ctx, move |g, _| {
                    let result = g.and_then(|g| crate::targeting::search(&g, &act, what, &query).map_err(|e| e.to_string()));
                    AuxMsg::TargetingFound { req, key, result }
                });
                return;
            }
            Act::AudienceDetails(id) => {
                if !self.audiences_ui.loading.insert(id.clone()) {
                    return;
                }
                self.spawn_aux(ctx, move |g, _| {
                    let r = g.and_then(|g| library::fetch_audience_details(&g, &id).map_err(|e| e.to_string()));
                    AuxMsg::AudienceDetails(id, r)
                });
                return;
            }
            Act::LibOp(op) => {
                if self.lib_busy.is_some() {
                    return;
                }
                let act = ws.account.id.clone();
                let part = op.part(&ws.library);
                self.lib_busy = Some("Sending to Meta…".into());
                self.spawn_aux(ctx, move |g, tx| {
                    let r = g.and_then(|g| {
                        let tx = tx.clone();
                        library::apply(&g, &act, &op, &mut |m| {
                            let _ = tx.send(AuxMsg::Status(m.trim().to_string()));
                        })
                        .map_err(|e| e.to_string())
                    });
                    AuxMsg::LibDone(r.map(|msg| (msg, part)))
                });
                return;
            }
            Act::MetaPreview(id, format) => {
                let req = sync::preview_request(ws, &id, format);
                let version = ws.api_version.clone();
                match req {
                    Ok((path, params)) => {
                        let tx = self.aux_tx.clone();
                        let graph = self.graph.as_ref().map(Graph::detached);
                        let ctx2 = ctx.clone();
                        self.status = "Asking Meta for the preview…".into();
                        std::thread::spawn(move || {
                            let g = match graph {
                                Some(g) => g,
                                None => match token::resolve_token().and_then(|t| Graph::new(t, &version)) {
                                    Ok(g) => {
                                        let _ = tx.send(AuxMsg::Graph(g.clone()));
                                        g
                                    }
                                    Err(e) => {
                                        let _ = tx.send(AuxMsg::Status(format!("Preview: {e:#}")));
                                        ctx2.request_repaint();
                                        return;
                                    }
                                },
                            };
                            let msg = match g.get(&path, &params) {
                                Ok(v) => match sync::preview_iframe_url(&v) {
                                    Some(u) => AuxMsg::OpenUrl(u),
                                    None => AuxMsg::Status("Meta returned no preview for this format".into()),
                                },
                                Err(e) => AuxMsg::Status(format!("Preview failed: {e}")),
                            };
                            let _ = tx.send(msg);
                            ctx2.request_repaint();
                        });
                    }
                    Err(e) => self.status = e.to_string(),
                }
                return;
            }
            Act::LoadAccounts
            | Act::OpenAccount(..)
            | Act::Download(..)
            | Act::SwitchTab(_)
            | Act::NewTab(_)
            | Act::CloseTab(_)
            | Act::CloseOtherTabs(_)
            | Act::MoveTab(..)
            | Act::RenameTab(..)
            | Act::OpenFavorite(..)
            | Act::AddFavorite(_)
            | Act::UpdateFavorite(_)
            | Act::RenameFavorite(..)
            | Act::MoveFavorite(..)
            | Act::DeleteFavorite(_)
            | Act::ClearOnly
            | Act::SetAnalytics(_)
            | Act::SetPeriod(_)
            | Act::RefreshNumbers => unreachable!(),
        }
        if dirty && let Some((label, key, before)) = undo_step {
            let ws = self.ws.as_ref().expect("the workspace was there for this edit");
            let h = self.history.entry(ws.account.id.clone()).or_default();
            match before {
                Some(before) => h.record(label, key, before, &ws.entities, now),
                None => h.extend(now),
            }
        }
        if dirty {
            self.mark_dirty();
        }
        if external {
            self.changed_external();
        }
    }

    // -----------------------------------------------------------------------
    // Drawing
    // -----------------------------------------------------------------------

    fn draw_menu(&mut self, ui: &mut Ui) {
        let has_ws = self.ws.is_some();
        let busy = self.busy();
        let ctx = ui.ctx().clone();
        // An entry runs what its shortcut (shown at its right) runs.
        let mut run: Option<Cmd> = None;
        let item = |ui: &mut Ui, enabled: bool, label: &str, cmd: Cmd, run: &mut Option<Cmd>| {
            let keys = keys::shortcut(cmd).map(|s| ui.ctx().format_shortcut(&s)).unwrap_or_default();
            if ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(keys)).clicked() {
                *run = Some(cmd);
                ui.close();
            }
        };
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                item(ui, !busy, "Open account…", Cmd::OpenAccount, &mut run);
                item(ui, !busy, "Add an account in a new tab…", Cmd::AddAccount, &mut run);
                if ui.add_enabled(!busy && has_ws, egui::Button::new("New tab")).clicked() {
                    self.acts.push(Act::NewTab(NewTab::SameAccount));
                    ui.close();
                }
                item(ui, !busy && !self.tabs.is_empty(), "Close tab", Cmd::CloseTab, &mut run);
                item(ui, has_ws && !busy, "Save", Cmd::Save, &mut run);
                ui.separator();
                ui.add_enabled_ui(has_ws && !busy, |ui| {
                    ui.menu_button("Export to CSV", |ui| {
                        for k in LEVELS {
                            if ui.button(k.plural()).clicked() {
                                self.acts.push(Act::ExportCsv { kind: k, only: None });
                                ui.close();
                            }
                        }
                    });
                    item(ui, true, "Import CSV…", Cmd::Import, &mut run);
                    item(ui, true, "Import from text…", Cmd::ImportText, &mut run);
                });
                ui.separator();
                if ui.button("Connect account…").on_hover_text("Connect a Meta access token (first run, or to switch)").clicked() {
                    self.show_welcome = true;
                    self.welcome_switch = false;
                    ui.close();
                }
                item(ui, true, "Settings…", Cmd::Settings, &mut run);
                if ui.button("Open data folder").clicked() {
                    let dir = model::workspace_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = crate::desktop::open_folder(&dir);
                    ui.close();
                }
            });
            ui.add_enabled_ui(has_ws && !busy, |ui| {
                ui.menu_button("Account", |ui| {
                    let pending = self.ws.as_ref().is_some_and(|w| w.change_count() > 0);
                    item(ui, true, "Get recent changes (download)", Cmd::Download, &mut run);
                    item(ui, pending, "Check changes (validate only)", Cmd::Check, &mut run);
                    item(ui, pending, "Post changes (push)…", Cmd::Post, &mut run);
                    ui.separator();
                    ui.checkbox(&mut self.pull_archived, "Include archived on next download");
                    ui.label(RichText::new("More data: also pixels, conversions and audiences").color(gray()).small());
                });
                ui.menu_button("Edit", |ui| {
                    let h = self.ws.as_ref().and_then(|w| self.history.get(&w.account.id));
                    let undo = h.and_then(History::undo_label).map(|l| format!("Undo {}", l.to_lowercase()));
                    let redo = h.and_then(History::redo_label).map(|l| format!("Redo {}", l.to_lowercase()));
                    item(ui, undo.is_some(), undo.as_deref().unwrap_or("Undo"), Cmd::Undo, &mut run);
                    item(ui, redo.is_some(), redo.as_deref().unwrap_or("Redo"), Cmd::Redo, &mut run);
                    ui.separator();
                    let some = self.rows.iter().any(|id| self.selected.contains(id));
                    let budgets = some && matches!(self.level, Kind::Campaign | Kind::AdSet);
                    item(ui, some, "Cut", Cmd::Cut, &mut run);
                    item(ui, some, "Copy", Cmd::Copy, &mut run);
                    item(ui, some, "Copy just the names", Cmd::CopyNames, &mut run);
                    item(ui, true, "Paste", Cmd::Paste, &mut run);
                    item(ui, !self.rows.is_empty(), "Select all rows", Cmd::SelectAll, &mut run);
                    ui.separator();
                    item(ui, some, "Activate", Cmd::Activate, &mut run);
                    item(ui, some, "Pause", Cmd::Pause, &mut run);
                    item(ui, some, "Replace text…", Cmd::ReplaceText, &mut run);
                    item(ui, some, "Append text…", Cmd::AppendText, &mut run);
                    item(ui, some, "Change capitalization…", Cmd::Capitalization, &mut run);
                    item(ui, budgets, "Change budgets…", Cmd::Budgets, &mut run);
                    item(ui, true, "Make multiple changes…", Cmd::MultipleChanges, &mut run);
                    item(ui, some, "Revert selected changes", Cmd::RevertSelected, &mut run);
                    item(ui, some, "Delete", Cmd::Delete, &mut run);
                    ui.separator();
                    if ui.button("New campaign").clicked() {
                        self.acts.push(Act::NewCampaign);
                        ui.close();
                    }
                    if ui.button("Revert ALL local changes").clicked() {
                        self.acts.push(Act::RevertAll);
                        ui.close();
                    }
                });
            });
            ui.add_enabled_ui(has_ws, |ui| {
                ui.menu_button("View", |ui| {
                    let analytics = self.view.analytics;
                    let mode = if analytics { "Edit mode (the settings)" } else { "Analytics mode (the numbers)" };
                    item(ui, true, mode, Cmd::Analytics, &mut run);
                    item(ui, analytics, "Refresh numbers", Cmd::RefreshNumbers, &mut run);
                    ui.separator();
                    item(ui, true, "Search", Cmd::Find, &mut run);
                    item(ui, true, "Clear the search and filters", Cmd::ClearFilters, &mut run);
                    ui.separator();
                    item(ui, true, "Campaigns", Cmd::Level(0), &mut run);
                    item(ui, true, "Ad sets", Cmd::Level(1), &mut run);
                    item(ui, true, "Ads", Cmd::Level(2), &mut run);
                    // Room for the table on a small screen.
                    ui.separator();
                    let mut changed = ui.checkbox(&mut self.view.show_tree, "Campaign and ad set tree").changed();
                    changed |= ui.checkbox(&mut self.view.show_properties, "Properties").changed();
                    let mut log = self.bottom_open;
                    if ui.checkbox(&mut log, "Log and results (else only their line)").changed() {
                        self.bottom_open = log;
                        self.view.log_open = Some(log);
                        changed = true;
                    }
                    if changed {
                        self.view.save();
                    }
                });
                ui.menu_button("Tools", |ui| {
                    if ui.button("Events Manager…").clicked() {
                        self.open_tool(ui.ctx(), Tool::Events);
                        ui.close();
                    }
                    if ui.button("Audiences…").clicked() {
                        self.open_tool(ui.ctx(), Tool::Audiences);
                        ui.close();
                    }
                    ui.separator();
                    if ui.checkbox(&mut self.settings.favorites_bar, "Favorites bar").changed() {
                        let _ = self.settings.save();
                    }
                });
            });
            ui.menu_button("Help", |ui| {
                item(ui, true, "Keyboard shortcuts", Cmd::Help, &mut run);
            });
        });
        match run {
            // The clipboard is read on the next frame and comes as a paste.
            Some(Cmd::Paste) => ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste),
            Some(cmd) => self.run_cmd(&ctx, cmd, &mut None),
            None => {}
        }
    }

    // -----------------------------------------------------------------------
    // Keyboard (the shortcuts are in keys.rs)
    // -----------------------------------------------------------------------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let typing = ctx.text_edit_focused();
        // Text selected in a label (an id in Properties): Ctrl+C copies that text.
        let label_selected = ctx.with_plugin::<egui::text_selection::LabelSelectionState, _>(|s| s.has_selection()).unwrap_or(false);
        let pressed = ctx.input_mut(|i| keys::read(i, typing, label_selected));
        let mut paste = pressed.paste;
        for cmd in pressed.cmds {
            self.run_cmd(ctx, cmd, &mut paste);
        }
    }

    /// A dialog over the editor: the editing keys wait until it closes.
    fn dialog_open(&self) -> bool {
        self.show_open
            || self.show_push
            || self.show_discard
            || self.show_settings
            || self.tab_rename.is_some()
            || self.fav_rename.is_some()
            || self.paste_import.open
    }

    /// Run a shortcut (or the menu entry that shows it). `paste`: the text of Ctrl+V.
    fn run_cmd(&mut self, ctx: &egui::Context, cmd: Cmd, paste: &mut Option<String>) {
        // Rows pasted while Import from text is open go into it.
        if cmd == Cmd::Paste && self.paste_import.open {
            if let Some(t) = paste.take() {
                self.paste_import.set_text(t);
            }
            return;
        }
        if self.dialog_open() && !matches!(cmd, Cmd::Help | Cmd::Save) {
            return;
        }
        let busy = self.busy();
        // A download or upload replaces the account when it ends: only looking around
        // and copying while it runs.
        let looks = matches!(
            cmd,
            Cmd::Help
                | Cmd::Settings
                | Cmd::Find
                | Cmd::Copy
                | Cmd::CopyNames
                | Cmd::SelectAll
                | Cmd::Row(..)
                | Cmd::Level(_)
                | Cmd::LevelUp
                | Cmd::LevelDown
                | Cmd::Analytics
                | Cmd::RefreshNumbers
        );
        if busy && !looks {
            self.status = "Wait for the current download or upload to finish".into();
            return;
        }
        let has_ws = self.ws.is_some();
        let sel = self.visible_selection();
        let level = self.level;
        match cmd {
            Cmd::OpenAccount => self.open_accounts(false),
            Cmd::AddAccount => self.open_accounts(true),
            // A download always brings pixels, conversions and audiences too: the older key
            // for "more data" downloads once, like the plain one.
            Cmd::Download | Cmd::DownloadMore if has_ws => self.acts.push(Act::Pull),
            Cmd::Check | Cmd::Post if has_ws => {
                if self.ws.as_ref().is_some_and(|w| w.change_count() > 0) {
                    self.acts.push(if cmd == Cmd::Check { Act::Check { only: None } } else { Act::OpenPush });
                } else {
                    self.status = "No changes to check or post".into();
                }
            }
            Cmd::Import if has_ws => self.acts.push(Act::ImportCsv(level)),
            Cmd::ImportText | Cmd::MultipleChanges if has_ws => self.open_paste_import(cmd == Cmd::MultipleChanges, None),
            Cmd::Save => self.acts.push(Act::Save),
            Cmd::Find if has_ws => focus_text(ctx, egui::Id::unique(SEARCH_ID), &self.search),
            Cmd::ClearFilters => self.clear_filters(),
            Cmd::SelectAll if has_ws => self.select_all(),
            Cmd::Undo => self.undo(false),
            Cmd::Redo => self.undo(true),
            Cmd::RevertSelected if has_ws => {
                let ws = self.ws.as_ref().unwrap();
                let changed: Vec<String> = sel.iter().filter(|id| ws.get(id).is_some_and(|e| e.is_modified())).cloned().collect();
                if changed.is_empty() {
                    self.status = if sel.is_empty() { "Select the rows to revert first" } else { "The selected rows have no changes" }.into();
                } else {
                    self.acts.push(Act::Revert(changed));
                }
            }
            Cmd::Delete if has_ws => {
                if sel.is_empty() {
                    self.status = "Select the rows to delete first".into();
                } else {
                    self.acts.push(Act::Delete(sel));
                }
            }
            Cmd::Pause | Cmd::Activate if has_ws => {
                let (to, word) = if cmd == Cmd::Pause { ("PAUSED", "pause") } else { ("ACTIVE", "activate") };
                let ws = self.ws.as_ref().unwrap();
                let ids: Vec<String> = sel.iter().filter(|id| ws.get(id).is_some_and(|e| !e.is_deleted() && e.status() != to)).cloned().collect();
                if ids.is_empty() {
                    self.status = if sel.is_empty() { format!("Select the rows to {word} first") } else { format!("Nothing to {word} in the selection") };
                } else {
                    self.acts.push(Act::Status(ids, to));
                }
            }
            Cmd::Copy | Cmd::Cut if has_ws => self.copy_rows(ctx, &sel, cmd == Cmd::Cut),
            Cmd::CopyNames if has_ws => {
                let ws = self.ws.as_ref().unwrap();
                if sel.is_empty() {
                    self.status = "Select the rows to copy first".into();
                } else {
                    let names: Vec<&str> = sel.iter().filter_map(|id| ws.get(id)).map(Entity::name).collect();
                    ctx.copy_text(names.join("\n"));
                    self.status = format!("Copied the names of {}", n_of(names.len(), level));
                }
            }
            Cmd::Paste if has_ws => {
                if let Some(t) = paste.take() {
                    self.paste(t);
                }
            }
            Cmd::ReplaceText | Cmd::AppendText | Cmd::Capitalization if has_ws => {
                if sel.is_empty() {
                    self.status = "Select the rows to rename first".into();
                } else {
                    let field = match cmd {
                        Cmd::ReplaceText => RenameBox::Find,
                        Cmd::AppendText => RenameBox::Suffix,
                        _ => RenameBox::Case,
                    };
                    self.open_menu = Some(OpenMenu::Rename(field));
                }
            }
            Cmd::Budgets if has_ws => {
                if !matches!(level, Kind::Campaign | Kind::AdSet) {
                    self.status = format!("Budgets are on campaigns and ad sets ({}, {})", keys::key_text(Cmd::Level(0)), keys::key_text(Cmd::Level(1)));
                } else if sel.is_empty() {
                    self.status = format!("Select the {} first", level.plural().to_lowercase());
                } else {
                    self.open_menu = Some(OpenMenu::Budget);
                }
            }
            Cmd::Level(i) => {
                if let Some(k) = LEVELS.get(i) {
                    self.set_level(*k);
                }
            }
            Cmd::LevelUp | Cmd::LevelDown => {
                let i = LEVELS.iter().position(|k| *k == level).unwrap_or(0);
                let j = if cmd == Cmd::LevelUp { i.saturating_sub(1) } else { (i + 1).min(LEVELS.len() - 1) };
                self.set_level(LEVELS[j]);
            }
            Cmd::Row(mv, extend) => self.move_row(mv, extend),
            Cmd::Analytics => {
                let on = !self.view.analytics;
                self.set_analytics(on);
            }
            Cmd::RefreshNumbers => self.acts.push(Act::RefreshNumbers),
            Cmd::EditName if has_ws => {
                // The name is edited in Edit mode's Properties, this very frame.
                self.set_analytics(false);
                if self.focus.is_none()
                    && let [one] = sel.as_slice()
                {
                    self.focus = Some(one.clone());
                }
                match &self.focus {
                    Some(f) => {
                        ctx.data_mut(|d| {
                            d.insert_temp(egui::Id::unique(EDIT_NAME), f.clone());
                        });
                    }
                    None => self.status = "Select a row first".into(),
                }
            }
            Cmd::CloseTab => {
                if !self.tabs.is_empty() {
                    self.acts.push(Act::CloseTab(self.active_tab));
                }
            }
            Cmd::NextTab | Cmd::PrevTab => {
                let n = self.tabs.len();
                if n > 1 {
                    let i = if cmd == Cmd::NextTab { (self.active_tab + 1) % n } else { (self.active_tab + n - 1) % n };
                    self.acts.push(Act::SwitchTab(i));
                }
            }
            Cmd::Tab(k) => {
                // Alt+9 is the last tab, as Ctrl+9 in browsers.
                let n = self.tabs.len();
                let i = if k == 8 { n.saturating_sub(1) } else { k };
                if i < n {
                    self.acts.push(Act::SwitchTab(i));
                }
            }
            Cmd::Favorite if has_ws => {
                let kind = if self.selection_in_level().is_empty() { FavKind::Filters } else { FavKind::Items };
                self.acts.push(Act::AddFavorite(kind));
            }
            Cmd::Settings => {
                self.show_settings = true;
                self.cache_size = None;
                self.workspace_count = None;
            }
            Cmd::Help => self.show_keys = !self.show_keys,
            _ => {}
        }
    }

    /// The Accounts window. `add` (Ctrl+N, add an account): in a new tab, with the
    /// accounts on Meta listed.
    fn open_accounts(&mut self, add: bool) {
        self.local_list = model::list_workspaces();
        self.show_open = true;
        if add {
            self.open_in_new_tab = true;
            if !matches!(self.remote_accounts, Some(Ok(_))) && !self.settings.logged_out {
                self.acts.push(Act::LoadAccounts);
            }
        }
    }

    fn set_level(&mut self, k: Kind) {
        if self.level != k {
            self.level = k;
            self.anchor = None;
        }
    }

    /// Show every row of the level: no search, column filters, Show or hiding of
    /// archived rows, nor (Analytics mode) of rows without delivery (Ctrl+L, and the red
    /// "Showing X of Y rows ✖").
    fn clear_filters(&mut self) {
        let level = self.level;
        self.search.clear();
        self.col_filters.retain(|(k, _), _| *k != level);
        self.view.show = RowShow::All;
        self.view.hide_deleted = false;
        if self.view.analytics {
            self.view.only_delivered = false;
        }
        self.view.save();
    }

    fn select_all(&mut self) {
        let Some(ws) = &self.ws else { return };
        clear_level(&mut self.selected, ws, self.level);
        self.selected.extend(self.rows.iter().cloned());
        if self.focus.as_ref().is_none_or(|f| !self.rows.contains(f)) {
            self.focus = self.rows.first().cloned();
            self.buffers.clear();
            self.buffer_errors.clear();
        }
        self.anchor = (!self.rows.is_empty()).then_some(0);
        self.status = format!("{} selected", n_of(self.rows.len(), self.level));
    }

    /// The arrows, Home/End and Page Up/Down in the table; with Shift they select the
    /// rows on the way, as Shift+click does.
    fn move_row(&mut self, mv: Move, extend: bool) {
        let n = self.rows.len();
        let Some(ws) = &self.ws else { return };
        if n == 0 {
            return;
        }
        // From the row in Properties; when that one is of another level, from this
        // level's selection (its first row going up, its last going down).
        let up = matches!(mv, Move::Up | Move::PageUp);
        let picked = |r: &String| self.selected.contains(r);
        let cur = self
            .focus
            .as_ref()
            .and_then(|f| self.rows.iter().position(|r| r == f))
            .or_else(|| if up { self.rows.iter().position(picked) } else { self.rows.iter().rposition(picked) });
        let page = self.page_rows.max(1);
        let to = match (mv, cur) {
            (Move::First, _) => 0,
            (Move::Last, _) => n - 1,
            (Move::Up, Some(i)) => i.saturating_sub(1),
            (Move::Down, Some(i)) => (i + 1).min(n - 1),
            (Move::PageUp, Some(i)) => i.saturating_sub(page),
            (Move::PageDown, Some(i)) => (i + page).min(n - 1),
            // No row of this level yet: from the bottom going up, else from the top.
            (Move::Up | Move::PageUp, None) => n - 1,
            (Move::Down | Move::PageDown, None) => 0,
        };
        let id = self.rows[to].clone();
        clear_level(&mut self.selected, ws, self.level);
        if extend {
            let anchor = self.anchor.or(cur).unwrap_or(to).min(n - 1);
            self.selected.extend(self.rows[anchor.min(to)..=anchor.max(to)].iter().cloned());
            self.anchor = Some(anchor);
        } else {
            self.selected.insert(id.clone());
            self.anchor = Some(to);
        }
        if self.focus.as_deref() != Some(id.as_str()) {
            self.buffers.clear();
            self.buffer_errors.clear();
        }
        self.focus = Some(id);
        self.scroll_to_row = Some(to);
    }

    /// Ctrl+C / Ctrl+X: the rows go to the clipboard as a table (tab-separated, as
    /// Export to CSV writes them: a spreadsheet pastes them as cells, Import from text
    /// takes them back), and Ctrl+V in the editor pastes copies of them.
    fn copy_rows(&mut self, ctx: &egui::Context, sel: &[String], cut: bool) {
        let Some(ws) = &self.ws else { return };
        if sel.is_empty() {
            self.status = format!("Select the rows to {} first", if cut { "cut" } else { "copy" });
            return;
        }
        let kind = self.level;
        match csv_io::export_text(ws, kind, b'\t', Some(sel)) {
            Ok((text, n)) => {
                ctx.copy_text(text.clone());
                let what = n_of(n, kind);
                let into = match kind {
                    Kind::AdSet => " in the campaigns you select",
                    Kind::Ad => " in the ad sets you select",
                    _ => "",
                };
                self.status = if cut {
                    format!("Cut {what}: {}{into} moves them there (copies made there, these deleted on push)", keys::key_text(Cmd::Paste))
                } else {
                    format!("Copied {what}: {} pastes copies{into}; a spreadsheet takes them as a table", keys::key_text(Cmd::Paste))
                };
                self.clip = Some(Clip { account: ws.account.id.clone(), kind, ids: sel.to_vec(), cut, text });
            }
            Err(e) => self.status = format!("Copy failed: {e:#}"),
        }
    }

    /// Ctrl+V outside a text box: what Ctrl+C took pastes as copies; other rows (from a
    /// spreadsheet) open in Import from text, to look at before they come in.
    fn paste(&mut self, text: String) {
        let Some(ws) = &self.ws else { return };
        let ours = self.clip.as_ref().filter(|c| same_text(&c.text, &text)).cloned();
        match ours {
            Some(c) if c.account != ws.account.id => {
                self.status = format!("The copied rows are from another account: {} pastes copies within the same account", keys::key_text(Cmd::Paste));
            }
            Some(c) => self.acts.push(Act::Paste(c)),
            None => self.open_paste_import(false, Some(text)),
        }
    }

    fn open_paste_import(&mut self, multiple: bool, text: Option<String>) {
        let p = &mut self.paste_import;
        p.open = true;
        p.title = if multiple { "Make multiple changes" } else { "Import from text" };
        p.error = None;
        if let Some(t) = text {
            p.set_text(t);
        }
    }

    /// Ctrl+Z (`redo` false) and Ctrl+Shift+Z / Ctrl+Y (`redo` true).
    fn undo(&mut self, redo: bool) {
        let Some(ws) = self.ws.as_mut() else { return };
        let h = self.history.entry(ws.account.id.clone()).or_default();
        let done = if redo { h.redo(&mut ws.entities) } else { h.undo(&mut ws.entities) };
        let Some(label) = done else {
            self.status = if redo { "Nothing to redo" } else { "Nothing to undo" }.into();
            return;
        };
        // What was selected or shown may be gone (an undone copy).
        self.selected.retain(|id| ws.get(id).is_some());
        if self.focus.as_ref().is_some_and(|f| ws.get(f).is_none()) {
            self.focus = None;
        }
        self.status = if redo { format!("Redone: {label}") } else { format!("Undone: {label} ({} redoes it)", keys::key_text_nth(Cmd::Redo, if cfg!(target_os = "macos") { 0 } else { 1 })) };
        self.mark_dirty();
        self.changed_external();
    }

    fn draw_tabs(&mut self, ui: &mut Ui) {
        let busy = self.busy();
        let infos = self.tab_infos();
        let accounts: Vec<(String, String)> = self.local_list.iter().map(|(_, a, _, _)| (a.id.clone(), a.name.clone())).collect();
        let current = self.ws.as_ref().map(|w| w.account.name.clone());
        let mut acts = Vec::new();
        let mut rename = None;
        let mut other_account = false;
        // No favorites yet: their "Add" sits at the end of this line, not on a line of
        // its own (the favorites bar shows once there is one).
        let favorite_add = (self.settings.favorites_bar && self.favorites.is_empty() && self.ws.is_some()).then(|| self.selection_in_level());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            ui.add_enabled_ui(!busy, |ui| {
                let n = infos.len();
                for (i, t) in infos.iter().enumerate() {
                    let label = if t.pending > 0 { format!("{} •", t.title) } else { t.title.clone() };
                    let (r, x) = theme::doc_tab(ui, &label, t.active);
                    if x.on_hover_text(format!("Close tab ({}, middle-click)", keys::key_text(Cmd::CloseTab))).clicked() {
                        acts.push(Act::CloseTab(i));
                    }
                    let r = r.on_hover_text(&t.tip);
                    if r.clicked() {
                        acts.push(Act::SwitchTab(i));
                    }
                    if r.middle_clicked() {
                        acts.push(Act::CloseTab(i));
                    }
                    r.context_menu(|ui| {
                        if ui.button("Rename tab…").clicked() {
                            rename = Some((i, t.title.clone()));
                            ui.close();
                        }
                        if ui.button("Duplicate tab").clicked() {
                            acts.push(Act::SwitchTab(i));
                            acts.push(Act::NewTab(NewTab::Duplicate));
                            ui.close();
                        }
                        if ui.add_enabled(i > 0, egui::Button::new("Move left")).clicked() {
                            acts.push(Act::MoveTab(i, -1));
                            ui.close();
                        }
                        if ui.add_enabled(i + 1 < n, egui::Button::new("Move right")).clicked() {
                            acts.push(Act::MoveTab(i, 1));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Close tab").clicked() {
                            acts.push(Act::CloseTab(i));
                            ui.close();
                        }
                        if ui.add_enabled(n > 1, egui::Button::new("Close other tabs")).clicked() {
                            acts.push(Act::CloseOtherTabs(i));
                            ui.close();
                        }
                    });
                }
                ui.menu_button("➕", |ui| {
                    if let Some(name) = &current {
                        if ui.button(format!("New tab: {name}")).clicked() {
                            acts.push(Act::NewTab(NewTab::SameAccount));
                            ui.close();
                        }
                        if ui.button("Duplicate this tab").clicked() {
                            acts.push(Act::NewTab(NewTab::Duplicate));
                            ui.close();
                        }
                        ui.separator();
                    }
                    ui.label(RichText::new("Open in a new tab").color(gray()).small());
                    for (id, name) in &accounts {
                        if ui.button(name).on_hover_text(id).clicked() {
                            acts.push(Act::OpenAccount(id.clone(), true));
                            ui.close();
                        }
                    }
                    if ui.add(egui::Button::new("Other account (download)…").shortcut_text(keys::shortcut(Cmd::AddAccount).map(|s| ui.ctx().format_shortcut(&s)).unwrap_or_default())).clicked() {
                        other_account = true;
                        ui.close();
                    }
                })
                .response
                .on_hover_text("New tab");
            });
            if let Some(selection) = &favorite_add {
                let label = "⭐ Add to favorites";
                push_right_by(ui, text_width(ui, label) + 2.0 * ui.spacing().button_padding.x + 4.0);
                ui.add_enabled_ui(!busy, |ui| {
                    self.add_favorite_menu(ui, selection).on_hover_text(format!(
                        "No favorites yet: select campaigns or ad sets, or set filters, then add them ({}). They show in a bar under the toolbar.",
                        keys::key_text(Cmd::Favorite)
                    ));
                });
            }
        });
        if other_account {
            // The Accounts window, opening in a new tab.
            self.local_list = model::list_workspaces();
            self.open_in_new_tab = true;
            self.show_open = true;
        }
        if rename.is_some() {
            self.tab_rename = rename;
        }
        self.acts.extend(acts);
    }

    fn draw_favorites(&mut self, ui: &mut Ui) {
        let busy = self.busy();
        let skin = self.skin.clone();
        let current = self.ws.as_ref().map(|w| w.account.id.clone()).unwrap_or_default();
        let has_ws = self.ws.is_some();
        let selection = self.selection_in_level();
        let new_tab_mod = ui.input(|i| i.modifiers.command);
        let mut acts = Vec::new();
        let mut rename = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.add_enabled_ui(!busy && has_ws, |ui| {
                self.add_favorite_menu(ui, &selection);
            });
            ui.separator();
            // Shown only with favorites: without any, "Add" is at the end of the tab strip.
            ui.add_enabled_ui(!busy, |ui| {
                let n = self.favorites.len();
                for (i, f) in self.favorites.iter().enumerate() {
                    let other = f.view.account != current;
                    let icon = match f.kind {
                        FavKind::Items => "⭐",
                        FavKind::Filters => "🔖",
                    };
                    let mut label = format!("{icon} {}", model::truncate(&f.name, 34));
                    if other {
                        label = format!("{icon} {} · {}", model::truncate(&f.account_name, 14), model::truncate(&f.name, 26));
                    }
                    let r = theme::button(ui, skin.as_ref(), &label, BtnKind::Quiet, true).on_hover_text(favorite_tip(f));
                    if r.clicked() {
                        acts.push(Act::OpenFavorite(i, new_tab_mod));
                    }
                    if r.middle_clicked() {
                        acts.push(Act::OpenFavorite(i, true));
                    }
                    r.context_menu(|ui| {
                        if ui.button("Open").clicked() {
                            acts.push(Act::OpenFavorite(i, false));
                            ui.close();
                        }
                        if ui.button("Open in a new tab").clicked() {
                            acts.push(Act::OpenFavorite(i, true));
                            ui.close();
                        }
                        ui.separator();
                        let (what, can) = match f.kind {
                            FavKind::Items => (format!("Replace with the {} selected rows", selection.len()), !selection.is_empty()),
                            FavKind::Filters => ("Replace with the current filters".to_string(), true),
                        };
                        if ui
                            .add_enabled(can && !other, egui::Button::new(what))
                            .on_disabled_hover_text("Open its account, then select rows or set filters")
                            .clicked()
                        {
                            acts.push(Act::UpdateFavorite(i));
                            ui.close();
                        }
                        if ui.button("Rename…").clicked() {
                            rename = Some((i, f.name.clone()));
                            ui.close();
                        }
                        if ui.add_enabled(i > 0, egui::Button::new("Move left")).clicked() {
                            acts.push(Act::MoveFavorite(i, -1));
                            ui.close();
                        }
                        if ui.add_enabled(i + 1 < n, egui::Button::new("Move right")).clicked() {
                            acts.push(Act::MoveFavorite(i, 1));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button(RichText::new("Delete").color(red())).clicked() {
                            acts.push(Act::DeleteFavorite(i));
                            ui.close();
                        }
                    });
                }
            });
        });
        if rename.is_some() {
            self.fav_rename = rename;
        }
        self.acts.extend(acts);
    }

    /// "⭐ Add to favorites ▾": the selection, or the view. Returns its button.
    fn add_favorite_menu(&mut self, ui: &mut Ui, selection: &[String]) -> egui::Response {
        let config = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        egui::containers::menu::MenuButton::new("⭐ Add to favorites").config(config).ui(ui, |ui| {
            ui.set_min_width(340.0);
            let Some(ws) = &self.ws else { return };
            let hint = if selection.is_empty() { session::filters_name(ws, &self.capture_view()) } else { session::items_name(ws, selection) };
            ui.label(RichText::new("Name (optional)").color(gray()).small());
            ui.add(TextEdit::singleline(&mut self.fav_name).hint_text(hint).desired_width(330.0));
            ui.add_space(4.0);
            let what = match selection.len() {
                0 => "⭐ The selected rows (select some first)".to_string(),
                1 => format!("⭐ The selected {}", self.level.label().to_lowercase()),
                n => format!("⭐ The {n} selected {}", self.level.plural().to_lowercase()),
            };
            if ui
                .add_enabled(!selection.is_empty(), egui::Button::new(what))
                .on_hover_text("The favorite shows only these, and what is inside them")
                .clicked()
            {
                self.acts.push(Act::AddFavorite(FavKind::Items));
                ui.close();
            }
            if ui
                .button("🔖 This view: level, campaign, Show, search, column filters and sort")
                .on_hover_text("The favorite brings these filters back")
                .clicked()
            {
                self.acts.push(Act::AddFavorite(FavKind::Filters));
                ui.close();
            }
            ui.label(RichText::new(format!("{} saves the selection, or the view when nothing is selected.", keys::key_text(Cmd::Favorite))).color(gray()).small());
        })
        .0
    }

    /// Rename a tab or a favorite.
    fn draw_rename_window(&mut self, ctx: &egui::Context) {
        let skin = self.skin.clone();
        let mut open = true;
        let mut cancel = false;
        let mut done: Option<Option<String>> = None;
        let is_tab = self.tab_rename.is_some();
        let title = if is_tab { "Rename tab" } else { "Rename favorite" };
        let Some((_, text)) = (if is_tab { self.tab_rename.as_mut() } else { self.fav_rename.as_mut() }) else { return };
        theme::window(ctx, skin.as_ref(), title, &mut open, 380.0, |ui| {
            let r = ui.add(TextEdit::singleline(text).desired_width(340.0));
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                if ui.button("Save").clicked() || enter {
                    done = Some(Some(text.clone()));
                }
                if is_tab && ui.button("Automatic title").clicked() {
                    done = Some(None);
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if let Some(name) = done {
            if let Some((i, _)) = self.tab_rename.take() {
                self.acts.push(Act::RenameTab(i, name));
            } else if let Some((i, _)) = self.fav_rename.take()
                && let Some(n) = name
            {
                self.acts.push(Act::RenameFavorite(i, n));
            }
        } else if !open || cancel {
            self.tab_rename = None;
            self.fav_rename = None;
        }
    }

    /// The account at the start of the toolbar: its name, then id, currency, time zone and
    /// when it was downloaded, cut short with … when the line is narrow (a laptop's).
    fn draw_account_line(&self, ui: &mut Ui, sub: Color32) {
        let Some(ws) = &self.ws else {
            ui.label(RichText::new("No account open").strong());
            return;
        };
        let mut details = format!("{} · {} · {}", ws.account.id, ws.account.currency, ws.account.timezone_name);
        if let Some(p) = &ws.pulled_at {
            details.push_str(&format!("  ·  downloaded {p}"));
        }
        let room = ui.available_width();
        ui.scope(|ui| {
            ui.set_max_width((room * 0.6).max(80.0));
            ui.add(egui::Label::new(RichText::new(&ws.account.name).strong().size(16.0)).truncate());
        });
        ui.add(egui::Label::new(RichText::new(details.as_str()).color(sub)).truncate()).on_hover_text(details.as_str());
    }

    fn draw_toolbar(&mut self, ui: &mut Ui) {
        // The buttons are laid out first, from the right end; the account takes what is left.
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy = self.busy();
                let pending = self.ws.as_ref().map(|w| w.change_count()).unwrap_or(0);
                // A copy (cheap: shared textures), so the buttons can also change `self`.
                let skin_handle = self.skin.clone();
                let skin = skin_handle.as_ref();
                if theme::button(ui, skin, "⚙", BtnKind::Quiet, true).on_hover_text("Settings: access token, log out, theme…").clicked() {
                    self.show_settings = true;
                    self.cache_size = None;
                    self.workspace_count = None;
                }
                let push_label = format!("⬆ Push {pending} change{}", if pending == 1 { "" } else { "s" });
                let kind = if pending > 0 { BtnKind::Primary } else { BtnKind::Normal };
                // ▾: check with Meta, or discard changes.
                if theme::split_button(ui, skin, &push_label, kind, !busy && pending > 0, "Check or discard the changes", |ui| {
                    self.draw_push_menu(ui);
                })
                .on_hover_text(format!("Review and upload local changes to Meta ({})", keys::key_text(Cmd::Post)))
                .clicked()
                {
                    self.acts.push(Act::OpenPush);
                }
                // ⬇ pairs with ⬆ Push. Not ⟳: that is ⟳ Refresh numbers, which reads only the numbers.
                if theme::button(ui, skin, "⬇ Download", BtnKind::Normal, !busy && self.ws.is_some())
                    .on_hover_text(format!(
                        "Get the latest campaigns, ad sets and ads from Meta, with the pixels, conversions and audiences, and in Analytics mode the numbers too. Your local changes are kept. ({})",
                        keys::key_text(Cmd::Download)
                    ))
                    .clicked()
                {
                    self.acts.push(Act::Pull);
                }
                ui.separator();
                if theme::button(ui, skin, "Events Manager", BtnKind::Quiet, self.ws.is_some())
                    .on_hover_text("Pixels (datasets), event activity and custom conversions (opens in its own window)")
                    .clicked()
                {
                    self.open_tool(ui.ctx(), Tool::Events);
                }
                if theme::button(ui, skin, "Audiences", BtnKind::Quiet, self.ws.is_some())
                    .on_hover_text("Custom, lookalike and saved audiences, and which ad sets use them (opens in its own window)")
                    .clicked()
                {
                    self.open_tool(ui.ctx(), Tool::Audiences);
                }
                if theme::button(ui, skin, "📂 Accounts", BtnKind::Quiet, !busy).on_hover_text(format!("{} · {}: in a new tab", keys::key_text(Cmd::OpenAccount), keys::key_text(Cmd::AddAccount))).clicked() {
                    self.local_list = model::list_workspaces();
                    self.show_open = true;
                }
                if self.settings.logged_out
                    && self.graph.is_none()
                    && theme::button(ui, skin, "Connect…", BtnKind::Normal, true).on_hover_text("Logged out — connect a Meta access token").clicked()
                {
                    self.show_welcome = true;
                    self.welcome_switch = false;
                }
                if let Some(days) = self.login_days_left().filter(|d| *d <= 14) {
                    let label = if days < 0 { "⚠ Login ended".to_string() } else { format!("⚠ Login ends in {days} d") };
                    if theme::button(ui, skin, &label, BtnKind::Normal, true)
                        .on_hover_text("Meta stops this token soon. Click to log in again and get a new one.")
                        .clicked()
                    {
                        self.show_welcome = true;
                        self.welcome_switch = true;
                    }
                }
                if let Some(job) = &self.job {
                    let cancelling = self.graph.as_ref().is_some_and(|g| g.is_cancelled());
                    if theme::button(ui, skin, "✖ Cancel", BtnKind::Normal, !cancelling).on_hover_text("Stop after the requests in flight").clicked()
                        && let Some(g) = &self.graph
                    {
                        g.cancel();
                    }
                    ui.add(egui::Spinner::new());
                    // Latest progress line, without its time stamp.
                    let step = self.log.last().map(|l| l.get(10..).unwrap_or(l).trim().to_string()).unwrap_or_default();
                    ui.label(format!(
                        "{} ({}s){}",
                        if cancelling { "Cancelling" } else { job.label.as_str() },
                        job.started.elapsed().as_secs(),
                        if step.is_empty() { String::new() } else { format!(" · {}", model::truncate(&step, 48)) }
                    ));
                } else if self.dirty {
                    ui.label(RichText::new("unsaved").color(gray()));
                }
                // Skins need their own colors (gray is unreadable on the Aero glass).
                let sub = self.skin.as_ref().map(|s| s.toolbar_text()).unwrap_or_else(gray);
                if let Some(g) = &self.graph
                    && let Some(u) = self.ws.as_ref().and_then(|ws| g.usage_of(&ws.account.id))
                {
                    api_usage_label(ui, &u, g.calls().total, sub);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| self.draw_account_line(ui, sub));
            });
        });
    }

    fn draw_tree(&mut self, ui: &mut Ui) {
        if self.ws.is_none() {
            return;
        }
        // Search, order and filter for the tree (saved).
        let mut changed = false;
        ui.add(TextEdit::singleline(&mut self.tree_search).hint_text("🔍 campaign or ad set").desired_width(ui.available_width() - 8.0));
        let w = (ui.available_width() - 24.0).max(80.0);
        egui::ComboBox::from_id_salt("tree_sort")
            .selected_text(format!("Order: {}", self.view.tree_sort.label()))
            .width(w)
            .show_ui(ui, |ui| {
                for o in TreeSort::ALL {
                    changed |= ui.selectable_value(&mut self.view.tree_sort, o, o.label()).changed();
                }
            });
        egui::ComboBox::from_id_salt("tree_show")
            .selected_text(format!("Show: {}", self.view.tree_show.label()))
            .width(w)
            .show_ui(ui, |ui| {
                for o in TreeShow::ALL {
                    changed |= ui.selectable_value(&mut self.view.tree_show, o, o.label()).changed();
                }
            });
        if changed {
            self.view.save();
        }
        ui.separator();
        if !self.only.is_empty() {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.rev.hash(&mut h);
            self.only.hash(&mut h);
            let key = h.finish();
            if self.only_tree.as_ref().is_none_or(|(k, _, _)| *k != key)
                && let Some(ws) = &self.ws
            {
                self.only_tree = Some((key, session::only_ids(ws, &self.only, Kind::Campaign), session::only_ids(ws, &self.only, Kind::AdSet)));
            }
        }
        let Some(ws) = &self.ws else { return };
        let mut nodes = view::tree(ws, &self.tree_search, self.view.tree_show, self.view.tree_sort);
        if let Some((_, camps, sets)) = self.only_tree.as_ref().filter(|_| !self.only.is_empty()) {
            nodes.retain(|n| camps.contains(&n.campaign.id));
            for n in &mut nodes {
                n.adsets.retain(|s| sets.contains(&s.id));
            }
        }
        let total = ws.of_kind(Kind::Campaign).count();
        let searching = !self.tree_search.trim().is_empty();
        let acts = &mut self.acts;
        let stats = &self.stats;
        // The tree shows what is picked above the table (the selected campaigns and ad
        // sets) and changes it: a click picks only that one, Ctrl+click adds or removes.
        let selected = &self.selected;
        let nothing_picked = !selected.iter().filter_map(|id| ws.get(id)).any(|e| matches!(e.kind, Kind::Campaign | Kind::AdSet));
        egui::ScrollArea::vertical().id_salt("tree").auto_shrink([false; 2]).show(ui, |ui| {
            let (label, count) = if !self.only.is_empty() {
                (format!("⭐ {}", self.only_name), format!(" ({} campaign{})", nodes.len(), if nodes.len() == 1 { "" } else { "s" }))
            } else if nodes.len() == total {
                ("All campaigns".to_string(), format!(" ({total})"))
            } else {
                ("All campaigns".to_string(), format!(" ({} of {total} shown)", nodes.len()))
            };
            // Bold only when not selected: bold text takes the strong text color, which
            // is black and unreadable on a dark selection.
            let header = |s: String| if nothing_picked { RichText::new(s) } else { RichText::new(s).strong() };
            if ui.add(tree_entry(nothing_picked, header(label), Some(header(count).into()))).clicked() {
                acts.push(Act::TreePick(None));
            }
            if nodes.is_empty() {
                ui.label(RichText::new("Nothing matches.").color(gray()));
            }
            for node in &nodes {
                let c = node.campaign;
                let id = ui.make_persistent_id(("tree", &c.id));
                let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
                if searching && node.matched_children {
                    state.set_open(true);
                }
                state
                    .show_header(ui, |ui| {
                        let sel = selected.contains(&c.id);
                        let color = if sel { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
                        let mark = change_mark(ws, c, stats.inside.get(&c.id));
                        let r = ui.add(tree_entry(sel, entity_label(c, color, sel, mark.as_ref().map(|m| m.0)), None));
                        status::tree_dot(ui, &r, c.delivery(), sel);
                        if let Some((m, _)) = &mark {
                            status::tree_mark(ui, &r, *m, sel);
                        }
                        let mut tip = format!("{}\nClick: its ad sets. {}+click: add it to the selection", status::label(c.delivery()), keys::CLICK_MOD);
                        if let Some((_, what)) = &mark {
                            tip = format!("{what}\n{tip}");
                        }
                        if r.on_hover_text(tip).clicked() {
                            acts.push(Act::TreePick(Some(c.id.clone())));
                        }
                    })
                    .body(|ui| {
                        if node.adsets.is_empty() {
                            ui.label(RichText::new("no ad sets").color(gray()).small());
                        }
                        for s in &node.adsets {
                            let n = stats.children.get(&s.id).copied().unwrap_or(0);
                            let sel = selected.contains(&s.id);
                            let color = if sel { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
                            let mark = change_mark(ws, s, stats.inside.get(&s.id));
                            let name = entity_label(s, color, sel, mark.as_ref().map(|m| m.0));
                            let count_color = if sel { color } else { gray() };
                            let count = egui::text::LayoutJob::single_section(format!("  ({n})"), egui::TextFormat { color: count_color, ..Default::default() });
                            let r = ui.add(tree_entry(sel, name, Some(count.into())));
                            status::tree_dot(ui, &r, s.delivery(), sel);
                            if let Some((m, _)) = &mark {
                                status::tree_mark(ui, &r, *m, sel);
                            }
                            let mut tip = format!("{}\nClick: its ads. {}+click: add it to the selection", status::label(s.delivery()), keys::CLICK_MOD);
                            if let Some((_, what)) = &mark {
                                tip = format!("{what}\n{tip}");
                            }
                            if r.on_hover_text(tip).clicked() {
                                acts.push(Act::TreePick(Some(s.id.clone())));
                            }
                        }
                    });
            }
        });
    }

    fn draw_center(&mut self, ui: &mut Ui) {
        if self.ws.is_none() {
            let connected = self.graph.is_some() || (!self.settings.logged_out && self.token_check.as_ref().is_some_and(|r| r.is_ok()));
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.heading("Meta Ads Offline Editor");
                ui.add_space(6.0);
                if connected {
                    ui.label(RichText::new("Download an ad account to start editing it offline.").color(gray()));
                    ui.add_space(12.0);
                    if ui.button("📂 Open or download an account").clicked() {
                        self.local_list = model::list_workspaces();
                        self.show_open = true;
                    }
                } else {
                    ui.label(RichText::new("Connect your Meta account to begin.").color(gray()));
                    ui.add_space(12.0);
                    if ui.button("Connect your Meta account").clicked() {
                        self.show_welcome = true;
                        self.welcome_switch = false;
                    }
                }
            });
            return;
        }
        // What "➕ New" makes here: a campaign; an ad set in the picked campaign; an ad in
        // the picked ad set. Under a favorite with a single campaign (or ad set), there.
        let only_single: (Option<String>, Option<String>) = match self.only_tree.as_ref().filter(|_| !self.only.is_empty()) {
            Some((_, camps, sets)) => (
                (camps.len() == 1).then(|| camps.iter().next().cloned()).flatten(),
                (sets.len() == 1).then(|| sets.iter().next().cloned()).flatten(),
            ),
            None => (None, None),
        };
        self.refresh_rows();
        let ws = self.ws.as_ref().unwrap();
        let parents = view::ParentFilter::of(ws, &self.selected);
        let one = |ids: &std::collections::BTreeSet<String>| (ids.len() == 1).then(|| ids.iter().next().cloned()).flatten();
        let new_item: Option<(&str, Option<Act>, &str)> = match self.level {
            Kind::Campaign => Some(("➕ New campaign", Some(Act::NewCampaign), "")),
            Kind::AdSet => {
                let parent = one(&parents.campaigns).or_else(|| only_single.0.clone());
                Some(("➕ New ad set", parent.map(Act::NewAdSet), "Select one campaign first"))
            }
            Kind::Ad => {
                let parent = one(&parents.adsets).or_else(|| only_single.1.clone());
                Some(("➕ New ad", parent.map(Act::NewAd), "Select one ad set first"))
            }
            Kind::Creative => None,
        };
        // Above the rows, two lines. First: the level tabs, as in Ads Manager (what is
        // selected at a level limits the levels below it: "Ad sets for 2 campaigns";
        // "2 selected ✖" clears it), then how many rows show and the search. Second:
        // ➕ New, the actions for the selected rows (only while some are), View and Columns.
        let tabs: Vec<(Kind, String, usize, Option<String>)> = LEVELS
            .iter()
            .map(|&k| (k, parents.level_label(k), view::selected_count(ws, &self.selected, &parents, k), limited_by(ws, &parents, k)))
            .collect();
        let level = self.level;
        let (shown, total) = (self.rows.len(), self.rows_total);
        // What hides rows, for the red count's tooltip.
        let mut hiding: Vec<String> = Vec::new();
        if !self.search.trim().is_empty() {
            hiding.push(format!("the search “{}”", self.search.trim()));
        }
        if self.view.show != RowShow::All {
            hiding.push(format!("Show: {}", self.view.show.label()));
        }
        let n_filters = self.active_filters(level).len();
        if n_filters > 0 {
            hiding.push(format!("{n_filters} column filter{}", if n_filters == 1 { "" } else { "s" }));
        }
        if self.view.hide_deleted {
            hiding.push("hiding archived/deleted".to_string());
        }
        let analytics = self.view.analytics;
        let period = Period::from_key(&self.view.period);
        if self.hides_undelivered() {
            hiding.push(format!("no delivery in {} (View ▾)", period.label().to_lowercase()));
        }
        ui.horizontal_wrapped(|ui| {
            // The mode first: it decides what every column and Properties show.
            if let Some(on) = analytics::mode_switch(ui, analytics) {
                self.acts.push(Act::SetAnalytics(on));
            }
            ui.separator();
            for (k, label, n, tip) in tabs {
                let r = theme::tab(ui, &label, level == k);
                let r = match tip {
                    Some(t) => r.on_hover_text(t),
                    None => r,
                };
                if r.clicked() && level != k {
                    self.level = k;
                    self.anchor = None;
                }
                if n > 0 {
                    let what = if n == 1 { k.label() } else { k.plural() }.to_lowercase();
                    if ui.small_button(format!("{n} selected ✖")).on_hover_text(format!("Clear the {n} selected {what}")).clicked() {
                        self.acts.push(Act::ClearSelection(k));
                    }
                }
                ui.add_space(6.0);
            }
            // How many rows show (red while some are hidden), and the search, at the right.
            let count = if shown < total {
                format!("Showing {shown} of {total} rows ✖")
            } else {
                format!("{total} row{}", if total == 1 { "" } else { "s" })
            };
            let search_w = 170.0;
            let sp = ui.spacing();
            let right = text_width(ui, &count) + 2.0 * sp.button_padding.x + sp.item_spacing.x + search_w + 2.0 * sp.button_padding.x;
            push_right_by(ui, right);
            if shown < total {
                let r = ui.add(egui::Button::new(RichText::new(count).color(red())).frame(false));
                if r.on_hover_text(format!("Hidden by {}. Click to show all rows ({}).", hiding.join(", "), keys::key_text(Cmd::ClearFilters))).clicked() {
                    // As `clear_filters` (`ws` is borrowed here).
                    self.search.clear();
                    self.col_filters.retain(|(k, _), _| *k != level);
                    self.view.show = RowShow::All;
                    self.view.hide_deleted = false;
                    if analytics {
                        self.view.only_delivered = false;
                    }
                    self.view.save();
                }
            } else {
                ui.label(RichText::new(count).color(gray()));
            }
            ui.add(TextEdit::singleline(&mut self.search).id(egui::Id::unique(SEARCH_ID)).hint_text("🔍 name or id").desired_width(search_w))
                .on_hover_text(keys::key_text(Cmd::Find));
        });
        // A menu asked for from the keyboard (Ctrl+H, Ctrl+B…) opens now; asked for
        // from the Edit menu, on the next frame (the click that chose it would close it).
        let open_menu = if ui.input(|i| i.pointer.any_click()) { None } else { self.open_menu.take() };
        let rename_box = match open_menu {
            Some(OpenMenu::Rename(b)) => Some(b),
            _ => None,
        };
        // Selection actions, most used first and framed, the rest quiet, Delete in red;
        // View and Columns at the right end.
        let sel: Vec<String> = self.rows.iter().filter(|id| self.selected.contains(*id)).cloned().collect();
        let skin_handle = self.skin.clone();
        let skin = skin_handle.as_ref();
        // Analytics mode: the period, and how its numbers are doing (read when, being
        // read, failed), first on the line.
        let numbers_line = analytics.then(|| {
            let account = ws.account.id.as_str();
            let key = period.key();
            let cache = self.numbers.get(account);
            let rows = cache.and_then(|c| c.rows(&key, Level::of(level)).or_else(|| c.rows(&key, Level::Account)));
            let round = format!("{account}|{key}");
            let failed = self.numbers_failed.get(&round).map(|(e, _)| e.clone());
            let today = insights::account_today(ws);
            // Meta has newer numbers by now (they are not read again by themselves).
            let old = rows.is_some_and(|r| insights::stale(&r.fetched_at, &r.day, &period, today, chrono::Local::now()));
            (
                rows.and_then(insights::Rows::days),
                rows.and_then(insights::Rows::fetched),
                self.numbers_busy.contains(&round),
                failed,
                rows.map(|r| r.missing.clone()).unwrap_or_default(),
                today,
                ws.account.timezone_name.clone(),
                self.api_use(account).filter(|u| *u >= 75),
                old,
            )
        });
        let logged_out = self.settings.logged_out;
        ui.horizontal_wrapped(|ui| {
            if let Some((days, fetched, reading, failed, missing, today, tz, paused, old)) = &numbers_line {
                analytics::period_menu(ui, skin, &period, *days, *today, tz, &mut self.acts);
                if *reading {
                    ui.add(egui::Spinner::new());
                    ui.label(RichText::new("Reading the numbers…").color(gray()));
                } else if logged_out {
                    let t = fetched.map(|t| format!(" (as of {})", analytics::as_of(t))).unwrap_or_default();
                    ui.label(RichText::new(format!("Logged out: numbers as last read{t}")).color(amber()))
                        .on_hover_text("Log in again in ⚙ Settings to read them from Meta");
                } else {
                    if let Some(e) = failed {
                        ui.label(RichText::new(format!("Could not read the numbers: {}", model::truncate(e, 60))).color(red()))
                            .on_hover_text(e.as_str());
                    } else if let Some(u) = paused {
                        ui.label(RichText::new(format!("Paused at {u}% of Meta's API limit")).color(amber())).on_hover_text(
                            "The account is close to Meta's limit (its other tools count too), so the numbers are not read by themselves. ⟳ Refresh numbers reads them anyway.",
                        );
                    } else if let Some(t) = fetched {
                        let (color, tip) = if *old {
                            (amber(), "When Meta gave these numbers. Meta has newer ones by now: ⟳ Refresh numbers (F5) reads them. Numbers are not read again by themselves, to spare the account's API limit.")
                        } else {
                            (gray(), "When Meta gave these numbers. Meta's own numbers can be a few minutes behind. ⟳ Refresh numbers (F5) reads them again.")
                        };
                        ui.label(RichText::new(format!("as of {}", analytics::as_of(*t))).color(color)).on_hover_text(tip);
                    }
                    // Named, unlike a bare ⟳: next to ⬇ Download it must say what it reads.
                    if theme::button(ui, skin, "⟳ Refresh numbers", BtnKind::Quiet, true)
                        .on_hover_text(format!(
                            "Read the numbers from Meta again now ({}). Only the numbers: campaigns, ad sets and ads made or changed in Ads Manager come with ⬇ Download.",
                            keys::key_text(Cmd::RefreshNumbers)
                        ))
                        .clicked()
                    {
                        self.acts.push(Act::RefreshNumbers);
                    }
                }
                if !missing.is_empty() {
                    ui.label(RichText::new("⚠").color(amber()))
                        .on_hover_text(format!("Meta did not give {} with this API version: those columns stay empty.", missing.join(", ")));
                }
                ui.separator();
            }
            if let Some((label, act, why)) = new_item {
                let b = theme::button(ui, skin, label, BtnKind::Normal, act.is_some());
                if b.on_disabled_hover_text(why).clicked()
                    && let Some(a) = act
                {
                    self.acts.push(a);
                }
            }
            if !sel.is_empty() {
                let picked: Vec<&Entity> = sel.iter().filter_map(|id| ws.get(id)).collect();
                ui.separator();
                // Only the switch that changes something: Activate for paused rows, Pause
                // for active ones, both for a mix.
                let can_activate = picked.iter().any(|e| e.status() != "ACTIVE" && !e.is_deleted());
                let can_pause = picked.iter().any(|e| e.status() == "ACTIVE");
                if can_activate && theme::button(ui, skin, "▶ Activate", BtnKind::Normal, true).on_hover_text(keys::key_text(Cmd::Activate)).clicked() {
                    self.acts.push(Act::Status(sel.clone(), "ACTIVE"));
                }
                if can_pause && theme::button(ui, skin, "⏸ Pause", BtnKind::Normal, true).on_hover_text(keys::key_text(Cmd::Pause)).clicked() {
                    self.acts.push(Act::Status(sel.clone(), "PAUSED"));
                }
                if can_activate || can_pause {
                    ui.separator();
                }
                if matches!(level, Kind::Campaign | Kind::AdSet) {
                    let open = open_menu == Some(OpenMenu::Budget);
                    theme::menu_button_opening(ui, skin, "Budget", BtnKind::Quiet, true, open, |ui| {
                        ui.horizontal(|ui| {
                            for (label, f) in [("-20%", 0.8), ("-10%", 0.9), ("+10%", 1.1), ("+20%", 1.2), ("+50%", 1.5)] {
                                if ui.button(label).clicked() {
                                    self.acts.push(Act::ScaleBudget(sel.clone(), f));
                                    ui.close();
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("Set to");
                            let r = ui.add(TextEdit::singleline(&mut self.bulk.budget).desired_width(80.0).hint_text("50,00"));
                            if open {
                                r.request_focus();
                            }
                            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if ui.button("Apply").clicked() || enter {
                                self.acts.push(Act::SetBudget(sel.clone(), self.bulk.budget.clone()));
                                ui.close();
                            }
                        });
                    })
                    .on_hover_text(keys::key_text(Cmd::Budgets));
                }
                theme::menu_button(ui, skin, "Duplicate", BtnKind::Quiet, false, |ui| {
                    if ui.button("Only the selected").clicked() {
                        self.acts.push(Act::Duplicate(sel.clone(), false));
                        ui.close();
                    }
                    if level != Kind::Ad && ui.button("With everything inside").clicked() {
                        self.acts.push(Act::Duplicate(sel.clone(), true));
                        ui.close();
                    }
                });
                theme::menu_button_opening(ui, skin, "Rename", BtnKind::Quiet, true, rename_box.is_some(), |ui| {
                    let mut enter = false;
                    egui::Grid::new("rename").num_columns(2).show(ui, |ui| {
                        let bulk = &mut self.bulk;
                        for (label, text, field) in [
                            ("Find", &mut bulk.find, Some(RenameBox::Find)),
                            ("Replace with", &mut bulk.replace, None),
                            ("Add prefix", &mut bulk.prefix, None),
                            ("Add suffix", &mut bulk.suffix, Some(RenameBox::Suffix)),
                        ] {
                            ui.label(label);
                            let r = ui.text_edit_singleline(text);
                            if field.is_some() && rename_box == field {
                                r.request_focus();
                            }
                            enter |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            ui.end_row();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Capitalization");
                        for c in Case::ALL {
                            ui.selectable_value(&mut self.bulk.case, c, c.label());
                        }
                    });
                    ui.label(RichText::new(format!(
                        "Enter renames · {}, {} and {} open this menu",
                        keys::key_text(Cmd::ReplaceText),
                        keys::key_text(Cmd::AppendText),
                        keys::key_text(Cmd::Capitalization)
                    )).color(gray()).small());
                    if ui.button("Rename selected").clicked() || enter {
                        self.acts.push(Act::Rename(sel.clone()));
                        ui.close();
                    }
                });
                // Only when there is something to undo.
                if picked.iter().any(|e| e.is_modified())
                    && theme::button(ui, skin, "↺ Revert", BtnKind::Quiet, true)
                        .on_hover_text(format!("Undo the pending changes of the selected rows ({})", keys::key_text(Cmd::RevertSelected)))
                        .clicked()
                {
                    self.acts.push(Act::Revert(sel.clone()));
                }
                theme::menu_button(ui, skin, "More", BtnKind::Quiet, false, |ui| {
                    if ui.button("Archive").clicked() {
                        self.acts.push(Act::Status(sel.clone(), "ARCHIVED"));
                        ui.close();
                    }
                    if ui.button("Export selection to CSV…").clicked() {
                        self.acts.push(Act::ExportCsv { kind: level, only: Some(sel.clone()) });
                        ui.close();
                    }
                });
                if theme::button(ui, skin, "🗑 Delete", BtnKind::Danger, true).on_hover_text("Marked now, deleted on Meta when you push (Delete key)").clicked() {
                    self.acts.push(Act::Delete(sel.clone()));
                }
            }
            let view_label = match self.view.show {
                RowShow::All => "View".to_string(),
                other => format!("View: {}", other.label()),
            };
            let right = theme::button_width(ui, skin, &format!("{view_label} ▾"), BtnKind::Quiet)
                + ui.spacing().item_spacing.x
                + theme::button_width(ui, None, "⚙ Columns", BtnKind::Normal)
                + 1.0;
            push_right_by(ui, right);
            let mut changed = false;
            theme::menu_button(ui, skin, &view_label, BtnKind::Quiet, true, |ui| {
                ui.label(RichText::new("Show").color(gray()).small());
                for o in RowShow::ALL {
                    changed |= ui.radio_value(&mut self.view.show, o, o.label()).changed();
                }
                changed |= ui.checkbox(&mut self.view.hide_deleted, "Hide archived/deleted").changed();
                if analytics {
                    changed |= ui
                        .checkbox(&mut self.view.only_delivered, "Only items with delivery in the period")
                        .on_hover_text("Leave out what had no impressions in the period")
                        .changed();
                }
                ui.separator();
                changed |= ui.checkbox(&mut self.view.filter_row, "Filter boxes under the column titles").changed();
                if self.view.sort_in(level, analytics).is_some() && ui.button("Sort back to Meta's order").clicked() {
                    self.view.sorts_in(analytics).remove(&level);
                    changed = true;
                }
            });
            if columns_menu(ui, &mut self.view, level, analytics) {
                changed = true;
            }
            if changed {
                self.view.save();
            }
        });
        if !self.only.is_empty() {
            let ws = self.ws.as_ref().unwrap();
            let kind = self.only.iter().find_map(|i| ws.get(i)).map(|e| e.kind);
            let left = self.only.iter().filter(|i| ws.get(i).is_some()).count();
            let what = match kind {
                Some(k) => format!("{left} {}", if left == 1 { k.label().to_lowercase() } else { k.plural().to_lowercase() }),
                None => "nothing left in this account".to_string(),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("⭐ {}", self.only_name)).strong().color(amber()));
                ui.label(RichText::new(format!("only {what} and what is inside them")).color(gray()));
                if ui.small_button("✖ show all").on_hover_text("Stop limiting this tab to the favorite").clicked() {
                    self.acts.push(Act::ClearOnly);
                }
            });
        }
        // A tab clicked or a search typed above changes the rows.
        self.refresh_rows();
        let sel = self.visible_selection();
        let totals = if self.view.analytics { self.header_totals(&sel) } else { None };
        ui.separator();
        egui::ScrollArea::horizontal().id_salt("table_h").auto_shrink([false; 2]).show(ui, |ui| self.draw_table(ui, totals.as_ref()));
    }

    /// `totals` (Analytics mode): what the header shows under the numbers' titles.
    fn draw_table(&mut self, ui: &mut Ui, totals: Option<&(String, Metrics)>) {
        let level = self.level;
        let analytics = self.view.analytics;
        let cols = self.view.columns_in(level, analytics);
        let cols_key = cols.join(",");
        // Filter boxes under the titles: when asked for in View, or while one is in use.
        let filter_row = self.view.filter_row || !self.active_filters(level).is_empty();
        // Analytics mode adds a line of totals under the titles.
        let header_h = 24.0 + if filter_row { 22.0 } else { 0.0 } + if analytics { 18.0 } else { 0.0 };
        let ws = self.ws.as_ref().unwrap();
        // Through the fields (not `level_numbers`), so the table can still change others.
        let numbers = if analytics { self.numbers.get(&ws.account.id).and_then(|c| c.rows(&self.view.period, Level::of(level))) } else { None };
        let (currency, lib) = (ws.account.currency.as_str(), &ws.library);
        let rows = &self.rows;
        let selected = &self.selected;
        let focus = self.focus.as_deref();
        let acts = &mut self.acts;
        let stats = &self.stats;
        let col_filters = &mut self.col_filters;
        let thumbs = &mut self.thumbs;
        let row_height = if cols.iter().any(|c| c == "preview") { 46.0 } else { 22.0 };
        // Page Up / Page Down move by what fits on the screen.
        self.page_rows = (((ui.available_height() - header_h) / row_height).floor() as usize).max(1);
        let scroll_to = self.scroll_to_row.take();
        let header_skin = self.skin.clone();
        let current_sort = self.view.sort_in(level, analytics).cloned();
        let mut sort_click: Option<String> = None;
        let mut filters_changed = false;
        let hover = &mut self.table_hover;
        hover.start(ui, header_h);

        let mut tb = TableBuilder::new(ui)
            .id_salt(("table", level, cols_key))
            .striped(true)
            .resizable(true)
            .sense(Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(18.0));
        if let Some(r) = scroll_to {
            tb = tb.scroll_to_row(r, None);
        }
        for (i, id) in cols.iter().enumerate() {
            let w = view::column(level, id).map_or(120.0, |c| c.width);
            tb = tb.column(if i + 1 == cols.len() { Column::remainder().at_least(80.0) } else { Column::initial(w).at_least(40.0).clip(true) });
        }
        tb.header(header_h, |mut h| {
            h.col(|ui| {
                if let Some(sk) = &header_skin {
                    sk.header_cell(ui);
                }
            });
            for id in &cols {
                let def = view::column(level, id);
                if id == "preview" {
                    h.col(|ui| {
                        if let Some(sk) = &header_skin {
                            sk.header_cell(ui);
                        }
                        ui.strong("Preview");
                    });
                    continue;
                }
                // Numbers line up at the right, as in Ads Manager (Results has words too).
                let right = insights::is_metric(id) && id != "m_results";
                h.col(|ui| {
                    if let Some(sk) = &header_skin {
                        sk.header_cell(ui);
                    }
                    let layout = egui::Layout::top_down(if right { egui::Align::Max } else { egui::Align::Min });
                    ui.with_layout(layout, |ui| {
                        let arrow = match &current_sort {
                            Some(s) if &s.column == id => {
                                if s.ascending { " ↑" } else { " ↓" }
                            }
                            _ => "",
                        };
                        let title = def.map_or(id.as_str(), |d| d.title);
                        let help = def.map_or("", |d| d.help);
                        let r = ui.add(egui::Label::new(RichText::new(format!("{title}{arrow}")).strong()).sense(Sense::click()).truncate());
                        let tip = if help.is_empty() {
                            "Click to sort (again: reverse, again: Meta's order). View ▾ → Filter boxes to filter by it.".to_string()
                        } else {
                            format!("{help}\nClick to sort (again: reverse, again: Meta's order). View ▾ → Filter boxes to filter by it.")
                        };
                        if r.on_hover_text(tip).clicked() {
                            sort_click = Some(id.clone());
                        }
                        // Analytics mode: the totals of the rows shown (or selected).
                        if analytics {
                            let (text, tip) = match (id.as_str(), totals) {
                                ("name", Some((what, _))) => (format!("Σ {what}"), "Totals under the numbers: of the rows shown, or of the selected rows when two or more are selected".to_string()),
                                ("name", None) => (String::new(), String::new()),
                                (c, Some((_, t))) if insights::is_metric(c) => {
                                    let text = insights::cell(Some(t), c, currency, lib).text;
                                    match c {
                                        "m_reach" | "m_frequency" if text.is_empty() => {
                                            ("—".into(), "Reach counts each person once: it does not add up across rows".into())
                                        }
                                        _ if text.is_empty() => ("—".into(), String::new()),
                                        _ => (text, String::new()),
                                    }
                                }
                                _ => (String::new(), String::new()),
                            };
                            let r = ui.add(egui::Label::new(RichText::new(text).color(gray())).truncate());
                            if !tip.is_empty() {
                                r.on_hover_text(tip);
                            }
                        }
                        if filter_row {
                            let f = col_filters.entry((level, id.clone())).or_default();
                            let te = TextEdit::singleline(f).hint_text("filter").desired_width(f32::INFINITY).font(egui::TextStyle::Small);
                            if ui
                                .add(te)
                                .on_hover_text("text = contains · !text = does not contain · =text = exactly\n>50  >=50  <10  <=10 for numbers · empty · !empty · a|b = either")
                                .changed()
                            {
                                filters_changed = true;
                            }
                        }
                    });
                });
            }
        })
        .body(|body| {
            body.rows(row_height, rows.len(), |mut row| {
                let i = row.index();
                let Some(e) = ws.get(&rows[i]) else { return };
                let row_selected = selected.contains(&e.id) || focus == Some(e.id.as_str());
                row.set_selected(row_selected);
                row.set_hovered(hover.is(i));
                let mut name_clicked = false;
                row.col(|ui| {
                    if let Some((mark, tip)) = change_mark(ws, e, stats.inside.get(&e.id)) {
                        let (rect, r) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                        status::paint_mark(ui, rect.center(), mark, row_selected);
                        r.on_hover_text(tip);
                    }
                });
                for id in &cols {
                    match id.as_str() {
                        "preview" => {
                            let cr = if e.kind == Kind::Ad { e.creative_id().and_then(|c| ws.get(c)) } else { Some(e) };
                            let media = cr.and_then(view::table_thumb);
                            row.col(|ui| {
                                if let Some(m) = &media {
                                    square_thumb(ui, thumbs, m, 40.0, false);
                                }
                            });
                        }
                        "status" => {
                            row.col(|ui| {
                                status::switch(ui, e, false, acts);
                            });
                        }
                        "delivery" => {
                            row.col(|ui| {
                                status::show(ui, e.str("effective_status"), None);
                            });
                        }
                        "id" => {
                            row.col(|ui| {
                                ui.label(RichText::new(&e.id).color(cell_color(ui, gray())).monospace().small());
                            });
                        }
                        "name" => {
                            let changed = e.field_changed("name") && !e.is_new();
                            let deleted = e.is_deleted();
                            row.col(|ui| {
                                let mut t = RichText::new(e.name());
                                if changed {
                                    t = t.color(cell_color(ui, amber()));
                                }
                                if deleted {
                                    t = t.strikethrough().color(cell_color(ui, gray()));
                                }
                                // Clickable, so screen readers and UI Automation can pick the row.
                                name_clicked = ui.add(egui::Label::new(t).truncate().selectable(false).sense(Sense::click())).clicked();
                            });
                        }
                        "m_results" => {
                            let parts = numbers.and_then(|n| n.rows.get(&e.id)).and_then(|m| insights::results_parts(m, lib));
                            row.col(|ui| {
                                if let Some((n, what)) = parts {
                                    ui.label(RichText::new(n));
                                    ui.add(egui::Label::new(RichText::new(what).small().color(cell_color(ui, gray()))).truncate().selectable(false));
                                }
                            });
                        }
                        col if insights::is_metric(col) => {
                            let m = numbers.and_then(|n| n.rows.get(&e.id));
                            let cl = insights::cell(m, col, currency, lib);
                            let color = match (col, m) {
                                (_, _) if cl.text == "—" => Some(gray()),
                                ("m_quality" | "m_engagement_rank" | "m_conversion_rank", Some(m)) => {
                                    let r = match col {
                                        "m_quality" => &m.quality,
                                        "m_engagement_rank" => &m.engagement_rank,
                                        _ => &m.conversion_rank,
                                    };
                                    if r == "ABOVE_AVERAGE" {
                                        Some(green())
                                    } else if r.starts_with("BELOW_AVERAGE") {
                                        Some(amber())
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            row.col(|ui| {
                                let mut t = RichText::new(cl.text);
                                if let Some(c) = color {
                                    t = t.color(cell_color(ui, c));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.add(egui::Label::new(t).selectable(false));
                                });
                            });
                        }
                        col => {
                            let cl = view::cell(ws, stats, e, col);
                            let secondary = matches!(col, "campaign" | "adset" | "creative_id" | "created" | "updated");
                            let text = cl.text.replace(['\n', '\r'], " ");
                            let color = if cl.changed {
                                Some(amber())
                            } else if secondary {
                                Some(gray())
                            } else if col == "error" {
                                Some(red())
                            } else {
                                None
                            };
                            row.col(|ui| {
                                let mut t = RichText::new(text);
                                if let Some(c) = color {
                                    t = t.color(cell_color(ui, c));
                                }
                                ui.add(egui::Label::new(t).truncate().selectable(false));
                            });
                        }
                    }
                }
                hover.check(i, &row.response());
                if name_clicked || row.response().clicked() {
                    acts.push(Act::Focus { id: e.id.clone(), row: Some(i) });
                }
            });
        });
        hover.finish(ui.ctx());

        if let Some(col) = sort_click {
            // Numbers and dates read best biggest/newest first (costs: cheapest first).
            let first_ascending = if insights::is_metric(&col) {
                !insights::sorts_descending(&col)
            } else {
                !matches!(
                    col.as_str(),
                    "budget" | "spend_cap" | "bid_amount" | "adsets" | "ads" | "media" | "enhancements" | "created" | "updated" | "changes"
                )
            };
            // A click sorts, the next reverses, the next goes back to Meta's order.
            let sorts = self.view.sorts_in(analytics);
            match current_sort {
                Some(s) if s.column == col && s.ascending == first_ascending => {
                    sorts.insert(level, SortSpec { column: col, ascending: !first_ascending });
                }
                Some(s) if s.column == col => {
                    sorts.remove(&level);
                }
                _ => {
                    sorts.insert(level, SortSpec { column: col, ascending: first_ascending });
                }
            }
            self.view.save();
            ui.ctx().request_repaint();
        }
        if filters_changed {
            ui.ctx().request_repaint();
        }
    }

    fn draw_inspector(&mut self, ui: &mut Ui) {
        if self.view.analytics {
            self.draw_numbers_inspector(ui);
            return;
        }
        let Some(ws) = &self.ws else { return };
        let Some(id) = self.focus.clone() else {
            ui.label(RichText::new("Select a row to see and edit its fields.").color(gray()));
            return;
        };
        let Some(e) = ws.get(&id) else { return };
        let acts = &mut self.acts;
        let buffers = &mut self.buffers;
        let errors = &mut self.buffer_errors;
        let thumbs = &mut self.thumbs;
        let media_sel = &mut self.media_sel;
        let tsearch = &mut self.tsearch;
        let ig_lookup = &self.ig_lookup;
        let identities = self.identities.get(&ws.account.id);
        let media_lib = self.media_lib.get(&ws.account.id);
        let preview_ig = &mut self.preview_on_instagram;
        let pixel_loading = &self.events_ui.loading;
        let skin = self.skin.as_ref();
        let btn = |ui: &mut Ui, label: &str, kind: BtnKind| theme::button(ui, skin, label, kind, true).clicked();
        egui::ScrollArea::vertical().id_salt("inspector").auto_shrink([false; 2]).show(ui, |ui| {
            ui.label(RichText::new(e.kind.label().to_uppercase()).color(gray()).small());
            ui.label(RichText::new(if e.name().is_empty() { "(no name)" } else { e.name() }).strong().size(15.0));
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&e.id).monospace().color(gray()));
                if e.is_new() {
                    ui.label(RichText::new("NEW · created on push").color(green()).small());
                } else if e.is_modified() {
                    ui.label(RichText::new(format!("{} field(s) changed", edit::change_list(ws, e).len())).color(amber()).small());
                }
            });
            if let Some(err) = last_error(ws, e) {
                ui.label(RichText::new(format!("Last error: {err}")).color(red()));
            }
            if let Some(fb) = e.get("ad_review_feedback") {
                ui.label(RichText::new(format!("Review: {}", model::short_value(Some(fb), 400))).color(red()));
            }
            ui.horizontal_wrapped(|ui| {
                // The next step for this item first, framed; edits quiet; Delete apart.
                match e.kind {
                    Kind::Campaign if btn(ui, "➕ New ad set", BtnKind::Normal) => acts.push(Act::NewAdSet(id.clone())),
                    Kind::AdSet if btn(ui, "➕ New ad", BtnKind::Normal) => acts.push(Act::NewAd(id.clone())),
                    _ => {}
                }
                match e.kind {
                    Kind::Campaign | Kind::AdSet => {
                        theme::menu_button(ui, skin, "Duplicate", BtnKind::Quiet, false, |ui| {
                            if ui.button(format!("Only this {}", e.kind.label().to_lowercase())).clicked() {
                                acts.push(Act::Duplicate(vec![id.clone()], false));
                                ui.close();
                            }
                            let with = if e.kind == Kind::Campaign { "With its ad sets and ads" } else { "With its ads" };
                            if ui.button(with).clicked() {
                                acts.push(Act::Duplicate(vec![id.clone()], true));
                                ui.close();
                            }
                        });
                    }
                    Kind::Ad if btn(ui, "⧉ Duplicate", BtnKind::Quiet) => acts.push(Act::Duplicate(vec![id.clone()], false)),
                    _ => {}
                }
                if e.is_modified() && btn(ui, "↺ Revert", BtnKind::Quiet) {
                    acts.push(Act::Revert(vec![id.clone()]));
                }
                if !e.is_deleted() {
                    let label = "🗑 Delete";
                    push_right(ui, skin, label, BtnKind::Danger);
                    if btn(ui, label, BtnKind::Danger) {
                        acts.push(Act::Delete(vec![id.clone()]));
                    }
                }
            });
            let preview_of = match e.kind {
                Kind::Ad => e.creative_id().and_then(|c| ws.get(c)),
                _ => None,
            };
            if let Some(cr) = preview_of {
                egui::CollapsingHeader::new(RichText::new("Preview").strong()).id_salt("preview_card").default_open(true).show(ui, |ui| {
                    preview_card(ui, ws, e, cr, skin, thumbs, media_sel, preview_ig, acts);
                });
            } else if e.kind == Kind::Ad {
                ui.label(RichText::new("No creative in this workspace for this ad, so no preview.").color(gray()).small());
            }
            ui.separator();

            egui::Grid::new(("fields", &id)).num_columns(2).spacing([8.0, 6.0]).striped(true).show(ui, |ui| {
                for spec in e.kind.fields() {
                    if spec.key == "id" {
                        continue;
                    }
                    if spec.ty == FieldType::Json {
                        continue; // shown below, full width
                    }
                    // An ad's creative is shown as the ad's own content, further down.
                    if e.kind == Kind::Ad && spec.key == "creative" {
                        continue;
                    }
                    if spec.ty == FieldType::ReadOnly && e.get(spec.key).is_none() {
                        continue;
                    }
                    if in_details(e.kind, spec.key) {
                        continue;
                    }
                    field_row(ui, ws, e, spec, buffers, errors, acts);
                    ui.end_row();
                    // Who the ad runs as, right under its name (as in Ads Manager).
                    if e.kind == Kind::Ad
                        && spec.key == "name"
                        && let Some(cr) = e.creative_id().and_then(|c| ws.get(c))
                    {
                        identity_rows(ui, ws, skin, e, cr, identities, ig_lookup, acts);
                    }
                }
            });
            // The campaign and ad set it belongs to: long names, rarely needed.
            let details: Vec<&FieldSpec> = e
                .kind
                .fields()
                .iter()
                .filter(|s| in_details(e.kind, s.key) && (e.get(s.key).is_some() || edit::can_edit(e, s)))
                .collect();
            if !details.is_empty() {
                egui::CollapsingHeader::new("Details").id_salt((&id, "details")).default_open(e.is_new()).show(ui, |ui| {
                    egui::Grid::new(("details_grid", &id)).num_columns(2).spacing([8.0, 6.0]).striped(true).show(ui, |ui| {
                        for spec in details {
                            field_row(ui, ws, e, spec, buffers, errors, acts);
                            ui.end_row();
                        }
                        if e.kind == Kind::Ad {
                            creative_id_row(ui, e);
                        }
                    });
                });
            }

            // An ad's creative, shown as the ad's own content (see `as_ad_content`).
            let content = match e.kind {
                Kind::Ad => e.creative_id().and_then(|c| ws.get(c)).map(|cr| (cr, as_ad_content(ws, e, cr))),
                _ => None,
            };
            if e.kind == Kind::Ad {
                ui.separator();
                ui.label(RichText::new("AD CREATIVE").color(gray()).small());
                match &content {
                    Some((cr, shown)) => {
                        let cr: &Entity = cr;
                        media_rows(ui, ws, e, cr, thumbs, media_lib, skin, acts);
                        ad_texts(ui, shown, buffers, acts);
                        let mut own = Vec::new();
                        egui::Grid::new(("creative_fields", &id)).num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
                            for spec in Kind::Creative.fields().iter().filter(|s| creative_field_in_ad(shown, s)) {
                                field_row(ui, ws, shown, spec, buffers, errors, &mut own);
                                ui.end_row();
                            }
                        });
                        acts.extend(own.into_iter().map(to_creative));
                        links(ui, edit::creative_on_meta(ws, e).unwrap_or(cr));
                        if cr.is_new() && !e.is_new() {
                            ui.label(
                                RichText::new("Meta does not edit a creative: on push this ad gets a new one with your changes, and goes through review again.")
                                    .color(gray())
                                    .small(),
                            );
                        }
                    }
                    None => {
                        ui.label(RichText::new("This ad has no content yet.").color(amber()));
                    }
                }
                copy_content_row(ui, ws, e, acts);
            }
            if e.kind == Kind::AdSet {
                adset::sections(ui, ws, e, tsearch, pixel_loading, buffers, errors, acts);
            }
            // Conversion, targeting, attribution and frequency cap have their own sections above.
            let own_section = |f: &&FieldSpec| {
                e.kind == Kind::AdSet && matches!(f.key, "promoted_object" | "targeting" | "attribution_spec" | "frequency_control_specs")
            };
            let json_fields: Vec<&FieldSpec> = e.kind.fields().iter().filter(|f| f.ty == FieldType::Json && !own_section(f)).collect();
            // An ad's creative specs (story, asset feed, enhancements) are the ad's too.
            let content_json: Vec<&FieldSpec> = match &content {
                Some(_) => Kind::Creative.fields().iter().filter(|f| f.ty == FieldType::Json).collect(),
                None => Vec::new(),
            };
            if !json_fields.is_empty() || !content_json.is_empty() {
                ui.separator();
                ui.label(RichText::new("ADVANCED (JSON, as in the Marketing API)").color(gray()).small());
            }
            json_sections(ui, ws, e, &json_fields, buffers, errors, acts);
            if let Some((_, shown)) = &content {
                let mut own = Vec::new();
                json_sections(ui, ws, shown, &content_json, buffers, errors, &mut own);
                acts.extend(own.into_iter().map(to_creative));
            }
        });
    }

    /// Properties in Analytics mode: the numbers of the item in focus (or of the whole
    /// account) in the period, as tiles; then step by step, as a chart and a table.
    fn draw_numbers_inspector(&mut self, ui: &mut Ui) {
        let Some(ws) = &self.ws else { return };
        let account = ws.account.id.as_str();
        let period = Period::from_key(&self.view.period);
        let key = period.key();
        let today = insights::account_today(ws);
        let cache = self.numbers.get(account);
        let focus = self.focus.as_ref().and_then(|f| ws.get(f)).filter(|e| e.kind != Kind::Creative);
        let (level, id) = match focus {
            Some(e) => (Level::of(e.kind), e.id.clone()),
            None => (Level::Account, account.to_string()),
        };
        let rows = cache.and_then(|c| c.rows(&key, level));
        let m = rows.and_then(|r| r.rows.get(&id));
        let daily = cache.and_then(|c| c.daily(&key, &id));
        let round = format!("{account}|{key}");
        let day_round = format!("{round}|{id}");
        let reading = self.numbers_busy.contains(&round);
        let reading_daily = self.numbers_busy.contains(&day_round);
        let failed = self.numbers_failed.get(&round).map(|(e, _)| e.as_str());
        let failed_daily = self.numbers_failed.get(&day_round).map(|(e, _)| e.as_str());
        let days = rows.and_then(insights::Rows::days).or_else(|| period.dates(today));
        let (currency, lib) = (ws.account.currency.as_str(), &ws.library);
        let acts = &mut self.acts;
        let chart_metric = &mut self.chart_metric;
        let skin = self.skin.as_ref();
        egui::ScrollArea::vertical().id_salt("numbers").auto_shrink([false; 2]).show(ui, |ui| {
            match focus {
                Some(e) => {
                    ui.label(RichText::new(e.kind.label().to_uppercase()).color(gray()).small());
                    ui.label(RichText::new(if e.name().is_empty() { "(no name)" } else { e.name() }).strong().size(15.0));
                    ui.horizontal_wrapped(|ui| {
                        status::switch(ui, e, true, acts);
                        status::show(ui, e.str("effective_status"), None);
                    });
                    ui.label(RichText::new(&e.id).monospace().color(gray()));
                }
                None => {
                    ui.label(RichText::new("AD ACCOUNT").color(gray()).small());
                    ui.label(RichText::new(&ws.account.name).strong().size(15.0));
                    ui.label(RichText::new("Select a row to see its own numbers.").color(gray()));
                }
            }
            ui.horizontal_wrapped(|ui| {
                let when = match (&period, days) {
                    (Period::Preset(p), Some((a, b))) => format!("{} · {}", p.label(), insights::days_text(a, b)),
                    _ => period.label(),
                };
                ui.label(RichText::new(when).strong());
                if let Some(t) = rows.and_then(insights::Rows::fetched) {
                    ui.label(RichText::new(format!("as of {}", analytics::as_of(t))).color(gray()));
                }
                if focus.is_some()
                    && theme::button(ui, skin, "✎ Edit settings", BtnKind::Quiet, true).on_hover_text(format!("Edit mode, on this item ({})", keys::key_text(Cmd::Analytics))).clicked()
                {
                    acts.push(Act::SetAnalytics(false));
                }
            });
            ui.separator();
            if focus.is_some_and(Entity::is_new) {
                ui.label(RichText::new("Not on Meta yet: it has numbers once it is pushed and delivers.").color(gray()));
                return;
            }
            let Some(m) = m else {
                let text = match (rows, failed) {
                    (Some(_), _) => RichText::new(format!("No delivery in {}.", period.label().to_lowercase())).color(gray()),
                    (None, _) if reading => RichText::new("Reading the numbers from Meta…").color(gray()),
                    (None, Some(e)) => RichText::new(format!("Could not read the numbers: {e}")).color(red()),
                    (None, None) => RichText::new("No numbers read for this period yet.").color(gray()),
                };
                ui.label(text);
                return;
            };
            // The key numbers, then how they went step by step, then the rest.
            analytics::key_tiles(ui, m, currency, lib);
            let step = insights::Step::for_period(&period, today);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("PER {}", step.label().to_uppercase())).color(gray()).small());
                analytics::chart_metric_menu(ui, skin, chart_metric);
                if reading_daily {
                    ui.add(egui::Spinner::new());
                }
            });
            match daily {
                Some(d) => analytics::day_chart(ui, d, *chart_metric, currency, reading_daily),
                None => {
                    // The chart's room, kept while it is read (nothing jumps when it comes).
                    let text = match failed_daily {
                        Some(e) => RichText::new(format!("Could not read them: {e}")).color(red()),
                        None => RichText::new("Reading…").color(gray()),
                    };
                    ui.add_sized([ui.available_width(), 150.0], egui::Label::new(text).wrap());
                }
            }
            analytics::more_tiles(ui, m, focus.map(|e| e.kind), currency);
            if let Some(d) = daily {
                ui.add_space(6.0);
                let title = match d.step {
                    insights::Step::Day => "Day by day",
                    insights::Step::Week => "Week by week",
                    insights::Step::Month => "Month by month",
                };
                egui::CollapsingHeader::new(title).id_salt("day_table").default_open(false).show(ui, |ui| analytics::day_table(ui, d, currency, lib));
            }
        });
    }

    /// The first frames: learn the screen's size. The window opens at 1480×900 points; on
    /// a screen where that does not fit (a laptop's) it is maximized, so nothing starts off
    /// the edge or under the taskbar. On a short screen the Log panel starts folded, unless
    /// the user opened or folded it before.
    fn fit_window(&mut self, ctx: &egui::Context) {
        let Some(tries) = self.fit_frames else { return };
        let (monitor, inner) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().inner_rect));
        let monitor = screen_override().or(monitor);
        let (Some(monitor), Some(inner)) = (monitor, inner) else {
            // Some systems never tell (Wayland): the window stays as it opened.
            self.fit_frames = (tries < 30).then_some(tries + 1);
            return;
        };
        self.fit_frames = None;
        self.screen = Some(monitor);
        // Room for the title bar and the taskbar (a Mac's menu bar and Dock).
        if inner.width() > monitor.x - 24.0 || inner.height() > monitor.y - 100.0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        if self.view.log_open.is_none() {
            self.bottom_open = monitor.y >= TALL_SCREEN;
        }
    }

    /// The Log / Results panel; `open` false: only its first line. True when the user
    /// asked to open or fold it.
    fn draw_bottom(&mut self, ui: &mut Ui, open: bool) -> bool {
        let mut fold = false;
        ui.horizontal(|ui| {
            let title = self.last_run.as_ref().map(|r| format!("Results: {}", r.title)).unwrap_or_else(|| "Results".into());
            for (tab, label) in [(0, "Log".to_string()), (1, title)] {
                // Folded, a tab opens the panel on itself.
                if ui.selectable_label(open && self.bottom_tab == tab, label).clicked() {
                    fold |= !open;
                    self.bottom_tab = tab;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (icon, tip) = if open { ("▾", "Fold to this line") } else { ("▴", "Open the log and results") };
                if theme::button(ui, None, icon, BtnKind::Quiet, true).on_hover_text(tip).clicked() {
                    fold = true;
                }
                if !self.status.is_empty() {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.separator();
                        ui.add(egui::Label::new(RichText::new(&self.status).color(gray())).truncate()).on_hover_text(&self.status);
                    });
                }
            });
        });
        if !open {
            return fold;
        }
        ui.separator();
        match self.bottom_tab {
            0 => {
                egui::ScrollArea::vertical().id_salt("log").stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                    for l in &self.log {
                        ui.label(RichText::new(l).monospace());
                    }
                });
            }
            _ => {
                let Some(run) = &self.last_run else {
                    ui.label(RichText::new("Run ✔ Check or ⬆ Push to see results here.").color(gray()));
                    return fold;
                };
                ui.label(RichText::new(run.report.summary()).strong());
                for n in &run.report.notes {
                    ui.label(RichText::new(n).color(gray()).small());
                }
                let acts = &mut self.acts;
                egui::ScrollArea::vertical().id_salt("results").auto_shrink([false; 2]).show(ui, |ui| {
                    for (op, outcome) in &run.report.results {
                        let c = match outcome {
                            Outcome::Done(_) => green(),
                            Outcome::Skipped(_) => gray(),
                            _ => red(),
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(outcome.label()).color(c));
                            if ui.link(op.title()).clicked() {
                                let id = match outcome {
                                    Outcome::Done(Some(n)) => n.clone(),
                                    _ => op.id.clone(),
                                };
                                acts.push(Act::Focus { id, row: None });
                            }
                        });
                    }
                });
            }
        }
        fold
    }

    fn draw_open_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_open;
        let busy = self.busy();
        let skin = self.skin.clone();
        theme::window(ctx, skin.as_ref(), "Accounts", &mut open, 760.0, |ui| {
            if !self.tabs.is_empty() {
                ui.checkbox(&mut self.open_in_new_tab, "Open in a new tab")
                    .on_hover_text("Otherwise the account replaces what the current tab shows");
                ui.separator();
            }
            ui.label(RichText::new("Downloaded on this computer").strong());
            if self.local_list.is_empty() {
                ui.label(RichText::new("Nothing yet.").color(gray()));
            }
            // The business names just read on Meta are fresher than a download's.
            let read_business: HashMap<&str, &str> = match &self.remote_accounts {
                Some(Ok(list)) => list.iter().filter(|a| !a.business.is_empty()).map(|a| (a.id.as_str(), a.business.as_str())).collect(),
                _ => HashMap::new(),
            };
            egui::Grid::new("local").num_columns(5).striped(true).show(ui, |ui| {
                if !self.local_list.is_empty() {
                    grid_head(ui, &["Account", "Business", "ID", "Downloaded"]);
                }
                for (_, a, pulled, n) in &self.local_list {
                    ui.label(RichText::new(&a.name).strong());
                    business_cell(ui, read_business.get(a.id.as_str()).copied().unwrap_or(&a.business));
                    ui.label(RichText::new(&a.id).color(gray()).monospace());
                    ui.label(
                        RichText::new(format!("{}{}", pulled.clone().unwrap_or_default(), if *n > 0 { format!(" · {n} pending") } else { String::new() }))
                            .color(if *n > 0 { amber() } else { gray() }),
                    );
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!busy, egui::Button::new("Open")).clicked() {
                            self.acts.push(Act::OpenAccount(a.id.clone(), self.open_in_new_tab));
                        }
                        let tabs = self.tabs.iter().filter(|t| t.view.account == a.id).count();
                        if tabs > 0 {
                            ui.label(RichText::new(format!("open in {tabs} tab{}", if tabs == 1 { "" } else { "s" })).color(gray()).small());
                        }
                    });
                    ui.end_row();
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Ad accounts on Meta").strong());
                // Kept once read: Meta is asked again only on "⟳ Reload".
                let (label, tip) = match &self.remote_accounts {
                    Some(Ok(_)) => ("⟳ Reload", "Read the list from Meta again (it is kept while the editor runs)"),
                    _ => ("Load list", "Read the ad accounts your token can access from Meta"),
                };
                if ui.add_enabled(!busy, egui::Button::new(label)).on_hover_text(tip).clicked() {
                    self.acts.push(Act::LoadAccounts);
                }
                if busy {
                    ui.add(egui::Spinner::new());
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.pull_archived, "Include archived");
                ui.label("Only campaign ids:");
                ui.add(TextEdit::singleline(&mut self.pull_campaigns).hint_text("optional, comma-separated").desired_width(260.0));
            });
            match &self.remote_accounts {
                None => {
                    ui.label(RichText::new("Click “Load list” to see the accounts your token can access.").color(gray()));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e).color(red()));
                }
                Some(Ok(list)) => {
                    ui.add(TextEdit::singleline(&mut self.account_filter).hint_text("🔍 filter: name, ID or business").desired_width(240.0));
                    let q = self.account_filter.to_lowercase();
                    let local: HashSet<&str> = self.local_list.iter().map(|(_, a, _, _)| a.id.as_str()).collect();
                    // No scroll box of its own: the window grows to show the whole list, up
                    // to the editor's height, and scrolls as one past that.
                    egui::Grid::new("remote_grid").num_columns(5).striped(true).show(ui, |ui| {
                        grid_head(ui, &["Account", "Business", "ID", "Currency · status"]);
                        let found = |a: &&AdAccountInfo| {
                            q.is_empty() || a.name.to_lowercase().contains(&q) || a.id.contains(&q) || a.business.to_lowercase().contains(&q)
                        };
                        for a in list.iter().filter(found) {
                            ui.label(&a.name);
                            business_cell(ui, &a.business);
                            ui.label(RichText::new(&a.id).color(gray()).monospace());
                            ui.label(RichText::new(format!("{} · {}", a.currency, a.status_label())).color(if a.status == 1 { gray() } else { amber() }));
                            // One name for one action: the toolbar's ⬇ Download, for this account.
                            let tip = if local.contains(a.id.as_str()) {
                                "Get the latest from Meta and open it. Your local changes are kept."
                            } else {
                                "Download it to this computer and open it"
                            };
                            if ui.add_enabled(!busy, egui::Button::new("⬇ Download")).on_hover_text(tip).clicked() {
                                self.acts.push(Act::Download(a.id.clone(), self.open_in_new_tab));
                            }
                            ui.end_row();
                        }
                    });
                }
            }
        });
        self.show_open = open && self.show_open;
    }

    fn draw_settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_settings;
        let mut save = false;
        let mut retheme = false;
        if self.cache_size.is_none() {
            self.cache_size = Some(Thumbs::disk_usage());
        }
        let secret_name = self.settings.effective_secret_name();
        let store = crate::keychain::STORE_NAME;
        let skin = self.skin.clone();
        theme::window(ctx, skin.as_ref(), "⚙ Settings", &mut open, 660.0, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                // ------------------------------------------------------------ account
                ui.heading("Meta account and access token");
                if self.settings.logged_out {
                    ui.label(RichText::new("Logged out: the editor is not using any access token.").color(amber()));
                    ui.horizontal(|ui| {
                        if ui.button("Log in with the stored token").clicked() {
                            self.settings.logged_out = false;
                            save = true;
                            self.thumbs.reset_token();
                            self.start_token_check(ctx, None);
                        }
                    });
                } else {
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!self.token_busy, egui::Button::new("Test token")).on_hover_text("Ask Meta who this token belongs to, its permissions and expiry").clicked() {
                            self.start_token_check(ctx, None);
                        }
                        if ui.button("Log out").on_hover_text("Stop using the token in this editor (it stays stored for your other tools)").clicked() {
                            self.log_out();
                        }
                        if self.token_busy {
                            ui.add(egui::Spinner::new());
                        }
                    });
                }
                match &self.token_check {
                    None if !self.token_busy => {
                        ui.label(RichText::new("Click “Test token” to see the account, permissions and expiry.").color(gray()).small());
                    }
                    None => {}
                    Some(Err(e)) => {
                        ui.label(RichText::new(e).color(red()));
                    }
                    Some(Ok((info, source, masked))) => {
                        egui::Grid::new("token_info").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                            ui.label("Status");
                            ui.label(if info.valid { RichText::new("✔ valid").color(green()) } else { RichText::new("✖ invalid or expired").color(red()) });
                            ui.end_row();
                            ui.label("Facebook user");
                            ui.label(format!("{} ({})", info.user_name, info.user_id));
                            ui.end_row();
                            if !info.app_name.is_empty() {
                                ui.label("App");
                                ui.label(&info.app_name);
                                ui.end_row();
                            }
                            ui.label("Token");
                            ui.label(format!("{masked} · from {source}"));
                            ui.end_row();
                            ui.label("Expires");
                            ui.label(expiry_text(info.expires_at));
                            ui.end_row();
                            if info.data_access_expires_at.is_some() {
                                ui.label("Data access until");
                                ui.label(expiry_text(info.data_access_expires_at));
                                ui.end_row();
                            }
                            ui.label("Permissions");
                            ui.add(egui::Label::new(RichText::new(info.scopes.join(", ")).small()).wrap());
                            ui.end_row();
                        });
                        let missing = info.missing_scopes();
                        if !missing.is_empty() {
                            ui.label(RichText::new(format!("Missing {}: downloads or uploads will fail.", missing.join(", "))).color(red()));
                        }
                    }
                }
                ui.add_space(6.0);
                ui.label(RichText::new("Use a different access token").strong());
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Log in with Facebook").on_hover_text("Opens Facebook in your browser; the new token comes back to the editor by itself").clicked() {
                        // The welcome window shows how the login is going.
                        self.show_welcome = true;
                        self.welcome_switch = true;
                        self.start_login(ctx);
                    }
                    ui.label(RichText::new("or get one on the").color(gray()).small());
                    ui.hyperlink_to(RichText::new("token page").small(), crate::login::token_page_url(&self.settings));
                    ui.label(RichText::new("and paste it here:").color(gray()).small());
                });
                ui.horizontal(|ui| {
                    ui.add(TextEdit::singleline(&mut self.token_input).password(true).hint_text("paste the token (EAA…)").desired_width(300.0));
                    let has = self.token_input.trim().len() >= 20;
                    if ui.add_enabled(has && !self.token_busy, egui::Button::new("Save")).on_hover_text(format!("Store it in {store} and use it")).clicked() {
                        self.token_busy = true;
                        let t = self.token_input.trim().to_string();
                        let tx = self.aux_tx.clone();
                        let ctx2 = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(AuxMsg::TokenSaved(token::store_token(&t).map_err(|e| format!("{e:#}"))));
                            ctx2.request_repaint();
                        });
                    }
                    if ui.add_enabled(has && !self.token_busy, egui::Button::new("Use for this session")).on_hover_text("Use it until the editor closes, without storing it").clicked() {
                        let t = self.token_input.trim().to_string();
                        self.token_input.clear();
                        self.start_token_check(ctx, Some(t));
                    }
                });
                ui.label(
                    RichText::new(format!(
                        "Saved as “{secret_name}” in {store}. Scripts and tools that read that entry get the new token too."
                    ))
                    .small()
                    .color(gray()),
                );
                egui::CollapsingHeader::new("Where the token is read from").id_salt("token_src").show(ui, |ui| {
                    egui::Grid::new("token_src_grid").num_columns(2).show(ui, |ui| {
                        ui.label("Environment variable (checked first)");
                        save |= ui.text_edit_singleline(&mut self.settings.token_env).changed();
                        ui.end_row();
                        ui.label(format!("Name in {}", crate::keychain::STORE_SHORT));
                        save |= ui.text_edit_singleline(&mut self.settings.secret_name).changed();
                        ui.end_row();
                    });
                    ui.add_space(4.0);
                    if !self.confirm_delete_token {
                        if ui.button(RichText::new("Delete the stored token…").color(red())).clicked() {
                            self.confirm_delete_token = true;
                        }
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "This deletes “{secret_name}” from {store}. Every script and tool that reads it stops working until a new token is stored."
                            ))
                            .color(red()),
                        );
                        ui.horizontal(|ui| {
                            if ui.button(RichText::new("Yes, delete it").color(red())).clicked() {
                                self.confirm_delete_token = false;
                                self.token_busy = true;
                                let tx = self.aux_tx.clone();
                                let ctx2 = ctx.clone();
                                std::thread::spawn(move || {
                                    let _ = tx.send(AuxMsg::TokenDeleted(token::delete_stored_token().map_err(|e| format!("{e:#}"))));
                                    ctx2.request_repaint();
                                });
                            }
                            if ui.button("Cancel").clicked() {
                                self.confirm_delete_token = false;
                            }
                        });
                    }
                });
                egui::CollapsingHeader::new("Log in with Facebook").id_salt("login_app").show(ui, |ui| {
                    ui.label(
                        RichText::new(
                            "By default the editor logs in through its own Meta app, Offline Ads Editor. To use your own Meta app instead, enter its App ID and store its secret here: the editor then makes 60-day tokens itself, without the login server. Add the return address to your app's valid OAuth redirect URIs.",
                        )
                        .small()
                        .color(gray()),
                    );
                    let server_hint = crate::login::login_server(&self.settings);
                    egui::Grid::new("login_grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                        ui.label("Your app's ID");
                        save |= ui.add(TextEdit::singleline(&mut self.settings.login_app_id).hint_text("empty = Offline Ads Editor")).changed();
                        ui.end_row();
                        ui.label("Login configuration ID");
                        save |= ui.add(TextEdit::singleline(&mut self.settings.login_config_id).hint_text("business apps only")).changed();
                        ui.end_row();
                        ui.label("Return address");
                        save |= ui.add(TextEdit::singleline(&mut self.settings.login_redirect).hint_text(format!("{server_hint}/callback"))).changed();
                        ui.end_row();
                        ui.label("Login server");
                        save |= ui.add(TextEdit::singleline(&mut self.settings.login_server).hint_text(crate::login::LOGIN_SERVER)).changed();
                        ui.end_row();
                        ui.label("App secret stored as");
                        save |= ui.text_edit_singleline(&mut self.settings.own_app_secret_name).changed();
                        ui.end_row();
                    });
                    ui.horizontal(|ui| {
                        ui.add(TextEdit::singleline(&mut self.app_secret_input).password(true).hint_text("your app's secret").desired_width(240.0));
                        let has = self.app_secret_input.trim().len() >= 8;
                        if ui
                            .add_enabled(has, egui::Button::new("Save app secret"))
                            .on_hover_text(format!("Store it in {store} under the name above"))
                            .clicked()
                        {
                            let name = self.settings.own_app_secret_name.trim().to_string();
                            let value = std::mem::take(&mut self.app_secret_input);
                            let tx = self.aux_tx.clone();
                            let ctx2 = ctx.clone();
                            std::thread::spawn(move || {
                                let msg = match token::store_secret(&name, &value) {
                                    Ok(()) => format!("App secret saved in {store} as \u{201c}{name}\u{201d}"),
                                    Err(e) => format!("{e:#}"),
                                };
                                let _ = tx.send(AuxMsg::Status(msg));
                                ctx2.request_repaint();
                            });
                        }
                    });
                });

                // ------------------------------------------------------------ sync
                ui.separator();
                ui.heading("Download and upload");
                egui::Grid::new("sync_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                    ui.label("Graph API version");
                    if ui.add(TextEdit::singleline(&mut self.settings.api_version).desired_width(80.0)).changed() {
                        save = true;
                        self.graph = None;
                    }
                    ui.end_row();
                    ui.label("Include archived when downloading");
                    if ui.checkbox(&mut self.settings.include_archived, "").changed() {
                        self.pull_archived = self.settings.include_archived;
                        save = true;
                    }
                    ui.end_row();
                    ui.label("Pause between writes (ms)");
                    save |= ui
                        .add(egui::DragValue::new(&mut self.settings.push_delay_ms).range(0..=5000).speed(50))
                        .on_hover_text("Meta locks an account for 15-30 minutes when it writes too fast")
                        .changed();
                    ui.end_row();
                });

                // ------------------------------------------------------------ look
                ui.separator();
                ui.heading("Appearance");
                ui.horizontal_wrapped(|ui| {
                    ui.label("Theme");
                    for t in Theme::ALL {
                        if ui.radio_value(&mut self.settings.theme, t, t.label()).changed() {
                            retheme = true;
                            // Aero looks right only with the system's own font (Windows 7's
                            // Segoe UI on Windows).
                            if t == Theme::FrutigerAero && theme::system_font_name().is_some() {
                                self.settings.system_font = true;
                            }
                        }
                    }
                });
                let font_name = theme::system_font_name();
                let font_label = match (&font_name, cfg!(windows)) {
                    (Some(name), true) => format!("Windows font ({name})"),
                    (Some(name), false) => format!("System font ({name})"),
                    (None, _) => "System font (none found on this computer)".to_string(),
                };
                ui.add_enabled_ui(font_name.is_some(), |ui| {
                    retheme |= ui.checkbox(&mut self.settings.system_font, font_label).changed();
                });
                ui.horizontal(|ui| {
                    ui.label("Zoom");
                    let r = ui.add(egui::Slider::new(&mut self.settings.zoom, 0.7..=1.6).step_by(0.05).custom_formatter(|v, _| format!("{:.0}%", v * 100.0)));
                    if r.changed() {
                        ctx.set_zoom_factor(self.settings.zoom);
                    }
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        save = true;
                    }
                    if ui.small_button("Reset").clicked() {
                        self.settings.zoom = 1.0;
                        ctx.set_zoom_factor(1.0);
                        save = true;
                    }
                });

                // ------------------------------------------------------------ data
                ui.separator();
                ui.heading("Data on this computer");
                let dir = model::data_dir();
                ui.horizontal_wrapped(|ui| {
                    ui.label("Folder");
                    ui.label(RichText::new(dir.display().to_string()).monospace().small());
                    if ui.small_button("Open").clicked() {
                        let _ = crate::desktop::open_folder(&dir);
                    }
                });
                ui.label(RichText::new("Set MAE_DATA_DIR to keep the data somewhere else.").small().color(gray()));
                ui.horizontal(|ui| {
                    let mb = self.cache_size.unwrap_or(0) as f64 / 1_048_576.0;
                    ui.label(format!("Preview image cache: {mb:.1} MB"));
                    if ui.small_button("Clear").clicked() {
                        match Thumbs::clear_disk_cache() {
                            Ok(()) => self.status = "Image cache cleared".into(),
                            Err(e) => self.status = format!("Could not clear the image cache: {e}"),
                        }
                        self.cache_size = None;
                    }
                });
                let count = *self.workspace_count.get_or_insert_with(|| model::list_workspaces().len());
                ui.label(format!("Downloaded accounts: {count}"));
                ui.add_space(6.0);
                ui.label(RichText::new(concat!("Meta Ads Offline Editor ", env!("CARGO_PKG_VERSION"))).small().color(gray()));
            });
        });
        if save || retheme {
            self.save_settings();
        }
        if retheme {
            self.apply_theme(ctx);
        }
        self.show_settings = open && self.show_settings;
    }

    /// Open a tool, or bring its window to the front when it is already open.
    fn open_tool(&mut self, ctx: &egui::Context, tool: Tool) {
        let open = match tool {
            Tool::Events => &mut self.show_events,
            Tool::Audiences => &mut self.show_audiences,
        };
        if *open {
            ctx.send_viewport_cmd_to(tool.viewport(), egui::ViewportCommand::Focus);
        }
        *open = true;
    }

    /// Draw a tool in its own window. False once the user closed that window.
    fn tool_window(&mut self, ctx: &egui::Context, tool: Tool) -> bool {
        let account = self.ws.as_ref().map(|w| format!(" — {}", w.account.name)).unwrap_or_default();
        // Not bigger than the screen (a laptop's).
        let [w, h] = tool.size();
        let size = self.screen.map_or([w, h], |s| [w.min(s.x - 40.0), h.min(s.y - 100.0)]);
        let builder = window_with_icon()
            .with_title(format!("{}{account} — Meta Ads Offline Editor", tool.title()))
            .with_app_id(APP_ID)
            .with_inner_size(size)
            .with_min_inner_size([640.0f32.min(size[0]), 400.0f32.min(size[1])]);
        let skin = self.skin.clone();
        ctx.show_viewport_immediate(tool.viewport(), builder, |ui, class| {
            let draw = |app: &mut Self, ui: &mut Ui| match tool {
                Tool::Events => app.events_contents(ui),
                Tool::Audiences => app.audiences_contents(ui),
            };
            if class == egui::ViewportClass::EmbeddedWindow {
                // No multi-window support: egui already put us in a window inside the editor.
                draw(self, ui);
                return true;
            }
            let style = ui.style().clone();
            let frame = match &skin {
                Some(sk) => {
                    sk.paint_backdrop(ui.ctx());
                    sk.tool_frame(&style)
                }
                None => egui::Frame::central_panel(&style),
            };
            egui::CentralPanel::default_margins().frame(frame).show(ui, |ui| draw(self, ui));
            !ui.ctx().input(|i| i.viewport().close_requested())
        })
    }

    fn events_contents(&mut self, ui: &mut Ui) {
        let busy = self.lib_busy.clone();
        {
            let Some(ws) = &self.ws else {
                ui.label("Open an account first.");
                return;
            };
            let lib = &ws.library;
            let st = &mut self.events_ui;
            let acts = &mut self.acts;
            ui.horizontal(|ui| {
                for (i, label) in [(0, format!("Datasets (pixels) · {}", lib.pixels.len())), (1, format!("Custom conversions · {}", lib.conversions.len()))] {
                    if theme::tab(ui, &label, st.tab == i).clicked() {
                        st.tab = i;
                    }
                }
                ui.separator();
                library_status(ui, lib, &busy, acts);
            });
            ui.separator();
            let h = ui.available_height();
            match st.tab {
                0 => events_pixels(ui, ws, st, acts, h),
                _ => events_conversions(ui, ws, st, acts, h, busy.is_some()),
            }
        }
    }

    fn audiences_contents(&mut self, ui: &mut Ui) {
        let busy = self.lib_busy.clone();
        {
            let Some(ws) = &self.ws else {
                ui.label("Open an account first.");
                return;
            };
            let lib = &ws.library;
            let st = &mut self.audiences_ui;
            let acts = &mut self.acts;
            let selected_adsets = view::ParentFilter::of(ws, &self.selected).adsets.len();
            ui.horizontal_wrapped(|ui| {
                ui.add(TextEdit::singleline(&mut st.search).hint_text("🔍 name or id").desired_width(200.0));
                egui::ComboBox::from_id_salt("aud_type")
                    .selected_text(if st.filter.is_empty() { "All types".to_string() } else { st.filter.clone() })
                    .show_ui(ui, |ui| {
                        for t in ["", "Website", "Customer list", "Lookalike", "Engagement", "Instagram", "Video", "Saved", "Other"] {
                            ui.selectable_value(&mut st.filter, t.to_string(), if t.is_empty() { "All types" } else { t });
                        }
                    });
                ui.add_enabled_ui(busy.is_none(), |ui| {
                    ui.menu_button("➕ New audience", |ui| {
                        let country = if ws.account.currency == "BRL" { "BR" } else { "US" };
                        if ui.button("Website visitors (pixel)").clicked() {
                            let pixel = lib.pixels.first().map(|p| text(p, "id")).unwrap_or_default();
                            st.new = Some(NewAudience::Website {
                                name: String::new(),
                                pixel,
                                who: 0,
                                event: "Purchase".into(),
                                url: String::new(),
                                days: 30,
                                prefill: true,
                            });
                            ui.close();
                        }
                        if ui.button("Lookalike").clicked() {
                            st.new = Some(NewAudience::Lookalike {
                                name: String::new(),
                                origin: st.selected.clone().unwrap_or_default(),
                                country: country.into(),
                                percent: 1,
                            });
                            ui.close();
                        }
                        if ui.button("Customer list (CSV)").clicked() {
                            st.new = Some(NewAudience::CustomerList { name: String::new(), description: String::new(), file: None, preview: None });
                            ui.close();
                        }
                    });
                });
                ui.separator();
                library_status(ui, lib, &busy, acts);
            });
            ui.separator();
            let usage = library::audience_usage(ws);
            let q = st.search.trim().to_lowercase();
            let mut rows: Vec<&crate::model::Obj> = lib
                .audiences
                .iter()
                .chain(lib.saved_audiences.iter())
                .filter(|a| st.filter.is_empty() || library::audience_type(a) == st.filter)
                .filter(|a| q.is_empty() || text(a, "name").to_lowercase().contains(&q) || text(a, "id").contains(&q))
                .collect();
            // Meta's order (newest first) unless a column header was clicked.
            if let Some((col, desc)) = st.sort {
                let used = |a: &crate::model::Obj| usage.get(&text(a, "id")).map(|u| u.included.len() + u.excluded.len()).unwrap_or(0);
                match col {
                    0 => rows.sort_by_cached_key(|a| text(a, "name").to_lowercase()),
                    1 => rows.sort_by_key(|a| library::audience_type(a)),
                    2 => rows.sort_by_key(|a| library::audience_size_key(a)),
                    3 => rows.sort_by_cached_key(|a| library::audience_status(a).0),
                    _ => rows.sort_by_key(|a| used(a)),
                }
                if desc {
                    rows.reverse();
                }
            }
            let h = ui.available_height();
            ui.horizontal_top(|ui| {
                let list_w = (ui.available_width() - 420.0).max(360.0);
                ui.vertical(|ui| {
                    ui.set_width(list_w);
                    ui.set_height(h);
                    audiences_table(ui, &rows, &usage, st, h);
                });
                ui.separator();
                ui.vertical(|ui| {
                    egui::ScrollArea::vertical().id_salt("aud_detail").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                        if st.new.is_some() {
                            audience_form(ui, ws, st, acts, busy.is_some());
                        } else if let Some(a) = st.selected.as_ref().and_then(|id| lib.audience_full(id)) {
                            let id = text(&a, "id");
                            if lib.needs_details(&a) && !st.loading.contains(&id) && st.requested.insert(id.clone()) {
                                acts.push(Act::AudienceDetails(id));
                            }
                            audience_details(ui, ws, &a, &usage, selected_adsets, st, acts, busy.is_some());
                        } else {
                            ui.label(RichText::new("Select an audience to see it, use it in ad sets, rename or delete it.").color(gray()));
                        }
                    });
                });
            });
        }
    }

    /// What a push from the upload window sends: None when nothing is unticked (all of
    /// it), else the ticked items.
    fn push_chosen(&mut self) -> Option<HashSet<String>> {
        if self.push_skip.is_empty() {
            return None;
        }
        self.refresh_push_preview();
        Some(self.push_preview.as_ref().map(|p| push::chosen(&p.tree, &self.push_skip, push::Tick::Push)).unwrap_or_default())
    }

    /// Makes the upload window's plan again after any change (here or by another program)
    /// or on another account's tab. Unticked items stay unticked.
    fn refresh_push_preview(&mut self) {
        if let Some(ws) = &self.ws
            && self.push_preview.as_ref().is_none_or(|p| !p.current(ws, self.rev))
        {
            let preview = PushPreview::new(ws, self.rev);
            push::prune(&preview.tree, &mut self.push_skip);
            self.push_preview = Some(preview);
        }
    }

    fn draw_push_window(&mut self, ctx: &egui::Context) {
        self.refresh_push_preview();
        let mut open = self.show_push;
        let Some(preview) = &self.push_preview else { return };
        let ws_name = self.ws.as_ref().map(|w| format!("{} ({})", w.account.name, w.account.id)).unwrap_or_default();
        let skin = self.skin.clone();
        let skip = &mut self.push_skip;
        let mut check: Option<Option<HashSet<String>>> = None;
        let mut start = false;
        let mut cancel = false;
        theme::window(ctx, skin.as_ref(), "Upload changes to Meta", &mut open, 820.0, |ui| {
            let ([create, update, delete], total) = push::counts(&preview.tree, &preview.ops, skip, push::Tick::Push);
            let on = create + update + delete;
            let mut what = Vec::new();
            for (n, verb) in [(create, "to create"), (update, "to update"), (delete, "to delete")] {
                if n > 0 {
                    what.push(format!("{n} {verb}"));
                }
            }
            let picked = if on == total {
                format!("{total} change{}", if total == 1 { "" } else { "s" })
            } else {
                format!("{on} of {total} changes selected")
            };
            let what = if what.is_empty() { String::new() } else { format!(" · {}", what.join(", ")) };
            ui.label(RichText::new(format!("{ws_name}: {picked}{what}")).strong());
            for n in &preview.notes {
                ui.label(RichText::new(n).color(amber()).small());
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("Untick what should wait for a later push; it stays pending.").color(gray()).small());
                if ui.small_button("Select all").clicked() {
                    skip.clear();
                }
                if ui.small_button("Select none").clicked() {
                    skip.extend(preview.tree.iter().flat_map(|n| n.branch.iter().cloned()));
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().id_salt("push_ops").max_height(tree_height(ctx)).auto_shrink([false, true]).show(ui, |ui| {
                if preview.tree.is_empty() {
                    ui.label(RichText::new("No changes to push.").color(gray()));
                }
                // Many changes: the branches start closed.
                push::show(ui, &preview.ws, &preview.ops, &preview.tree, skip, total <= 40, push::Tick::Push);
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.push_force, "Overwrite even if changed on Meta since download");
                ui.label("Pause between writes (ms):");
                if ui.add(egui::DragValue::new(&mut self.settings.push_delay_ms).range(0..=5000).speed(50)).changed() {
                    let _ = self.settings.save();
                }
            });
            ui.horizontal(|ui| {
                let partial = on < total;
                let check_label = if partial { "✔ Check the selected first (validate only)" } else { "✔ Check first (validate only)" };
                if ui.add_enabled(on > 0, egui::Button::new(check_label)).clicked() {
                    check = Some(partial.then(|| push::chosen(&preview.tree, skip, push::Tick::Push)));
                }
                let label = if partial {
                    format!("⬆ Push {on} of {total} changes now")
                } else {
                    format!("⬆ Push {total} change{} now", if total == 1 { "" } else { "s" })
                };
                if ui.add_enabled(on > 0, egui::Button::new(RichText::new(label).strong()).fill(blue().gamma_multiply(0.6))).clicked() {
                    start = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if let Some(only) = check {
            self.acts.push(Act::Check { only });
            self.show_push = false;
        }
        if start {
            self.acts.push(Act::Push);
        }
        if cancel {
            self.show_push = false;
        }
        self.show_push = open && self.show_push;
    }

    /// Push ▾: check the changes with Meta, or discard a group of them. Discarding opens
    /// the discard window with that group ticked, so nothing goes before you see it.
    fn draw_push_menu(&mut self, ui: &mut Ui) {
        let check_keys = keys::shortcut(Cmd::Check).map(|s| ui.ctx().format_shortcut(&s)).unwrap_or_default();
        if ui
            .add(egui::Button::new("✔ Check changes (validate only)").shortcut_text(check_keys))
            .on_hover_text("Meta validates every change and applies nothing")
            .clicked()
        {
            self.acts.push(Act::Check { only: None });
            ui.close();
        }
        ui.separator();
        ui.add(egui::Label::new(RichText::new("Discard changes").color(gray())).selectable(false));
        self.refresh_discard_preview();
        let Some(p) = &self.discard_preview else { return };
        for (name, kinds) in DISCARD_GROUPS {
            let n = push::of_kinds(&p.tree, &p.ops, kinds).len();
            if ui.add_enabled(n > 0, egui::Button::new(format!("↺ {name} ({n})…"))).clicked() {
                self.acts.push(Act::OpenDiscard(kinds));
                ui.close();
            }
        }
    }

    /// Makes the discard window's plan again after any change (here or by another
    /// program) or on another account's tab. Ticked rows stay ticked while they have
    /// changes.
    fn refresh_discard_preview(&mut self) {
        if let Some(ws) = &self.ws
            && self.discard_preview.as_ref().is_none_or(|p| !p.current(ws, self.rev))
        {
            let preview = PushPreview::plain(ws, self.rev);
            push::prune(&preview.tree, &mut self.discard_pick);
            self.discard_preview = Some(preview);
        }
    }

    /// The changes as the upload window's tree, where a ticked box is thrown away. The
    /// boxes on top tick a whole group: every change, or one level's.
    fn draw_discard_window(&mut self, ctx: &egui::Context) {
        self.refresh_discard_preview();
        let Some(preview) = self.discard_preview.as_ref().filter(|_| self.ws.is_some()) else {
            self.show_discard = false;
            return;
        };
        let mut open = self.show_discard;
        let ws_name = self.ws.as_ref().map(|w| format!("{} ({})", w.account.name, w.account.id)).unwrap_or_default();
        let skin = self.skin.clone();
        let busy = self.busy();
        let undo = keys::key_text(Cmd::Undo);
        let pick = &mut self.discard_pick;
        let tick = push::Tick::Discard;
        let mut go = false;
        let mut cancel = false;
        theme::window(ctx, skin.as_ref(), "Discard changes", &mut open, 820.0, |ui| {
            let ([create, update, delete], total) = push::counts(&preview.tree, &preview.ops, pick, tick);
            let on = create + update + delete;
            let changes = |n: usize| format!("{n} change{}", if n == 1 { "" } else { "s" });
            let picked = if on == total { changes(total) } else { format!("{on} of {}", changes(total)) };
            ui.label(RichText::new(format!("{ws_name}: {picked} ticked")).strong());
            ui.horizontal_wrapped(|ui| {
                ui.label("Tick what to discard:");
                for (name, kinds) in DISCARD_GROUPS {
                    let ids = push::of_kinds(&preview.tree, &preview.ops, kinds);
                    if ids.is_empty() {
                        continue;
                    }
                    let n = ids.iter().filter(|id| pick.contains(*id)).count();
                    let mut all = n == ids.len();
                    let r = ui.add(egui::Checkbox::new(&mut all, format!("{name} ({})", ids.len())).indeterminate(n > 0 && n < ids.len()));
                    if r.changed() {
                        tick.set(&preview.ops, pick, &ids, all);
                    }
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().id_salt("discard_ops").max_height(tree_height(ctx)).auto_shrink([false, true]).show(ui, |ui| {
                if preview.tree.is_empty() {
                    ui.label(RichText::new("No changes to discard.").color(gray()));
                }
                // Many changes: the branches start closed.
                push::show(ui, &preview.ws, &preview.ops, &preview.tree, pick, total <= 40, tick);
            });
            ui.separator();
            ui.label(
                RichText::new(format!(
                    "A discarded change goes back to what the item has on Meta, and an item never pushed is removed. {undo} brings them back."
                ))
                .color(gray())
                .small(),
            );
            ui.horizontal(|ui| {
                let label = if on == total && total > 1 { format!("↺ Discard all {total} changes") } else { format!("↺ Discard {}", changes(on)) };
                if theme::button(ui, skin.as_ref(), &label, BtnKind::Danger, on > 0 && !busy).clicked() {
                    go = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if go {
            let ids: Vec<String> = push::chosen(&preview.tree, pick, tick).into_iter().collect();
            let (_, total) = push::counts(&preview.tree, &preview.ops, pick, tick);
            let all = ids.len() == total;
            self.acts.push(Act::Discard { ids, all });
        }
        if cancel {
            self.show_discard = false;
        }
        self.show_discard = open && self.show_discard;
    }
}

impl EditorApp {
    /// Import from text / Make multiple changes: rows pasted (Ctrl+V or 📋 Paste) are
    /// shown before they come in. The text is never put in a text box: a few thousand
    /// rows would make one slow to draw.
    fn draw_paste_import(&mut self, ctx: &egui::Context) {
        let skin = self.skin.clone();
        let level = self.level;
        let mut open = true;
        let mut import: Option<(Kind, String)> = None;
        let mut cancel = false;
        let p = &mut self.paste_import;
        let title = p.title;
        theme::window(ctx, skin.as_ref(), title, &mut open, 660.0, |ui| {
            ui.label(format!(
                "Copy rows in a spreadsheet (or in this editor, with {}), then paste them here with {}.",
                keys::key_text(Cmd::Copy),
                keys::key_text(Cmd::Paste)
            ));
            ui.label(
                RichText::new(format!(
                    "The first line names the columns, as File → Export to CSV writes them. A row with an id changes that item, a row \
                     without an id creates one, and an empty cell leaves that field as it is. {} undoes the import.",
                    keys::key_text(Cmd::Undo)
                ))
                .color(gray())
                .small(),
            );
            ui.horizontal(|ui| {
                if ui.button("📋 Paste").on_hover_text(keys::key_text(Cmd::Paste)).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                }
                if p.table.is_some() && ui.button("Clear").clicked() {
                    p.set_text(String::new());
                    p.error = None;
                }
            });
            ui.separator();
            match &p.table {
                None => {
                    ui.label(RichText::new("Nothing pasted yet.").color(gray()));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(format!("These rows cannot be read: {e}")).color(red()));
                }
                Some(Ok((headers, rows, n))) => {
                    let has_id = headers.iter().any(|h| h == "id");
                    ui.label(format!("{n} row{} · {} column{}", if *n == 1 { "" } else { "s" }, headers.len(), if headers.len() == 1 { "" } else { "s" }));
                    if !has_id {
                        ui.label(RichText::new("No “id” column: the first line must name the columns, as in File → Export to CSV.").color(red()));
                    }
                    egui::ScrollArea::both().id_salt("paste_preview").max_height(190.0).auto_shrink([false, true]).show(ui, |ui| {
                        egui::Grid::new("paste_preview_grid").striped(true).show(ui, |ui| {
                            const COLS: usize = 8;
                            for h in headers.iter().take(COLS) {
                                ui.strong(h);
                            }
                            if headers.len() > COLS {
                                ui.label("…");
                            }
                            ui.end_row();
                            for r in rows {
                                for c in r.iter().take(COLS) {
                                    ui.label(model::truncate(c, 28));
                                }
                                ui.end_row();
                            }
                            if *n > rows.len() {
                                ui.label(RichText::new(format!("… {} more", n - rows.len())).color(gray()));
                                ui.end_row();
                            }
                        });
                    });
                    ui.horizontal(|ui| match p.found {
                        Some(k) => {
                            ui.label(format!("The rows are {} (from the column names).", k.plural().to_lowercase()));
                        }
                        None => {
                            ui.label("The rows are");
                            let mut k = p.kind.unwrap_or(level);
                            for l in LEVELS {
                                if ui.radio_value(&mut k, l, l.plural()).changed() {
                                    p.kind = Some(k);
                                }
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        let label = format!("Import {n} row{}", if *n == 1 { "" } else { "s" });
                        if ui.add_enabled(has_id && *n > 0, egui::Button::new(label)).clicked() {
                            import = Some((p.found.or(p.kind).unwrap_or(level), p.text.clone()));
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                }
            }
            if let Some(e) = &p.error {
                ui.label(RichText::new(e).color(red()));
            }
        });
        if let Some((kind, text)) = import {
            self.acts.push(Act::ImportText { kind, text });
        }
        let escape = !ctx.text_edit_focused() && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if !open || cancel || escape {
            self.paste_import = PasteImport::default();
        }
    }

    /// Help → Keyboard shortcuts (F1), from the table in keys.rs.
    fn draw_keys_window(&mut self, ctx: &egui::Context) {
        let skin = self.skin.clone();
        let mut open = true;
        theme::window(ctx, skin.as_ref(), "Keyboard shortcuts", &mut open, 660.0, |ui| {
            ui.label(
                RichText::new(
                    if cfg!(target_os = "macos") {
                        "While you type in a box, Cmd+A, Cmd+Z, Cmd+C/X/V, Delete and the arrows work on the text. \
                         The Control key (⌃) takes the few shortcuts a Mac keeps Cmd for: ⌃Tab, ⌃H."
                    } else {
                        "Ctrl is Cmd on a Mac. While you type in a box, Ctrl+A, Ctrl+Z, Ctrl+C/X/V, Delete and the arrows \
                         work on the text."
                    },
                )
                .color(gray())
                .small(),
            );
            egui::ScrollArea::vertical().id_salt("keys_list").auto_shrink([false, true]).show(ui, |ui| {
                let line = |ui: &mut Ui, keys: &str, what: &str| {
                    ui.label(RichText::new(keys).monospace());
                    ui.label(what);
                    ui.end_row();
                };
                for section in keys::Section::ALL {
                    ui.add_space(6.0);
                    ui.label(RichText::new(section.title()).strong());
                    egui::Grid::new(("keys", section.title())).num_columns(2).striped(true).spacing([18.0, 4.0]).min_col_width(200.0).show(ui, |ui| {
                        for (k, what) in keys::lines(section, |s| ctx.format_shortcut(s)) {
                            line(ui, &k, what);
                        }
                    });
                }
                ui.add_space(6.0);
                ui.label(RichText::new("Mouse").strong());
                egui::Grid::new("keys_mouse").num_columns(2).striped(true).spacing([18.0, 4.0]).min_col_width(200.0).show(ui, |ui| {
                    line(ui, &format!("{}+click, Shift+click", keys::CLICK_MOD), "Select several rows; in the tree, add or remove a campaign or ad set");
                    line(ui, "Middle-click a tab", "Close it");
                    line(ui, &format!("{}+click a favorite", keys::CLICK_MOD), "Open it in a new tab");
                    line(ui, "Right-click a tab or favorite", "Rename, duplicate, move, close…");
                });
            });
        });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_keys = false;
        }
    }
}

impl eframe::App for EditorApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let frame_start = Instant::now();
        self.perf_parts.clear();
        let ctx = ui.ctx().clone();
        theme::update_palette(&ctx, self.settings.theme);
        self.poll_job();
        self.thumbs.poll(&ctx);
        self.keep_learned_images();
        self.poll_aux(&ctx);
        self.poll_bridge(&ctx);
        self.poll_login(&ctx);
        if !self.startup_token_checked {
            // Once per run: learn when the token ends, for the "login ends soon" button
            // (that does not change for a token: yesterday's check of it stands).
            self.startup_token_checked = true;
            if !self.settings.logged_out && !self.token_busy && self.token_check.is_none() {
                self.check_token(&ctx, None, true);
            }
        }
        self.ensure_numbers(&ctx, false);
        self.fit_window(&ctx);
        self.part("messages", frame_start);

        self.handle_keys(&ctx);

        let skin = self.skin.clone();
        if let Some(sk) = &skin {
            sk.paint_backdrop(&ctx);
        }
        let style = ui.style().clone();
        let framed = |p: egui::Panel, kind: PanelKind| match &skin {
            Some(sk) => p.frame(sk.panel_frame(&style, kind)),
            None => p,
        };
        let bar_rect = |ui: &Ui| egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), ui.min_rect().y_range()).expand2(egui::vec2(8.0, 4.0));
        framed(egui::Panel::top("menu"), PanelKind::Bar).show(ui, |ui| {
            let t = Instant::now();
            let bg = ui.painter().add(egui::Shape::Noop);
            self.draw_menu(ui);
            self.part("menu", t);
            if let Some(sk) = &skin {
                ui.painter().set(bg, sk.bar_shape(bar_rect(ui)));
            }
        });
        framed(egui::Panel::top("tabs"), PanelKind::Bar).show(ui, |ui| {
            let bg = ui.painter().add(egui::Shape::Noop);
            let t = Instant::now();
            ui.add_space(2.0);
            self.draw_tabs(ui);
            self.part("tabs", t);
            if let Some(sk) = &skin {
                ui.painter().set(bg, sk.bar_shape(bar_rect(ui)));
            }
        });
        framed(egui::Panel::top("toolbar"), PanelKind::Bar).show(ui, |ui| {
            let bg = ui.painter().add(egui::Shape::Noop);
            let t = Instant::now();
            ui.add_space(4.0);
            self.draw_toolbar(ui);
            self.part("toolbar", t);
            ui.add_space(2.0);
            if let Some(sk) = &skin {
                ui.painter().set(bg, sk.bar_shape(bar_rect(ui)));
            }
        });
        // No favorites yet: "⭐ Add to favorites" waits at the end of the tab strip instead
        // of taking a line of its own.
        if self.settings.favorites_bar && !self.favorites.is_empty() {
            framed(egui::Panel::top("favorites"), PanelKind::Bar).show(ui, |ui| {
                let bg = ui.painter().add(egui::Shape::Noop);
                ui.add_space(2.0);
                let t = Instant::now();
                self.draw_favorites(ui);
                self.part("favorites", t);
                ui.add_space(2.0);
                if let Some(sk) = &skin {
                    ui.painter().set(bg, sk.bar_shape(bar_rect(ui)));
                }
            });
        }
        // The contents claim the whole panel: egui keeps a panel only as big as what it
        // holds, so a Properties panel that opened with nothing selected shrank to its
        // minimum and stayed there.
        let in_panel = |ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)| {
            ui.set_min_size(ui.available_size());
            add(ui);
        };
        // Log / Results: in full, or folded to its line (the status stays in sight). Its
        // ▾/▴ button, the View menu, or dragging its edge switch between the two.
        let side_frame = match &skin {
            Some(sk) => sk.panel_frame(&style, PanelKind::Side),
            None => egui::Frame::side_top_panel(&style),
        };
        let line_h = side_frame.total_margin().sum().y + ui.spacing().interact_size.y.max(22.0) + 4.0;
        let window = ctx.content_rect().size();
        let mut bottom_open = self.bottom_open;
        let mut fold = false;
        egui::Panel::show_switched(
            ui,
            &mut bottom_open,
            framed(egui::Panel::bottom("bottom_line"), PanelKind::Side).resizable(true).exact_size(line_h),
            framed(egui::Panel::bottom("bottom"), PanelKind::Side)
                .resizable(true)
                .default_size(170.0)
                .min_size(80.0)
                .max_size((window.y * 0.5).max(120.0)),
            |ui, open| {
                in_panel(ui, &mut |ui| {
                    let t = Instant::now();
                    fold |= self.draw_bottom(ui, open);
                    self.part("activity", t);
                })
            },
        );
        if fold {
            bottom_open = !bottom_open;
        }
        if bottom_open != self.bottom_open {
            self.bottom_open = bottom_open;
            self.view.log_open = Some(bottom_open);
            self.view.save();
        }
        // The tree and Properties start at a share of the screen (290 and 430 points on a
        // 1920-point screen, less on a laptop's) and never squeeze the table below about
        // half the window. Dragging an edge shut (or the View menu) hides one.
        let busy = self.busy();
        let base = self.screen.map_or(window.x, |s| s.x);
        let (mut show_tree, mut show_properties) = (self.view.show_tree, self.view.show_properties);
        framed(egui::Panel::left("tree"), PanelKind::Side)
            .resizable(true)
            .default_size((base * 0.15).clamp(190.0, 290.0))
            .min_size(160.0)
            .max_size((window.x * 0.22).max(200.0))
            .show_collapsible(ui, &mut show_tree, |ui| {
                in_panel(ui, &mut |ui| {
                    let t = Instant::now();
                    ui.add_enabled_ui(!busy, |ui| self.draw_tree(ui));
                    self.part("tree", t);
                })
            });
        framed(egui::Panel::right("inspector"), PanelKind::Side)
            .resizable(true)
            .default_size((base * 0.224).clamp(320.0, 430.0))
            .min_size(280.0)
            .max_size((window.x * 0.34).max(300.0))
            .show_collapsible(ui, &mut show_properties, |ui| {
                in_panel(ui, &mut |ui| {
                    let t = Instant::now();
                    ui.add_enabled_ui(!busy, |ui| self.draw_inspector(ui));
                    self.part("properties", t);
                })
            });
        if (show_tree, show_properties) != (self.view.show_tree, self.view.show_properties) {
            (self.view.show_tree, self.view.show_properties) = (show_tree, show_properties);
            self.view.save();
        }
        let central = match &skin {
            Some(sk) => egui::CentralPanel::default_margins().frame(sk.panel_frame(&style, PanelKind::Central)),
            None => egui::CentralPanel::default_margins(),
        };
        central.show(ui, |ui| {
            in_panel(ui, &mut |ui| {
                let t = Instant::now();
                ui.add_enabled_ui(!busy, |ui| self.draw_center(ui));
                self.part("table", t);
            })
        });
        let windows = Instant::now();
        if self.show_welcome {
            self.draw_welcome(&ctx);
        }
        if self.show_settings {
            self.draw_settings_window(&ctx);
        }
        if (self.show_events || self.show_audiences)
            && self.lib_busy.is_none()
            && let Some(ws) = &self.ws
            && ws.library.fetched_at.is_none()
            && self.lib_auto.as_deref() != Some(ws.account.id.as_str())
        {
            // Workspaces downloaded before this feature have no library yet.
            self.lib_auto = Some(ws.account.id.clone());
            self.acts.push(Act::LibRefresh);
        }
        if self.show_events && !self.tool_window(&ctx, Tool::Events) {
            self.show_events = false;
        }
        if self.show_audiences && !self.tool_window(&ctx, Tool::Audiences) {
            self.show_audiences = false;
        }
        if self.show_open {
            self.draw_open_window(&ctx);
        }
        if self.show_push {
            self.draw_push_window(&ctx);
        }
        if self.show_discard {
            self.draw_discard_window(&ctx);
        }
        if self.tab_rename.is_some() || self.fav_rename.is_some() {
            self.draw_rename_window(&ctx);
        }
        if self.paste_import.open {
            self.draw_paste_import(&ctx);
        }
        if self.show_keys {
            self.draw_keys_window(&ctx);
        }
        // F2 is for the row shown now: a request Properties did not take is dropped.
        ctx.data_mut(|d| d.remove::<String>(egui::Id::unique(EDIT_NAME)));
        self.part("windows", windows);

        let t = Instant::now();
        self.apply_acts(&ctx);
        self.part("changes", t);
        // Keep session.json close to what the tabs show (also saved on every tab change).
        if self.session_check.elapsed() > Duration::from_secs(10) {
            self.session_check = Instant::now();
            if self.ws.is_some() && self.tabs.get(self.active_tab).is_some_and(|t| t.view != self.capture_view()) {
                self.save_session();
            }
        }

        // Autosave shortly after the last edit, and when the window closes.
        if self.dirty && self.last_change.elapsed() > Duration::from_millis(1200) && !self.busy() {
            self.save();
        } else if self.dirty {
            ctx.request_repaint_after(Duration::from_millis(400));
        }
        // What other programs save to the open account's file (an AI agent through
        // `mae mcp`, or `mae`), looked at about once a second. "Idle" is read before the
        // saver's reports are taken in, so a save that just finished is among them.
        let idle = self.saver.idle();
        self.drain_saver_events();
        if idle {
            let rev = self.rev;
            self.check_disk();
            if self.rev != rev {
                ctx.request_repaint();
            }
        }
        if self.ws.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.save_session();
            self.flush_saves();
            if self.dirty && !self.busy() {
                self.save_now();
            }
        }
        let mut title = match &self.ws {
            Some(ws) => format!("{} — Meta Ads Offline Editor", ws.account.name),
            None => "Meta Ads Offline Editor".to_string(),
        };
        // A debug build draws many times slower: say so, so it is not opened by mistake.
        if cfg!(debug_assertions) {
            title.push_str(if cfg!(windows) {
                "  [debug build: slow, open target\\release\\mae-gui.exe]"
            } else {
                "  [debug build: slow, open target/release/mae-gui]"
            });
        }
        if let Some((last, max)) = &mut self.perf {
            *last = frame_start.elapsed().as_secs_f32() * 1000.0;
            let slowest = self.perf_parts.iter().max_by(|a, b| a.1.total_cmp(&b.1)).map_or("other", |p| p.0);
            if *last > *max {
                *max = *last;
                self.perf_worst = slowest;
            }
            // A frame slower than a 60 Hz screen allows: say where the time went.
            if *last > 16.0 {
                let parts: Vec<String> = self.perf_parts.iter().filter(|p| p.1 >= 0.5).map(|(n, ms)| format!("{n} {ms:.1}")).collect();
                eprintln!("slow frame {last:.1} ms: {}", parts.join(", "));
            }
            if self.perf_shown.0.elapsed() > Duration::from_secs(1) {
                self.perf_shown = (Instant::now(), format!("  [frame {last:.1} ms, max {max:.1} ms in {}]", self.perf_worst));
            }
            title.push_str(&self.perf_shown.1);
        }
        if title != self.title {
            self.title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

// ---------------------------------------------------------------------------
// Widgets
// ---------------------------------------------------------------------------

/// Space that puts the next button (`label`) at the right end of a wrapping row; on
/// the next line when it doesn't fit on this one. In a wrapping row
/// `available_width()` is the whole row, not what is left of this line: spacing by it
/// made the row wider than the panel, and a side panel grew a little every frame.
/// Width of a line of text in the body font.
/// A header row for a grid: small gray titles. "Business" says what it means on hover.
fn grid_head(ui: &mut Ui, titles: &[&str]) {
    for t in titles {
        let r = ui.label(RichText::new(*t).color(gray()).small());
        if *t == "Business" {
            r.on_hover_text("The business portfolio (Business Manager) that owns the account");
        }
    }
    ui.end_row();
}

/// The business portfolio's name in an accounts list: at most 200 points wide; a longer
/// one ends in "…" and shows whole on hover. Empty when no business owns the account.
fn business_cell(ui: &mut Ui, name: &str) {
    ui.scope(|ui| {
        ui.set_max_width(200.0);
        ui.add(egui::Label::new(RichText::new(name).color(gray())).truncate());
    });
}

/// How far "Log in with Facebook" got, for the connect card.
#[derive(Clone, Copy)]
enum LoginStep<'a> {
    /// No Meta app to log in through: the token page is the way.
    Off,
    /// Not started. The last try's error, if any.
    Ready(Option<&'a str>),
    /// Waiting this many seconds for the user to approve in the browser.
    Waiting(u64),
    /// Approved: getting the token.
    Finishing,
}

/// What was clicked in the connect card.
#[derive(Debug, PartialEq)]
enum CardAct {
    /// "Log in with Facebook".
    LogIn,
    /// "Open the login page again", while waiting.
    Reopen,
    /// "Cancel", while waiting.
    Cancel,
    /// The token page.
    OpenPage,
    /// "Save & use", with the pasted token.
    Save(String),
    /// "Use this session", with the pasted token.
    Session(String),
}

/// The connect screen's main and recommended way: "Log in with Facebook", which brings the
/// token back to the editor by itself. Under it, the fallback: get a token on the token page
/// and paste it. `busy` while a token is checked or saved.
fn connect_card(ui: &mut Ui, skin: Option<&Skin>, app_name: &str, step: LoginStep, page_url: &str, input: &mut String, busy: bool) -> Option<CardAct> {
    let mut act = None;
    let auto = !matches!(step, LoginStep::Off);
    ui.group(|ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(if auto { "Log in with Facebook" } else { "Get your access token" }).strong());
            ui.label(RichText::new("Recommended").color(green()).small());
        });
        let about = if auto {
            format!("Opens Facebook in your browser. Approve {app_name} there.")
        } else {
            "On the token page, log in with Facebook, approve the editor and click Copy, then paste the token below. It lasts about 60 days.".to_string()
        };
        ui.label(RichText::new(about).color(gray()).small());
        ui.add_space(6.0);
        match step {
            LoginStep::Off => {
                if theme::button(ui, skin, "Open the token page", BtnKind::Primary, true).on_hover_text(page_url).clicked() {
                    act = Some(CardAct::OpenPage);
                }
            }
            LoginStep::Ready(error) => {
                if theme::button(ui, skin, "Log in with Facebook", BtnKind::Primary, true).clicked() {
                    act = Some(CardAct::LogIn);
                }
                if let Some(e) = error {
                    ui.label(RichText::new(format!("Last try: {e}")).color(red()).small());
                }
            }
            LoginStep::Waiting(secs) => {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label(format!("Waiting for you to approve {app_name} in your browser… ({secs}s)"));
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open the login page again").clicked() {
                        act = Some(CardAct::Reopen);
                    }
                    if ui.button("Cancel").clicked() {
                        act = Some(CardAct::Cancel);
                    }
                });
            }
            LoginStep::Finishing => {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label("Logged in on Facebook: getting your token…");
                });
            }
        }
        ui.add_space(8.0);
        if auto {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Token didn't come back? Get it on the").color(gray()).small());
                if ui.link(RichText::new("token page").small()).on_hover_text(page_url).clicked() {
                    act = Some(CardAct::OpenPage);
                }
                ui.label(RichText::new("and paste it here:").color(gray()).small());
            });
        }
        ui.horizontal_wrapped(|ui| {
            let field = ui.add(TextEdit::singleline(&mut *input).password(true).hint_text("paste the token here (EAA…)").desired_width(300.0));
            if act == Some(CardAct::OpenPage) {
                // Back from the browser, Ctrl+V lands in the field.
                field.request_focus();
            }
            let has = input.trim().len() >= 20;
            let store = crate::keychain::STORE_NAME;
            if ui.add_enabled(has && !busy, egui::Button::new("Save & use")).on_hover_text(format!("Store it in {store} and use it")).clicked() {
                act = Some(CardAct::Save(input.trim().to_string()));
            }
            if ui.add_enabled(has && !busy, egui::Button::new("Use this session")).on_hover_text("Use it until the editor closes, without storing it").clicked() {
                act = Some(CardAct::Session(input.trim().to_string()));
            }
        });
    });
    act
}

fn text_width(ui: &Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.painter().layout_no_wrap(text.to_string(), font, Color32::BLACK).size().x
}

/// Tooltip of a level tab that the selection above limits: which campaigns or ad sets.
fn limited_by(ws: &Workspace, parents: &view::ParentFilter, level: Kind) -> Option<String> {
    let (kind, ids) = parents.limiting(level)?;
    let names: Vec<String> = ids.iter().take(5).map(|id| format!("“{}”", model::truncate(&ws.display_name(id), 50))).collect();
    let more = ids.len().saturating_sub(5);
    let what = if ids.len() == 1 { kind.label() } else { kind.plural() }.to_lowercase();
    let more = if more > 0 { format!(" and {more} more") } else { String::new() };
    Some(format!("Only the {} of the selected {what}: {}{more}", level.plural().to_lowercase(), names.join(", ")))
}

/// Remove one level's rows from the selection (the levels above keep theirs: they limit
/// the levels below). Ids that are gone from the workspace go too.
fn clear_level(selected: &mut HashSet<String>, ws: &Workspace, level: Kind) {
    selected.retain(|id| ws.get(id).is_some_and(|e| e.kind != level));
}

/// The table's search box (Ctrl+F puts the cursor there).
const SEARCH_ID: &str = "mae_table_search";
/// F2: the entity whose name Properties should start editing (egui temp data).
const EDIT_NAME: &str = "mae_edit_name";

/// "1 ad set", "3 ad sets".
fn n_of(n: usize, kind: Kind) -> String {
    format!("{n} {}", if n == 1 { kind.label() } else { kind.plural() }.to_lowercase())
}

/// The clipboard gives back what was copied, maybe with Windows line ends.
fn same_text(a: &str, b: &str) -> bool {
    a.replace("\r\n", "\n").trim_end() == b.replace("\r\n", "\n").trim_end()
}

/// Put the cursor in a text box with all its text selected, so typing replaces it.
fn focus_text(ctx: &egui::Context, id: egui::Id, text: &str) {
    ctx.memory_mut(|m| m.request_focus(id));
    let mut st = TextEdit::load_state(ctx, id).unwrap_or_default();
    st.cursor.set_char_range(Some(egui::text::CCursorRange::select_all_str(text)));
    TextEdit::store_state(ctx, id, st);
}

/// F2 asked to edit the name of `id` (once).
fn take_edit_name(ctx: &egui::Context, id: &str) -> bool {
    let key = egui::Id::unique(EDIT_NAME);
    let asked = ctx.data(|d| d.get_temp::<String>(key)).is_some_and(|w| w == id);
    if asked {
        ctx.data_mut(|d| d.remove::<String>(key));
    }
    asked
}

/// The undo step an action makes: (label, key). Edits with the same key (typing in one
/// field) make a single step. None: not an edit of the account (selection, views,
/// downloads), or something Meta applies at once (audiences, conversions).
fn undo_label(act: &Act) -> Option<(String, Option<String>)> {
    let field = |key: &str| key.replace('_', " ");
    Some(match act {
        Act::SetField(id, key, _) | Act::SetCreativeField(id, key, _) => (format!("Edit {}", field(key)), Some(format!("{id}|{key}"))),
        Act::SetAdTexts { ad, slot, structural, .. } => {
            (format!("Edit {}", slot.label().to_lowercase()), (!structural).then(|| format!("{ad}|{}", slot.key())))
        }
        Act::RevertField(..) | Act::RevertCreativeField(..) => ("Revert a field".into(), None),
        Act::CopyContent { .. } => ("Copy an ad's content".into(), None),
        Act::Status(_, s) => (
            match *s {
                "ACTIVE" => "Activate",
                "PAUSED" => "Pause",
                "ARCHIVED" => "Archive",
                _ => "Status",
            }
            .into(),
            None,
        ),
        Act::Delete(_) => ("Delete".into(), None),
        Act::Revert(_) => ("Revert".into(), None),
        Act::RevertAll => ("Revert all".into(), None),
        Act::Discard { .. } => ("Discard".into(), None),
        Act::Duplicate(..) => ("Duplicate".into(), None),
        Act::NewCampaign => ("New campaign".into(), None),
        Act::NewAdSet(_) => ("New ad set".into(), None),
        Act::NewAd(_) => ("New ad".into(), None),
        Act::ScaleBudget(..) | Act::SetBudget(..) => ("Budget".into(), None),
        Act::Rename(_) => ("Rename".into(), None),
        Act::ImportCsv(_) | Act::ImportText { .. } => ("Import".into(), None),
        Act::Paste(c) => (if c.cut { "Move" } else { "Paste" }.into(), None),
        Act::AudienceUse { .. } => ("Audience".into(), None),
        Act::SetPage { .. } | Act::SetInstagram { .. } | Act::RevertIdentity(_) => ("Page and Instagram".into(), None),
        Act::SetAdMedia { .. } | Act::SplitAdMedia(_) => ("Media".into(), None),
        _ => return None,
    })
}

/// `MAE_SCREEN=1280x720`: act as if the screen were that size (in points), to see the
/// layout a laptop gets on a bigger screen.
fn screen_override() -> Option<egui::Vec2> {
    let v = std::env::var("MAE_SCREEN").ok()?;
    let (w, h) = v.split_once(['x', 'X'])?;
    Some(egui::vec2(w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Most the upload and discard windows' trees take: the screen's height less the window's
/// other rows, so the buttons under them stay in sight. A short tree takes only its own.
fn tree_height(ctx: &egui::Context) -> f32 {
    (ctx.content_rect().height() - 330.0).max(140.0)
}

fn push_right(ui: &mut Ui, skin: Option<&Skin>, label: &str, kind: BtnKind) {
    push_right_by(ui, theme::button_width(ui, skin, label, kind) + 1.0);
}

/// Space so that the next `width` points end at the right edge of a wrapping row (they
/// go to a new row when they do not fit).
fn push_right_by(ui: &mut Ui, width: f32) {
    let mut room = ui.available_size_before_wrap().x - width;
    if room < 0.0 {
        ui.end_row();
        room = ui.available_size_before_wrap().x - width;
    }
    if room > 0.0 {
        ui.add_space(room);
    }
}

/// "API 51%" after the account: Meta's last reading of this account's API limits
/// (every call answers with it). During a lockout, until when.
fn api_usage_label(ui: &mut Ui, u: &api::Usage, calls: u64, sub: Color32) {
    let now = chrono::Local::now();
    let (mut text, color) = match u.blocked_until().filter(|t| *t > now) {
        Some(t) => (format!("API limited until {}", t.format("%H:%M")), red()),
        None if u.pct >= 90 => (format!("API {}%", u.pct), red()),
        None if u.pct >= 75 => (format!("API {}%", u.pct), amber()),
        None => (format!("API {}%", u.pct), sub),
    };
    // An old reading says little: limits recover within the hour.
    if (now - u.at).num_minutes() >= 10 {
        text.push_str(&format!(" (at {})", u.at.format("%H:%M")));
    }
    let mut tip = format!("Meta's API limit for this account: {}%, on {}. Read at {}.", u.pct, u.counter, u.at.format("%H:%M"));
    for (name, p) in &u.counters {
        tip.push_str(&format!("\n  {name}: {p}%"));
    }
    tip.push_str("\nThe editor slows down from 75% and stops at the limit, keeping what it already did.");
    tip.push_str(&format!("\nThis window has sent {} since it opened.", sync::calls_text(calls)));
    if u.tier.as_deref() == Some("development_access") {
        tip.push_str("\nThis app is on Meta's development access tier: much lower limits than standard access.");
    }
    ui.label(RichText::new(text).color(color)).on_hover_text(tip);
}

/// Parent references (campaign, ad set): in the closed "Details" part of Properties.
/// The last error of an entity; for an ad, also its creative's (created on push as part
/// of the ad).
fn last_error<'a>(ws: &'a Workspace, e: &'a Entity) -> Option<&'a str> {
    e.error.as_deref().or_else(|| match e.kind {
        Kind::Ad => e.creative_id().and_then(|c| ws.get(c)).and_then(|c| c.error.as_deref()),
        _ => None,
    })
}

/// The mark at the left of a row and of a tree entry, with its tooltip: what is pending
/// for the item, or that something inside it (`inside`) has changes.
fn change_mark(ws: &Workspace, e: &Entity, inside: Option<&view::Inside>) -> Option<(status::Mark, String)> {
    use status::Mark;
    let inside = inside.map(view::Inside::describe);
    let with_inside = |tip: String| match &inside {
        Some(i) => format!("{tip}\n{i}"),
        None => tip,
    };
    if let Some(err) = last_error(ws, e) {
        return Some((Mark::Error, err.to_string()));
    }
    if e.is_new() {
        return Some((Mark::New, with_inside("New: created on push".into())));
    }
    if e.is_deleted() && e.field_changed("status") {
        return Some((Mark::Deleted, "Deleted on push".into()));
    }
    if e.is_modified() {
        let what: Vec<&str> = edit::change_list(ws, e).into_iter().map(|k| edit::change_label(e.kind, k)).collect();
        return Some((Mark::Changed, with_inside(format!("Changed: {}", what.join(", ")))));
    }
    inside.map(|i| (Mark::Inside, i))
}

/// An ad's creative as its Properties show it, as part of the ad: with the ad's id, so
/// edits go to the ad and typing buffers stay put when it gets its own copy; and with
/// the creative the ad has on Meta as base, so "changed" compares with what is live.
fn as_ad_content(ws: &Workspace, ad: &Entity, cr: &Entity) -> Entity {
    let mut shown = cr.clone();
    shown.id = ad.id.clone();
    shown.base = edit::creative_on_meta(ws, ad).and_then(|c| c.base.clone());
    shown
}

/// Creative fields shown with an ad's texts: URL parameters, and the "use existing
/// post" fields when the creative uses them. Identity, links and the JSON specs have
/// their own places.
fn creative_field_in_ad(cr: &Entity, spec: &FieldSpec) -> bool {
    match spec.key {
        "url_tags" => true,
        "object_story_id" | "object_id" | "source_instagram_media_id" => cr.get(spec.key).is_some(),
        _ => false,
    }
}

/// Edits made on the creative fields shown in an ad's Properties go to the ad's creative.
fn to_creative(a: Act) -> Act {
    match a {
        Act::SetField(ad, key, v) => Act::SetCreativeField(ad, key, v),
        Act::RevertField(ad, key) => Act::RevertCreativeField(ad, key),
        other => other,
    }
}

/// The id of an ad's creative, for reference (the API and Meta's tools use it).
fn creative_id_row(ui: &mut Ui, ad: &Entity) {
    ui.label("Creative ID");
    match ad.creative_id() {
        Some(c) if model::is_temp_id(c) => {
            ui.label(RichText::new("new: created on push with this ad's changes").color(gray()));
        }
        Some(c) => {
            ui.label(RichText::new(c).monospace());
        }
        None => {
            ui.label(RichText::new("—").color(gray()));
        }
    }
    ui.end_row();
}

/// "Use the content of another ad": the ad takes that ad's creative (and gets its own
/// copy when edited). It is also how an ad without content gets some.
fn copy_content_row(ui: &mut Ui, ws: &Workspace, ad: &Entity, acts: &mut Vec<Act>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Use the content of another ad:").color(gray()).small());
        let mine = ad.creative_id();
        egui::ComboBox::from_id_salt(("copy_content", &ad.id)).selected_text("choose an ad…").width(ui.available_width().min(320.0)).show_ui(
            ui,
            |ui| {
                for other in ws.of_kind(Kind::Ad).filter(|o| o.id != ad.id && !o.is_deleted() && o.creative_id().is_some() && o.creative_id() != mine) {
                    let label = model::truncate(&format!("{} · {}", other.name(), other.id), 80);
                    if ui.selectable_label(false, label).clicked() {
                        acts.push(Act::CopyContent { ad: ad.id.clone(), from: other.id.clone() });
                    }
                }
            },
        );
    });
}

/// JSON fields as collapsible editors: the "Advanced" part of Properties.
fn json_sections(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    specs: &[&FieldSpec],
    buffers: &mut HashMap<String, String>,
    errors: &mut HashMap<String, String>,
    acts: &mut Vec<Act>,
) {
    for spec in specs {
        if !edit::can_edit(e, spec) && e.get(spec.key).is_none() {
            continue;
        }
        let changed = !e.is_new() && e.field_changed(spec.key);
        egui::CollapsingHeader::new(field_title(e, spec)).id_salt((&e.id, spec.key)).show(ui, |ui| {
            if changed && ui.small_button("↺ Revert to the value on Meta").clicked() {
                acts.push(Act::RevertField(e.id.clone(), spec.key));
            }
            if edit::can_edit(e, spec) {
                json_editor(ui, ws, e, spec, buffers, errors, acts);
            } else {
                let v = e.get(spec.key).map(|v| serde_json::to_string_pretty(v).unwrap_or_default()).unwrap_or_default();
                ui.label(RichText::new(v).monospace().color(gray()));
            }
        });
    }
}

fn in_details(kind: Kind, key: &str) -> bool {
    matches!((kind, key), (Kind::Ad, "campaign_id" | "adset_id") | (Kind::AdSet, "campaign_id"))
}

/// "Facebook page" and "Instagram": who an ad runs as (kept in its creative). Both can
/// be changed, as in Ads Manager's Identity section; the ad gets its own copy of the
/// creative. The pages come from the ad account (`promote_pages`, asked the first time a
/// list is opened); an Instagram account the workspace has no name for is looked up once.
/// The pickers are menu buttons, not combo boxes: those cannot be opened by screen
/// readers or UI Automation.
#[expect(clippy::too_many_arguments, reason = "who the ad runs as comes from the ad, its creative and two lookups")]
fn identity_rows(
    ui: &mut Ui,
    ws: &Workspace,
    skin: Option<&Skin>,
    ad: &Entity,
    cr: &Entity,
    ids: Option<&Identities>,
    ig_lookup: &HashMap<String, Option<String>>,
    acts: &mut Vec<Act>,
) {
    let editable = !ad.is_deleted() && edit::identity_editable(cr);
    let changes = edit::content_changes(ws, ad);
    let page = model::creative_page_id(&cr.local);
    let ig = model::creative_instagram_id(&cr.local);
    let pages: &[sync::PromotePage] = match ids {
        Some(Identities::Ready(list)) => list,
        _ => &[],
    };
    // The list is asked the first time it is opened (again if it failed).
    let wants_list = matches!(ids, None | Some(Identities::Failed(_)));
    let title = |ui: &mut Ui, label: &str, changed: bool, acts: &mut Vec<Act>| {
        ui.horizontal(|ui| {
            let t = RichText::new(label);
            ui.label(if changed { t.color(amber()).strong() } else { t });
            if changed && ui.small_button("↺").on_hover_text("Back to what the ad has on Meta").clicked() {
                acts.push(Act::RevertIdentity(ad.id.clone()));
            }
        });
    };
    let fixed = "This ad uses an existing post, which keeps the page and Instagram account it was posted with";

    title(ui, "Facebook page", changes.contains(&"page"), acts);
    let shown = match &page {
        Some(p) => ws.pages.get(p).filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| format!("Page {p}")),
        None => "—".to_string(),
    };
    if editable {
        let r = theme::menu_button(ui, skin, &shown, BtnKind::Normal, false, |ui| match ids {
            Some(Identities::Ready(list)) => {
                for p in list {
                    let label = if p.name.is_empty() { format!("Page {}", p.id) } else { p.name.clone() };
                    let current = page.as_deref() == Some(p.id.as_str());
                    if ui.selectable_label(current, label).clicked() && !current {
                        let instagram = p.instagram.as_ref().map(|(i, _)| i.clone());
                        acts.push(Act::SetPage { ad: ad.id.clone(), page: p.id.clone(), instagram });
                    }
                }
                if list.is_empty() {
                    ui.label(RichText::new("Meta lists no page for this ad account").color(gray()));
                }
            }
            Some(Identities::Failed(e)) => {
                ui.label(RichText::new(format!("Could not list the pages: {e}")).color(red()));
            }
            Some(Identities::Loading) | None => {
                ui.label(RichText::new("Loading the pages this ad account can use…").color(gray()));
            }
        });
        if wants_list && r.clicked() {
            acts.push(Act::LoadIdentities);
        }
    } else {
        ui.label(&shown).on_hover_text(fixed);
    }
    ui.end_row();

    title(ui, "Instagram", changes.contains(&"instagram"), acts);
    if let Some(i) = &ig
        && !ws.instagram.contains_key(i)
        && !ig_lookup.contains_key(i)
    {
        acts.push(Act::InstagramName(i.clone()));
    }
    let name_of = |i: &str| match (ws.instagram.get(i), ig_lookup.get(i)) {
        (Some(u), _) if !u.is_empty() => format!("@{u}"),
        (None, None | Some(None)) => format!("{i} (looking up its name…)"),
        _ => i.to_string(),
    };
    let shown = match &ig {
        Some(i) => name_of(i),
        None => "Use the Facebook page".to_string(),
    };
    if editable {
        // The page's own account first, then the ones other ads of this account use.
        let mut options: Vec<String> = Vec::new();
        if let Some(p) = &page
            && let Some((i, _)) = pages.iter().find(|x| &x.id == p).and_then(|x| x.instagram.as_ref())
        {
            options.push(i.clone());
        }
        let mut known: Vec<&String> = ws.instagram.keys().collect();
        known.sort();
        for i in known {
            if !options.contains(i) {
                options.push(i.clone());
            }
        }
        if let Some(i) = &ig
            && !options.contains(i)
        {
            options.insert(0, i.clone());
        }
        let r = theme::menu_button(ui, skin, &shown, BtnKind::Normal, false, |ui| {
            if ui.selectable_label(ig.is_none(), "Use the Facebook page").on_hover_text("Instagram shows the page's name and picture").clicked()
                && ig.is_some()
            {
                acts.push(Act::SetInstagram { ad: ad.id.clone(), instagram: None });
            }
            for i in &options {
                let current = ig.as_deref() == Some(i.as_str());
                if ui.selectable_label(current, name_of(i)).clicked() && !current {
                    acts.push(Act::SetInstagram { ad: ad.id.clone(), instagram: Some(i.clone()) });
                }
            }
            if matches!(ids, None | Some(Identities::Loading)) {
                ui.label(RichText::new("Looking for the page's own account…").color(gray()).small());
            }
        });
        if wants_list && r.clicked() {
            acts.push(Act::LoadIdentities);
        }
    } else {
        ui.label(&shown).on_hover_text(fixed);
    }
    ui.end_row();
}

/// Tooltip of a favorite: what it opens and how.
fn favorite_tip(f: &Favorite) -> String {
    let v = &f.view;
    let what = match f.kind {
        FavKind::Items => format!("{} {} and what is inside them", v.only.len(), v.level.plural().to_lowercase()),
        FavKind::Filters => {
            let mut parts = vec![v.level.plural().to_string()];
            if v.show != RowShow::All {
                parts.push(v.show.label().to_string());
            }
            if !v.search.trim().is_empty() {
                parts.push(format!("“{}”", v.search.trim()));
            }
            let filters = v.col_filters.iter().filter(|(k, _, f)| *k == v.level && !f.trim().is_empty()).count();
            if filters > 0 {
                parts.push(format!("{filters} column filter{}", if filters == 1 { "" } else { "s" }));
            }
            if v.sort.contains_key(&v.level) {
                parts.push("sorted".into());
            }
            parts.join(" · ")
        }
    };
    format!(
        "{}\n{what}\n{} ({})\nClick: open here · {}+click or middle-click: new tab · right-click: more",
        f.name, f.account_name, v.account, keys::CLICK_MOD
    )
}

/// A line of the tree. `name` takes the width the tree has and ends in "…" only where
/// the panel ends, so widening the tree shows more of it (a name cut at a fixed number of
/// letters left the extra width empty); `count`, after it, always shows in full.
fn tree_entry<'a>(selected: bool, name: impl Into<egui::WidgetText>, count: Option<egui::WidgetText>) -> egui::Button<'a> {
    use egui::AtomExt as _;
    let mut atoms = egui::Atoms::new(name.into().atom_shrink(true));
    if let Some(c) = count {
        atoms.push_right(c);
    }
    egui::Button::selectable(selected, atoms).truncate().gap(0.0)
}

/// Tree entry: delivery dot, change mark and name. `selected`: drawn on the selection
/// color, where the text takes `text_color` (status colors would not show there).
/// The text comes after room for the status dot (painted by `status::tree_dot`: a text
/// "●" was too small to tell the colors apart) and, with a change mark, room for it too
/// (`status::tree_mark`). The whole name: `tree_entry` cuts it to the tree's width.
fn entity_label(e: &Entity, text_color: Color32, selected: bool, mark: Option<status::Mark>) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let tint = |c: Color32| if selected { text_color } else { c };
    let room = status::TREE_DOT_SPACE + if mark.is_some() { status::TREE_MARK_SPACE } else { 0.0 };
    job.append("", room, egui::TextFormat { color: text_color, ..Default::default() });
    let fmt = if e.is_deleted() {
        egui::TextFormat { color: tint(gray()), strikethrough: egui::Stroke::new(1.0, tint(gray())), ..Default::default() }
    } else {
        egui::TextFormat { color: text_color, ..Default::default() }
    };
    job.append(e.name(), 0.0, fmt);
    job
}

/// "⚙ Columns" menu: show, hide and reorder the columns of a level. Returns true
/// when something changed.
/// ⚙ Columns: the columns of the level in the mode shown (each mode has its own).
fn columns_menu(ui: &mut Ui, settings: &mut ViewSettings, level: Kind, analytics: bool) -> bool {
    enum Change {
        Up(usize),
        Down(usize),
        Remove(usize),
        Add(&'static str),
        Reset,
    }
    let mut change: Option<Change> = None;
    let config = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    egui::containers::menu::MenuButton::new("⚙ Columns").config(config).ui(ui, |ui| {
        ui.set_min_width(280.0);
        let cols = settings.columns_in(level, analytics);
        let mode = if analytics { "Analytics mode" } else { "Edit mode" };
        ui.label(RichText::new(format!("{} columns in {mode}, in order", level.label())).color(gray()).small());
        for (i, id) in cols.iter().enumerate() {
            let title = view::column(level, id).map_or(id.as_str(), |c| c.title);
            ui.horizontal(|ui| {
                if id == "name" {
                    ui.add_space(70.0);
                    ui.label(RichText::new(format!("{title} (always shown)")).color(gray()));
                    return;
                }
                if id == "preview" {
                    ui.add_space(46.0);
                    if ui.small_button("✖").on_hover_text("Hide").clicked() {
                        change = Some(Change::Remove(i));
                    }
                    ui.label(RichText::new(format!("{title} (always first)")).color(gray()));
                    return;
                }
                let first_movable = cols.iter().position(|c| !ViewSettings::pinned(c)).unwrap_or(cols.len());
                if ui.add_enabled(i > first_movable, egui::Button::new("↑").small()).on_hover_text("Move up (left in the table)").clicked() {
                    change = Some(Change::Up(i));
                }
                if ui.add_enabled(i + 1 < cols.len(), egui::Button::new("↓").small()).on_hover_text("Move down (right in the table)").clicked() {
                    change = Some(Change::Down(i));
                }
                if ui.small_button("✖").on_hover_text("Hide").clicked() {
                    change = Some(Change::Remove(i));
                }
                ui.label(title);
            });
        }
        ui.separator();
        ui.label(RichText::new("Add a column").color(gray()).small());
        egui::ScrollArea::vertical().id_salt("add_cols").max_height(300.0).show(ui, |ui| {
            // Analytics mode: Meta's numbers first, then the settings, to show beside them.
            let mut groups: Vec<(&str, Vec<&'static view::ColumnDef>)> = Vec::new();
            if analytics {
                groups.push(("Numbers", view::metric_catalog(level).collect()));
                groups.push(("Settings", view::catalog(level).iter().collect()));
            } else {
                groups.push(("", view::catalog(level).iter().collect()));
            }
            for (title, defs) in groups {
                if !title.is_empty() {
                    ui.label(RichText::new(title).strong());
                }
                for def in defs.into_iter().filter(|d| !cols.iter().any(|c| c == d.id)) {
                    let b = ui.button(format!("➕ {}", def.title));
                    let b = if def.help.is_empty() { b } else { b.on_hover_text(def.help) };
                    if b.clicked() {
                        change = Some(Change::Add(def.id));
                    }
                }
            }
        });
        ui.separator();
        if ui.button("Reset to default columns").clicked() {
            change = Some(Change::Reset);
        }
    });
    let Some(change) = change else { return false };
    let mut cols = settings.columns_in(level, analytics);
    match change {
        Change::Up(i) => cols.swap(i, i - 1),
        Change::Down(i) => cols.swap(i, i + 1),
        Change::Remove(i) => {
            cols.remove(i);
        }
        Change::Add(id) => cols.push(id.to_string()),
        Change::Reset => cols = if analytics { insights::default_columns(level) } else { view::default_columns(level) },
    }
    settings.set_columns_in(level, analytics, cols);
    true
}

fn field_title(e: &Entity, spec: &FieldSpec) -> RichText {
    let changed = !e.is_new() && e.field_changed(spec.key);
    let t = RichText::new(spec.label);
    if changed { t.color(amber()).strong() } else { t }
}

fn field_row(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    spec: &FieldSpec,
    buffers: &mut HashMap<String, String>,
    errors: &mut HashMap<String, String>,
    acts: &mut Vec<Act>,
) {
    let changed = !e.is_new() && e.field_changed(spec.key);
    ui.horizontal(|ui| {
        let r = ui.label(field_title(e, spec));
        if changed {
            r.on_hover_text(format!("On Meta: {}", edit::display_value(ws, e.kind, spec.key, e.base_get(spec.key), 300)));
            if ui.small_button("↺").on_hover_text("Revert to the value on Meta").clicked() {
                acts.push(Act::RevertField(e.id.clone(), spec.key));
            }
        }
    });
    let editable = edit::can_edit(e, spec);
    let bkey = format!("{}|{}", e.id, spec.key);
    ui.vertical(|ui| {
        if spec.key == "effective_status" {
            status::show(ui, e.str(spec.key), None);
            return;
        }
        if !editable && (spec.ty == FieldType::Time || spec.key.ends_with("_time")) {
            datetime::show(ui, e.str(spec.key));
            return;
        }
        if !editable
            && spec.key == "instagram_user_id"
            && let Some(name) = ws.instagram.get(e.str(spec.key)).filter(|n| !n.is_empty())
        {
            ui.label(format!("@{name}")).on_hover_text(e.str(spec.key));
            return;
        }
        if !editable {
            let v = edit::display_value(ws, e.kind, spec.key, e.get(spec.key), 300);
            let mut l = RichText::new(if v.is_empty() { "—".to_string() } else { v });
            if spec.ty != FieldType::ReadOnly {
                l = l.color(gray());
            }
            let r = ui.add(egui::Label::new(l).wrap());
            if spec.ty != FieldType::ReadOnly {
                r.on_hover_text("Set when created; Meta does not allow changing it");
            }
            return;
        }
        match spec.ty {
            FieldType::Enum(_) if spec.key == "status" => {
                status::switch(ui, e, true, acts);
            }
            FieldType::Time => datetime::field(ui, e, spec, acts),
            FieldType::Enum(options) => {
                let cur = e.str(spec.key).to_string();
                egui::ComboBox::from_id_salt(("enum", &e.id, spec.key))
                    .selected_text(if cur.is_empty() { "—".to_string() } else { cur.clone() })
                    .width(ui.available_width().min(260.0))
                    .show_ui(ui, |ui| {
                        if !cur.is_empty() && !options.contains(&cur.as_str()) {
                            let _ = ui.selectable_label(true, &cur);
                        }
                        for o in options {
                            if ui.selectable_label(cur == *o, *o).clicked() && cur != *o {
                                acts.push(Act::SetField(e.id.clone(), spec.key, Some(json!(o))));
                            }
                        }
                    });
            }
            FieldType::Bool => {
                let mut b = e.get(spec.key).and_then(Value::as_bool).unwrap_or(false);
                if ui.checkbox(&mut b, "").changed() {
                    acts.push(Act::SetField(e.id.clone(), spec.key, Some(json!(b))));
                }
            }
            FieldType::Ref(target) => {
                let cur = if target == Kind::Creative {
                    e.creative_id().unwrap_or_default().to_string()
                } else {
                    e.str(spec.key).to_string()
                };
                let shown = if cur.is_empty() { "— choose —".to_string() } else { model::truncate(&format!("{} · {}", ws.display_name(&cur), cur), 60) };
                egui::ComboBox::from_id_salt(("ref", &e.id, spec.key)).selected_text(shown).width(ui.available_width().min(320.0)).show_ui(ui, |ui| {
                    for t in ws.of_kind(target).filter(|t| !t.is_deleted()) {
                        let label = model::truncate(&format!("{} · {}", t.name(), t.id), 80);
                        if ui.selectable_label(cur == t.id, label).clicked() && cur != t.id {
                            let v = if target == Kind::Creative { json!({ "id": t.id }) } else { json!(t.id) };
                            acts.push(Act::SetField(e.id.clone(), spec.key, Some(v)));
                        }
                    }
                });
            }
            FieldType::Json => json_editor(ui, ws, e, spec, buffers, errors, acts),
            _ => {
                let buf = buffers.entry(bkey.clone()).or_insert_with(|| edit::edit_text(ws, spec, e.get(spec.key)));
                let hint = match spec.ty {
                    FieldType::Money => format!("{} (empty = none)", if ws.currency_offset() == 1 { "5000" } else { "50,00" }),
                    FieldType::Time => "YYYY-MM-DDTHH:MM:SS-0300 (empty = none)".to_string(),
                    _ => String::new(),
                };
                let r = ui.add(TextEdit::singleline(buf).hint_text(hint).desired_width(f32::INFINITY));
                // F2: the cursor goes to the name, with its text selected.
                if spec.key == "name" && take_edit_name(ui.ctx(), &e.id) {
                    focus_text(ui.ctx(), r.id, buf);
                    r.scroll_to_me(Some(egui::Align::Center));
                }
                if r.changed() {
                    match edit::parse_input(ws, spec, buf) {
                        Ok(v) => {
                            errors.remove(&bkey);
                            acts.push(Act::SetField(e.id.clone(), spec.key, v));
                        }
                        Err(err) => {
                            errors.insert(bkey.clone(), err.to_string());
                        }
                    }
                }
                if spec.ty == FieldType::Money && !buf.is_empty() && !errors.contains_key(&bkey) {
                    ui.label(RichText::new(ws.account.currency.clone()).color(gray()).small());
                }
            }
        }
        if let Some(err) = errors.get(&bkey) {
            ui.label(RichText::new(err).color(red()).small());
        }
    });
}

fn json_editor(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    spec: &FieldSpec,
    buffers: &mut HashMap<String, String>,
    errors: &mut HashMap<String, String>,
    acts: &mut Vec<Act>,
) {
    let bkey = format!("{}|{}", e.id, spec.key);
    let buf = buffers.entry(bkey.clone()).or_insert_with(|| edit::edit_text(ws, spec, e.get(spec.key)));
    let rows = buf.lines().count().clamp(2, 18);
    let r = ui.add(TextEdit::multiline(buf).code_editor().desired_rows(rows).desired_width(f32::INFINITY));
    if r.changed() {
        match edit::parse_input(ws, spec, buf) {
            Ok(v) => {
                errors.remove(&bkey);
                acts.push(Act::SetField(e.id.clone(), spec.key, v));
            }
            Err(err) => {
                errors.insert(bkey.clone(), err.to_string());
            }
        }
    }
    if let Some(err) = errors.get(&bkey) {
        ui.label(RichText::new(err).color(red()).small());
    }
}

/// The texts of an ad. `cr` is the ad's creative as `as_ad_content` shows it: with the
/// ad's id, so an edit goes to the ad (which gets its own copy of the creative).
fn ad_texts(ui: &mut Ui, cr: &Entity, buffers: &mut HashMap<String, String>, acts: &mut Vec<Act>) {
    let layout = edit::text_layout(&cr.local);
    if layout == TextLayout::None {
        ui.label(RichText::new("This ad uses an existing post or a catalog: its texts cannot be edited here.").color(gray()).small());
        return;
    }
    let base_texts = |slot| cr.base.as_ref().map(|b| edit::get_texts(b, slot)).unwrap_or_default();
    for slot in TextSlot::ALL {
        let values = edit::get_texts(&cr.local, slot);
        let changed = !cr.is_new() && values != base_texts(slot);
        let multi = layout == TextLayout::AssetFeed;
        ui.horizontal(|ui| {
            let t = RichText::new(slot.label());
            ui.label(if changed { t.color(amber()).strong() } else { t.strong() });
            if multi && slot != TextSlot::CallToAction && values.len() < 5 && ui.small_button("➕").on_hover_text("Add a variation").clicked() {
                let mut v = values.clone();
                v.push(String::new());
                acts.push(Act::SetAdTexts { ad: cr.id.clone(), slot, values: v, structural: true });
            }
            if changed {
                let base = base_texts(slot);
                if ui.small_button("↺").on_hover_text(format!("On Meta: {}", base.join(" | "))).clicked() {
                    acts.push(Act::SetAdTexts { ad: cr.id.clone(), slot, values: base, structural: true });
                }
            }
        });
        if values.is_empty() && slot != TextSlot::CallToAction {
            if ui.small_button(format!("Add {}", slot.label().to_lowercase())).clicked() {
                acts.push(Act::SetAdTexts { ad: cr.id.clone(), slot, values: vec![String::new()], structural: true });
            }
            continue;
        }
        if slot == TextSlot::CallToAction {
            let cur = values.first().cloned().unwrap_or_default();
            egui::ComboBox::from_id_salt(("cta", &cr.id)).selected_text(if cur.is_empty() { "—".into() } else { cur.clone() }).show_ui(ui, |ui| {
                for c in edit::CALL_TO_ACTIONS {
                    if ui.selectable_label(cur == *c, *c).clicked() && cur != *c {
                        let mut v = values.clone();
                        if v.is_empty() {
                            v.push(c.to_string());
                        } else {
                            v[0] = c.to_string();
                        }
                        acts.push(Act::SetAdTexts { ad: cr.id.clone(), slot, values: v, structural: true });
                    }
                }
            });
            continue;
        }
        for (i, val) in values.iter().enumerate() {
            let bkey = format!("{}|slot:{}:{}", cr.id, slot.key(), i);
            let buf = buffers.entry(bkey).or_insert_with(|| val.clone());
            ui.horizontal(|ui| {
                let w = ui.available_width() - if multi && values.len() > 1 { 28.0 } else { 0.0 };
                let te = if slot.multiline() {
                    TextEdit::multiline(buf).desired_rows(3).desired_width(w)
                } else {
                    TextEdit::singleline(buf).desired_width(w)
                };
                if ui.add(te).changed() {
                    let mut v = values.clone();
                    v[i] = buf.clone();
                    acts.push(Act::SetAdTexts { ad: cr.id.clone(), slot, values: v, structural: false });
                }
                if multi && values.len() > 1 && ui.small_button("✖").on_hover_text("Remove this variation").clicked() {
                    let mut v = values.clone();
                    v.remove(i);
                    acts.push(Act::SetAdTexts { ad: cr.id.clone(), slot, values: v, structural: true });
                }
            });
        }
    }
}

/// An ad's images and videos per placement, one line per group of placements (as Ads
/// Manager shows them), each with a picker. A new ad starts with two empty lines:
/// Stories & Reels, and everything else.
#[expect(clippy::too_many_arguments, reason = "the lines need the ad, its creative, the thumbnails and the library")]
fn media_rows(
    ui: &mut Ui,
    ws: &Workspace,
    ad: &Entity,
    cr: &Entity,
    thumbs: &mut Thumbs,
    lib: Option<&MediaLib>,
    skin: Option<&Skin>,
    acts: &mut Vec<Act>,
) {
    let lines = crate::media::slots(&cr.local);
    ui.label(RichText::new("Media").strong());
    if lines.is_empty() {
        note_label(ui, "This ad uses an existing post: its image or video is the post's.");
        return;
    }
    // What the ad shows on Meta now, line by line, to mark the lines that change.
    let was: Vec<Option<String>> = edit::creative_on_meta(ws, ad)
        .and_then(|c| c.base.as_deref())
        .map(|b| crate::media::slots(b).into_iter().map(|s| s.media.map(|m| m.key())).collect())
        .unwrap_or_default();
    egui::Grid::new(("media_rows", &ad.id)).num_columns(3).spacing([8.0, 6.0]).show(ui, |ui| {
        for (i, line) in lines.iter().enumerate() {
            let changed = !ad.is_new() && was.get(i).is_some_and(|w| *w != line.media.as_ref().map(|m| m.key()));
            let t = RichText::new(&line.title);
            ui.label(if changed { t.color(amber()).strong() } else { t }).on_hover_text(&line.places);
            ui.horizontal(|ui| match &line.media {
                Some(m) => {
                    square_thumb(ui, thumbs, &view::media_of(ws, m), 40.0, false);
                    let name = if line.name.is_empty() { if m.is_video() { "Video" } else { "Image" } } else { line.name.as_str() };
                    ui.label(RichText::new(model::truncate(name, 24)).small()).on_hover_text(name);
                }
                None => {
                    ui.label(RichText::new("Choose an image or video").color(amber()));
                }
            });
            if line.editable {
                let label = if line.media.is_some() { "Change" } else { "Choose" };
                theme::menu_button(ui, skin, label, BtnKind::Quiet, true, |ui| {
                    media_picker(ui, ws, thumbs, lib, &ad.id, line.rule, line.media.as_ref(), acts);
                });
            } else {
                ui.label(RichText::new("Edit as JSON").small().color(gray())).on_hover_text("Meta picks among these: change them with Edit as JSON (Advanced)");
            }
            ui.end_row();
        }
    });
    if let [only] = lines.as_slice()
        && only.rule.is_none()
        && only.editable
        && ui.small_button("Different media for Stories & Reels").on_hover_text("Two lines: Stories & Reels (9:16), and everything else").clicked()
    {
        acts.push(Act::SplitAdMedia(ad.id.clone()));
    }
}

fn note_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().color(gray()));
}

/// The images and videos to choose from: those the account's ads use (offline), then the
/// account's newest ones from Meta when they were read. Filter by name and kind.
#[expect(clippy::too_many_arguments, reason = "the picker shows thumbnails and changes one line of one ad")]
fn media_picker(
    ui: &mut Ui,
    ws: &Workspace,
    thumbs: &mut Thumbs,
    lib: Option<&MediaLib>,
    ad: &str,
    rule: Option<usize>,
    current: Option<&crate::media::MediaRef>,
    acts: &mut Vec<Act>,
) {
    const CELL: f32 = 100.0;
    const PER_ROW: usize = 3;
    ui.set_min_width(PER_ROW as f32 * (CELL + 8.0) + 16.0);
    let filter_id = ui.make_persistent_id(("media_filter", ad));
    let kind_id = ui.make_persistent_id(("media_kind", ad));
    let mut filter: String = ui.data(|d| d.get_temp(filter_id)).unwrap_or_default();
    let mut kind: u8 = ui.data(|d| d.get_temp(kind_id)).unwrap_or(0);
    ui.horizontal(|ui| {
        ui.add(TextEdit::singleline(&mut filter).hint_text("Filter by name").desired_width(150.0));
        ui.selectable_value(&mut kind, 0, "All");
        ui.selectable_value(&mut kind, 1, "Images");
        ui.selectable_value(&mut kind, 2, "Videos");
    });
    ui.data_mut(|d| {
        d.insert_temp(filter_id, filter.clone());
        d.insert_temp(kind_id, kind);
    });
    let mut items = crate::media::used_media(ws);
    if let Some(MediaLib::Ready(list)) = lib {
        for it in list {
            if !items.iter().any(|x| x.media.key() == it.media.key()) {
                items.push(it.clone());
            }
        }
    }
    let q = filter.trim().to_lowercase();
    items.retain(|it| match kind {
        1 => !it.media.is_video(),
        2 => it.media.is_video(),
        _ => true,
    });
    items.retain(|it| q.is_empty() || it.name.to_lowercase().contains(&q));
    if items.is_empty() {
        note_label(ui, "Nothing matches.");
    }
    let rows = items.len().div_ceil(PER_ROW);
    egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show_rows(ui, CELL + 36.0, rows, |ui, range| {
        for r in range {
            ui.horizontal(|ui| {
                for it in items.iter().skip(r * PER_ROW).take(PER_ROW) {
                    ui.vertical(|ui| {
                        ui.set_width(CELL);
                        let chosen = current.is_some_and(|c| c.key() == it.media.key());
                        let thumb = square_thumb(ui, thumbs, &view::media_of(ws, &it.media), CELL, chosen);
                        let size = match (it.width, it.height) {
                            (w, h) if w > 0 && h > 0 => format!("{w}×{h}"),
                            _ if it.media.is_video() => "video".to_string(),
                            _ => "image".to_string(),
                        };
                        let name = ui
                            .add(egui::Button::new(RichText::new(model::truncate(&it.name, 16)).small()).frame(false))
                            .on_hover_text(format!("{}\n{size}", it.name));
                        ui.label(RichText::new(size).small().color(gray()));
                        if thumb.clicked() || name.clicked() {
                            acts.push(Act::SetAdMedia { ad: ad.to_string(), rule, media: it.media.clone() });
                            ui.close();
                        }
                    });
                }
            });
        }
    });
    ui.separator();
    match lib {
        None => {
            if ui.button("Load the account's library from Meta").on_hover_text("Its newest 100 images and 100 videos (read only)").clicked() {
                acts.push(Act::LoadMediaLibrary);
            }
        }
        Some(MediaLib::Loading) => {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new());
                note_label(ui, "Reading the account's library…");
            });
        }
        Some(MediaLib::Failed(e)) => {
            ui.label(RichText::new(format!("Could not read the library: {e}")).small().color(red()));
        }
        Some(MediaLib::Ready(_)) => {
            note_label(ui, "The media of the account's ads and its newest 100 images and videos.");
        }
    }
}

/// The middle square of a texture of this size, in texture coordinates.
fn square_uv(tex: egui::Vec2) -> egui::Rect {
    let (w, h) = (tex.x.max(1.0), tex.y.max(1.0));
    if w > h {
        let d = (1.0 - h / w) / 2.0;
        egui::Rect::from_min_max(egui::pos2(d, 0.0), egui::pos2(1.0 - d, 1.0))
    } else {
        let d = (1.0 - w / h) / 2.0;
        egui::Rect::from_min_max(egui::pos2(0.0, d), egui::pos2(1.0, 1.0 - d))
    }
}

/// A round profile picture; the name's first letter while it loads or when there is none.
fn avatar(ui: &mut Ui, thumbs: &mut Thumbs, picture: Option<&Media>, name: &str, side: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), Sense::hover());
    if let Some(m) = picture
        && let ThumbView::Ready { id, size } = thumbs.get(m, 128)
    {
        egui::Image::from_texture(egui::load::SizedTexture::new(id, rect.size())).uv(square_uv(size)).corner_radius(side / 2.0).paint_at(ui, rect);
        return;
    }
    ui.painter().circle_filled(rect.center(), side / 2.0, blue().gamma_multiply(0.8));
    let initial = name.chars().find(|c| c.is_alphanumeric()).unwrap_or('?').to_uppercase().to_string();
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, initial, egui::FontId::proportional(side / 2.0), Color32::WHITE);
}

/// A square, center-cropped thumbnail. Returns its response (clickable).
fn square_thumb(ui: &mut Ui, thumbs: &mut Thumbs, m: &Media, side: f32, selected: bool) -> egui::Response {
    let size = egui::vec2(side, side);
    let resp = match thumbs.get(m, if side > 64.0 { 320 } else { 128 }) {
        ThumbView::Ready { id, size: tex } => {
            ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(id, size)).uv(square_uv(tex)).corner_radius(4.0).sense(Sense::click()))
        }
        ThumbView::Loading => {
            let (rect, r) = ui.allocate_exact_size(size, Sense::click());
            ui.painter().rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
            ui.put(egui::Rect::from_center_size(rect.center(), egui::vec2(14.0, 14.0)), egui::Spinner::new().size(14.0));
            r
        }
        ThumbView::Failed => {
            let (rect, r) = ui.allocate_exact_size(size, Sense::click());
            ui.painter().rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "–", egui::FontId::proportional(12.0), gray());
            let err = thumbs.error(m, if side > 64.0 { 320 } else { 128 }).unwrap_or("").to_string();
            r.on_hover_text(format!("Image unavailable: {err}"))
        }
    };
    if m.video {
        let c = resp.rect.center();
        let r = (side * 0.18).max(6.0);
        ui.painter().circle_filled(c, r, Color32::from_black_alpha(150));
        let tri = vec![c + egui::vec2(-r * 0.35, -r * 0.5), c + egui::vec2(-r * 0.35, r * 0.5), c + egui::vec2(r * 0.55, 0.0)];
        ui.painter().add(egui::Shape::convex_polygon(tri, Color32::WHITE, egui::Stroke::NONE));
    }
    if selected {
        ui.painter().rect_stroke(resp.rect, 4.0, egui::Stroke::new(2.0, blue()), egui::StrokeKind::Outside);
    }
    resp
}

/// The main image of the preview, full width, keeping its proportions.
fn media_box(ui: &mut Ui, thumbs: &mut Thumbs, m: &Media, width: f32) {
    match thumbs.get(m, 720) {
        ThumbView::Ready { id, size } => {
            let scale = width / size.x.max(1.0);
            let max_h = (width * 1.25).min(420.0);
            let (w, h) = if size.y * scale > max_h { (size.x * max_h / size.y, max_h) } else { (width, size.y * scale) };
            let r = ui.vertical_centered(|ui| ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(id, egui::vec2(w, h)))))
                .inner;
            if m.video {
                let c = r.rect.center();
                ui.painter().circle_filled(c, 22.0, Color32::from_black_alpha(140));
                let tri = vec![c + egui::vec2(-7.0, -11.0), c + egui::vec2(-7.0, 11.0), c + egui::vec2(12.0, 0.0)];
                ui.painter().add(egui::Shape::convex_polygon(tri, Color32::WHITE, egui::Stroke::NONE));
            }
        }
        ThumbView::Loading => {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, width * 0.75), Sense::hover());
            ui.painter().rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
            ui.put(egui::Rect::from_center_size(rect.center(), egui::vec2(24.0, 24.0)), egui::Spinner::new().size(24.0));
        }
        ThumbView::Failed => {
            let (rect, r) = ui.allocate_exact_size(egui::vec2(width, width * 0.5), Sense::hover());
            ui.painter().rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "Image unavailable", egui::FontId::proportional(13.0), gray());
            let err = thumbs.error(m, 720).unwrap_or("").to_string();
            r.on_hover_text(err);
        }
    }
}

// ---------------------------------------------------------------------------
// Events Manager and Audiences
// ---------------------------------------------------------------------------

/// "5 min ago" / "3 h ago" / "4 days ago" and a color for how fresh it is.
fn ago(ts: &str) -> (String, Color32) {
    let color = match library::minutes_since(ts) {
        None => gray(),
        Some(m) if m < 24 * 60 => green(),
        Some(m) if m < 7 * 24 * 60 => amber(),
        Some(_) => red(),
    };
    (library::ago_text(ts), color)
}

/// Date of a Meta time string or unix timestamp.
fn date_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
        Some(Value::String(s)) => s.get(..10).unwrap_or(s).to_string(),
        _ => String::new(),
    }
}

/// Link that shows an ad set in the main window, with its campaign and delivery
/// (ad set names often repeat across campaigns).
fn adset_link(ui: &mut Ui, ws: &Workspace, id: &str, acts: &mut Vec<Act>) {
    let Some(e) = ws.get(id) else {
        ui.label(RichText::new(id).color(gray()));
        return;
    };
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if ui.link(e.name()).on_hover_text("Show it in the main window").clicked() {
            acts.push(Act::Reveal(id.to_string()));
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let d = e.str("effective_status");
            if !d.is_empty() {
                ui.label(RichText::new(status::label(d)).color(status::color(d)).small());
            }
            if let Some(c) = ws.campaign_of(e) {
                ui.add(egui::Label::new(RichText::new(format!("in {}", ws.display_name(c))).color(gray()).small()).truncate());
            }
        });
    });
    ui.add_space(3.0);
}

fn copy_id(ui: &mut Ui, id: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(id).monospace().color(gray()));
        if ui.small_button("Copy ID").clicked() {
            ui.ctx().copy_text(id.to_string());
        }
    });
}

/// Refresh button and "downloaded …" line shared by both windows.
fn library_status(ui: &mut Ui, lib: &Library, busy: &Option<String>, acts: &mut Vec<Act>) {
    if ui.add_enabled(busy.is_none(), egui::Button::new("⟳ Refresh from Meta")).clicked() {
        acts.push(Act::LibRefresh);
    }
    match busy {
        Some(b) => {
            ui.add(egui::Spinner::new());
            ui.label(RichText::new(b).color(gray()).small());
        }
        None => {
            let t = lib.fetched_at.as_deref().map(|t| format!("downloaded {t}")).unwrap_or_else(|| "not downloaded yet".into());
            ui.label(RichText::new(t).color(gray()).small());
        }
    }
    for e in &lib.errors {
        ui.label(RichText::new(format!("could not read {e}")).color(amber()).small()).on_hover_text(e);
    }
}

/// One small bar per day.
fn day_bars(ui: &mut Ui, values: &[u64], days: &[String]) {
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(values.len() as f32 * 9.0, 18.0), Sense::hover());
    let p = ui.painter();
    for (i, v) in values.iter().enumerate() {
        let h = if *v == 0 { 1.0 } else { (*v as f32 / max as f32 * 16.0).max(2.0) };
        let x = rect.left() + i as f32 * 9.0;
        let color = if *v == 0 { gray().gamma_multiply(0.4) } else { blue() };
        p.rect_filled(egui::Rect::from_min_max(egui::pos2(x, rect.bottom() - h), egui::pos2(x + 7.0, rect.bottom())), 1.0, color);
    }
    resp.on_hover_text(days.iter().zip(values).map(|(d, v)| format!("{d}: {v}")).collect::<Vec<_>>().join("\n"));
}

fn events_pixels(ui: &mut Ui, ws: &Workspace, st: &mut EventsUi, acts: &mut Vec<Act>, h: f32) {
    let lib = &ws.library;
    if lib.pixels.is_empty() {
        ui.label(RichText::new("No pixels (datasets) in this account, or not downloaded yet: click Refresh.").color(gray()));
        return;
    }
    if st.pixel.as_ref().is_none_or(|p| !lib.pixels.iter().any(|x| text(x, "id") == *p)) {
        st.pixel = Some(text(&lib.pixels[0], "id"));
    }
    let usage = library::pixel_usage(ws);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(260.0);
            egui::ScrollArea::vertical().id_salt("px_list").max_height(h).show(ui, |ui| {
                for p in &lib.pixels {
                    let id = text(p, "id");
                    let name = text(p, "name");
                    // No .strong(): it would override the selection's text color (unreadable on a dark selection).
                    if ui.selectable_label(st.pixel.as_deref() == Some(id.as_str()), &name).clicked() {
                        st.pixel = Some(id.clone());
                    }
                    let (when, color) = ago(&text(p, "last_fired_time"));
                    ui.label(RichText::new(format!("● last event {when}")).color(color).small());
                    ui.add_space(4.0);
                }
            });
        });
        ui.separator();
        ui.vertical(|ui| {
            egui::ScrollArea::vertical().id_salt("px_detail").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                let Some(p) = st.pixel.as_ref().and_then(|id| lib.pixels.iter().find(|x| text(x, "id") == *id)) else { return };
                let id = text(p, "id");
                ui.heading(text(p, "name"));
                copy_id(ui, &id);
                egui::Grid::new("px_info").num_columns(2).spacing([14.0, 4.0]).show(ui, |ui| {
                    let (when, color) = ago(&text(p, "last_fired_time"));
                    ui.label("Last event");
                    ui.label(RichText::new(when).color(color));
                    ui.end_row();
                    ui.label("Created");
                    ui.label(date_of(p.get("creation_time")));
                    ui.end_row();
                    ui.label("Automatic advanced matching");
                    let on = p.get("enable_automatic_matching").and_then(Value::as_bool).unwrap_or(false);
                    let fields = p
                        .get("automatic_matching_fields")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
                        .unwrap_or_default();
                    ui.label(if on { format!("On ({fields})") } else { "Off".into() });
                    ui.end_row();
                    let cookie = text(p, "first_party_cookie_status");
                    if !cookie.is_empty() {
                        ui.label("First-party cookies");
                        ui.label(if cookie.contains("ENABLED") { "On" } else { "Off" });
                        ui.end_row();
                    }
                    if let Some(b) = p.get("owner_business").and_then(|b| b.get("name")).and_then(Value::as_str) {
                        ui.label("Business");
                        ui.label(b);
                        ui.end_row();
                    }
                });
                if p.get("is_unavailable").and_then(Value::as_bool).unwrap_or(false) {
                    ui.label(RichText::new("Meta reports this pixel as unavailable.").color(red()));
                }
                let stale = lib.stats.get(&id).is_none_or(|s| library::minutes_since(&s.fetched_at).is_none_or(|m| m > 60));
                if stale && !st.loading.contains(&id) && st.auto.insert(id.clone()) {
                    acts.push(Act::PixelStats(id.clone()));
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Event activity, last 7 days").strong());
                    let loading = st.loading.contains(&id);
                    let label = if lib.stats.contains_key(&id) { "⟳ Reload" } else { "Load from Meta" };
                    if ui.add_enabled(!loading, egui::Button::new(label)).clicked() {
                        acts.push(Act::PixelStats(id.clone()));
                    }
                    if loading {
                        ui.add(egui::Spinner::new());
                    }
                });
                if let Some(e) = st.errors.get(&id) {
                    ui.label(RichText::new(e).color(red()).small());
                }
                match lib.stats.get(&id) {
                    None => {
                        ui.label(RichText::new("Not loaded. The counts come straight from Meta, a few hours behind.").color(gray()).small());
                    }
                    Some(s) if s.daily.is_empty() => {
                        ui.label(RichText::new(format!("No events in the last 7 days (checked {}).", s.fetched_at)).color(amber()));
                    }
                    Some(s) => {
                        ui.label(RichText::new(format!("Loaded {} · Meta's counts lag a few hours", s.fetched_at)).color(gray()).small());
                        let mut events: Vec<(&String, &Vec<u64>)> = s.daily.iter().collect();
                        events.sort_by_key(|(e, _)| std::cmp::Reverse(s.total(e)));
                        egui::Grid::new("px_events").num_columns(4).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                            ui.strong("Event");
                            ui.strong("Last 24 h");
                            ui.strong("Day by day");
                            ui.strong("7 days");
                            ui.end_row();
                            for (event, row) in events {
                                ui.label(event);
                                ui.label(s.last_24h.get(event).copied().unwrap_or(0).to_string());
                                day_bars(ui, row, &s.days);
                                ui.label(s.total(event).to_string());
                                ui.end_row();
                            }
                        });
                    }
                }
                ui.separator();
                ui.label(RichText::new("Ad sets optimizing on this pixel").strong());
                match usage.get(&id) {
                    None => {
                        ui.label(RichText::new("None of the downloaded ad sets.").color(gray()));
                    }
                    Some(list) => {
                        let mut by_event: std::collections::BTreeMap<&str, Vec<&str>> = Default::default();
                        for (adset, event) in list {
                            by_event.entry(event.as_str()).or_default().push(adset.as_str());
                        }
                        // Short lists start open.
                        let open = list.len() <= 15;
                        for (event, adsets) in by_event {
                            egui::CollapsingHeader::new(format!("{} · {} ad set(s)", library::pretty_event(event), adsets.len()))
                                .id_salt(("px_use", &id, event))
                                .default_open(open)
                                .show(ui, |ui| {
                                for a in adsets {
                                    adset_link(ui, ws, a, acts);
                                }
                            });
                        }
                    }
                }
                let convs: Vec<&crate::model::Obj> =
                    lib.conversions.iter().filter(|c| c.get("pixel").and_then(|p| p.get("id")).and_then(Value::as_str) == Some(id.as_str())).collect();
                if !convs.is_empty() {
                    ui.separator();
                    ui.label(RichText::new("Custom conversions on this pixel").strong());
                    for c in convs {
                        if ui.link(text(c, "name")).clicked() {
                            st.tab = 1;
                            st.conversion = Some(text(c, "id"));
                            st.new_conv = None;
                        }
                    }
                }
            });
        });
    });
}

fn events_conversions(ui: &mut Ui, ws: &Workspace, st: &mut EventsUi, acts: &mut Vec<Act>, h: f32, busy: bool) {
    let lib = &ws.library;
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(260.0);
            if ui.add_enabled(!busy && !lib.pixels.is_empty(), egui::Button::new("➕ New custom conversion")).clicked() {
                st.new_conv = Some(NewConversion {
                    pixel: lib.pixels.first().map(|p| text(p, "id")).unwrap_or_default(),
                    event: "PageView".into(),
                    category: "LEAD".into(),
                    ..Default::default()
                });
                st.conversion = None;
            }
            ui.add_space(4.0);
            egui::ScrollArea::vertical().id_salt("cc_list").max_height(h - 30.0).show(ui, |ui| {
                if lib.conversions.is_empty() {
                    ui.label(RichText::new("No custom conversions.").color(gray()));
                }
                for c in &lib.conversions {
                    let id = text(c, "id");
                    if ui.selectable_label(st.conversion.as_deref() == Some(id.as_str()), text(c, "name")).clicked() {
                        st.conversion = Some(id.clone());
                        st.new_conv = None;
                    }
                    let (when, color) = ago(&text(c, "last_fired_time"));
                    let archived = if c.get("is_archived").and_then(Value::as_bool).unwrap_or(false) { " · archived" } else { "" };
                    ui.label(RichText::new(format!("{} · {when}{archived}", library::pretty_event(&text(c, "custom_event_type")))).color(color).small());
                    ui.add_space(4.0);
                }
            });
        });
        ui.separator();
        ui.vertical(|ui| {
            egui::ScrollArea::vertical().id_salt("cc_detail").max_height(h).auto_shrink([false, false]).show(ui, |ui| {
                if let Some(form) = st.new_conv.as_mut() {
                    ui.heading("New custom conversion");
                    egui::Grid::new("cc_form").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                        ui.label("Name");
                        ui.add(TextEdit::singleline(&mut form.name).desired_width(280.0));
                        ui.end_row();
                        ui.label("Pixel");
                        egui::ComboBox::from_id_salt("cc_pixel").selected_text(lib.pixel_name(&form.pixel)).show_ui(ui, |ui| {
                            for p in &lib.pixels {
                                ui.selectable_value(&mut form.pixel, text(p, "id"), text(p, "name"));
                            }
                        });
                        ui.end_row();
                        ui.label("Event");
                        ui.horizontal(|ui| {
                            ui.add(TextEdit::singleline(&mut form.event).desired_width(170.0));
                            ui.menu_button("Standard ▾", |ui| {
                                for e in library::STANDARD_EVENTS {
                                    if ui.button(*e).clicked() {
                                        form.event = e.to_string();
                                        ui.close();
                                    }
                                }
                            });
                        });
                        ui.end_row();
                        ui.label("URL contains");
                        ui.add(TextEdit::singleline(&mut form.url).hint_text("optional, e.g. /obrigado").desired_width(280.0));
                        ui.end_row();
                        ui.label("Category");
                        egui::ComboBox::from_id_salt("cc_cat").selected_text(form.category.clone()).show_ui(ui, |ui| {
                            for c in library::CONVERSION_CATEGORIES {
                                ui.selectable_value(&mut form.category, c.to_string(), *c);
                            }
                        });
                        ui.end_row();
                        ui.label("Default value");
                        ui.add(TextEdit::singleline(&mut form.value).hint_text(format!("optional, in {}", ws.account.currency)).desired_width(120.0));
                        ui.end_row();
                    });
                    let rule = library::conversion_rule(form.event.trim(), &form.url);
                    ui.label(RichText::new(format!("Counts: {}", library::describe_conversion_rule(&rule.to_string()))).color(gray()));
                    ui.label(RichText::new("Creates the conversion on Meta right away.").color(amber()).small());
                    let mut cancel = false;
                    ui.horizontal(|ui| {
                        let ok = !form.name.trim().is_empty() && !form.pixel.is_empty() && !form.event.trim().is_empty() && !busy;
                        if ui.add_enabled(ok, egui::Button::new(RichText::new("Create").strong())).clicked() {
                            acts.push(Act::LibOp(LibOp::Conversion {
                                name: form.name.trim().to_string(),
                                pixel: form.pixel.clone(),
                                category: form.category.clone(),
                                rule,
                                default_value: Some(form.value.trim().replace(',', ".")).filter(|v| !v.is_empty()),
                            }));
                        }
                        cancel = ui.button("Cancel").clicked();
                    });
                    if cancel {
                        st.new_conv = None;
                    }
                    return;
                }
                let Some(c) = st.conversion.as_ref().and_then(|id| lib.conversions.iter().find(|c| text(c, "id") == *id)) else {
                    ui.label(RichText::new("Select a custom conversion, or create one.").color(gray()));
                    return;
                };
                let id = text(c, "id");
                ui.heading(text(c, "name"));
                copy_id(ui, &id);
                egui::Grid::new("cc_info").num_columns(2).spacing([14.0, 4.0]).show(ui, |ui| {
                    ui.label("Category");
                    ui.label(library::pretty_event(&text(c, "custom_event_type")));
                    ui.end_row();
                    ui.label("Pixel");
                    ui.label(c.get("pixel").and_then(|p| p.get("name")).and_then(Value::as_str).unwrap_or(""));
                    ui.end_row();
                    ui.label("Counts");
                    ui.label(library::describe_conversion_rule(&text(c, "rule")));
                    ui.end_row();
                    ui.label("Last event");
                    let (when, color) = ago(&text(c, "last_fired_time"));
                    ui.label(RichText::new(when).color(color));
                    ui.end_row();
                    ui.label("Created");
                    ui.label(date_of(c.get("creation_time")));
                    ui.end_row();
                    if let Some(v) = c.get("default_conversion_value").filter(|v| !v.is_null()) {
                        ui.label("Default value");
                        ui.label(v.to_string());
                        ui.end_row();
                    }
                });
                egui::CollapsingHeader::new("Rule (JSON)").id_salt(("cc_rule", &id)).show(ui, |ui| {
                    ui.label(RichText::new(text(c, "rule")).monospace().small());
                });
                let users: Vec<&crate::model::Entity> = ws
                    .of_kind(Kind::AdSet)
                    .filter(|s| s.get("promoted_object").and_then(|p| p.get("custom_conversion_id")).map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())) == Some(id.clone()))
                    .collect();
                egui::CollapsingHeader::new(RichText::new(format!("Used as the optimization event by {} ad set(s)", users.len())).strong())
                    .id_salt(("cc_users", &id))
                    .default_open(users.len() <= 15)
                    .show(ui, |ui| {
                        for s in users {
                            adset_link(ui, ws, &s.id, acts);
                        }
                    });
                ui.separator();
                rename_and_delete(ui, &id, &text(c, "name"), &mut st.rename, &mut st.confirm_delete, acts, busy, 0);
            });
        });
    });
}

/// Rename (Save) and Delete (two steps) for a library object; both apply on Meta.
#[expect(clippy::too_many_arguments, reason = "the rename and delete state lives in each window's own struct; both windows share this")]
fn rename_and_delete(
    ui: &mut Ui,
    id: &str,
    name: &str,
    rename: &mut Option<(String, String)>,
    confirm: &mut Option<String>,
    acts: &mut Vec<Act>,
    busy: bool,
    used_by: usize,
) {
    let mut cancel_rename = false;
    match rename {
        Some((rid, new_name)) if rid == id => {
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(new_name).desired_width(260.0));
                if ui.add_enabled(!busy && !new_name.trim().is_empty(), egui::Button::new("Save")).clicked() {
                    acts.push(Act::LibOp(LibOp::Rename { id: id.to_string(), name: new_name.trim().to_string() }));
                }
                cancel_rename = ui.button("Cancel").clicked();
            });
        }
        _ => {
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy, egui::Button::new("Rename…")).clicked() {
                    *rename = Some((id.to_string(), name.to_string()));
                }
                if confirm.as_deref() != Some(id) && ui.add_enabled(!busy, egui::Button::new(RichText::new("Delete…").color(red()))).clicked() {
                    *confirm = Some(id.to_string());
                }
            });
        }
    }
    if cancel_rename {
        *rename = None;
    }
    if confirm.as_deref() == Some(id) {
        let warn = if used_by > 0 { format!(" It is used by {used_by} downloaded ad set(s).") } else { String::new() };
        ui.label(RichText::new(format!("Delete “{name}” on Meta? This cannot be undone.{warn}")).color(red()));
        ui.horizontal(|ui| {
            if ui.add_enabled(!busy, egui::Button::new(RichText::new("Yes, delete").color(red()))).clicked() {
                acts.push(Act::LibOp(LibOp::Delete { id: id.to_string() }));
            }
            if ui.button("Cancel").clicked() {
                *confirm = None;
            }
        });
    }
    ui.label(RichText::new("Renaming and deleting apply on Meta right away.").color(gray()).small());
}

fn audiences_table(ui: &mut Ui, rows: &[&crate::model::Obj], usage: &HashMap<String, library::AudienceUsage>, st: &mut AudiencesUi, h: f32) {
    st.hover.start(ui, 22.0);
    TableBuilder::new(ui)
        .id_salt("aud_table")
        .striped(true)
        .resizable(true)
        .sense(Sense::click())
        .max_scroll_height(h - 30.0)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::initial(250.0).at_least(120.0).clip(true))
        .column(Column::initial(95.0).clip(true))
        .column(Column::initial(105.0).clip(true))
        .column(Column::initial(105.0).clip(true))
        .column(Column::remainder().at_least(70.0))
        .header(22.0, |mut hd| {
            for (i, t) in ["Name", "Type", "Size", "Status", "Used in"].into_iter().enumerate() {
                hd.col(|ui| {
                    let arrow = match st.sort {
                        Some((c, false)) if c == i => " ↑",
                        Some((c, true)) if c == i => " ↓",
                        _ => "",
                    };
                    let r = ui
                        .add(egui::Label::new(RichText::new(format!("{t}{arrow}")).strong()).sense(Sense::click()))
                        .on_hover_text("Sort (click again to reverse, a third time for Meta's order)");
                    if r.clicked() {
                        // Sizes and usage start with the largest; text starts A to Z.
                        let numeric = matches!(i, 2 | 4);
                        st.sort = match st.sort {
                            Some((c, d)) if c == i && d == numeric => Some((i, !d)),
                            Some((c, _)) if c == i => None,
                            _ => Some((i, numeric)),
                        };
                    }
                });
            }
        })
        .body(|body| {
            body.rows(22.0, rows.len(), |mut row| {
                let a = rows[row.index()];
                let id = text(a, "id");
                row.set_selected(st.selected.as_deref() == Some(id.as_str()));
                row.set_hovered(st.hover.is(row.index()));
                let mut clicked = false;
                row.col(|ui| {
                    // Clickable, so screen readers and UI Automation can pick the row too.
                    clicked = ui.add(egui::Label::new(text(a, "name")).truncate().selectable(false).sense(Sense::click())).clicked();
                });
                row.col(|ui| {
                    ui.label(library::audience_type(a));
                });
                row.col(|ui| {
                    ui.label(library::audience_size(a));
                });
                let (status, long) = library::audience_status(a);
                let selected = st.selected.as_deref() == Some(id.as_str());
                row.col(|ui| {
                    // On the selection highlight the plain text color reads better.
                    let color = cell_color(ui, match status.as_str() {
                        _ if selected => ui.visuals().strong_text_color(),
                        "Ready" | "Ready, filling" => green(),
                        "" => gray(),
                        _ => amber(),
                    });
                    let r = ui.add(egui::Label::new(RichText::new(&status).color(color)).truncate().selectable(false));
                    if !long.is_empty() {
                        r.on_hover_text(long);
                    }
                });
                let used = usage.get(&id).map(|u| match (u.included.len(), u.excluded.len()) {
                    (0, 0) => String::new(),
                    (i, 0) => format!("{i} incl"),
                    (0, e) => format!("{e} excl"),
                    (i, e) => format!("{i} incl · {e} excl"),
                });
                row.col(|ui| {
                    ui.label(used.unwrap_or_default());
                });
                st.hover.check(row.index(), &row.response());
                if clicked || row.response().clicked() {
                    st.selected = Some(id);
                    st.new = None;
                }
            });
        });
    st.hover.finish(ui.ctx());
}

#[expect(clippy::too_many_arguments, reason = "draws one audience from several parts of the window state")]
fn audience_details(
    ui: &mut Ui,
    ws: &Workspace,
    a: &crate::model::Obj,
    usage: &HashMap<String, library::AudienceUsage>,
    selected_adsets: usize,
    st: &mut AudiencesUi,
    acts: &mut Vec<Act>,
    busy: bool,
) {
    let lib = &ws.library;
    let id = text(a, "id");
    let name = text(a, "name");
    let kind = library::audience_type(a);
    ui.heading(&name);
    copy_id(ui, &id);
    egui::Grid::new("aud_info").num_columns(2).spacing([14.0, 4.0]).show(ui, |ui| {
        ui.label("Type");
        ui.label(kind);
        ui.end_row();
        ui.label("Size");
        ui.label(library::audience_size(a));
        ui.end_row();
        let (status, _) = library::audience_status(a);
        if !status.is_empty() {
            ui.label("Status");
            ui.label(status);
            ui.end_row();
        }
        if let Some(d) = a.get("retention_days").and_then(Value::as_i64).filter(|d| *d > 0) {
            ui.label("Keeps people for");
            ui.label(format!("{d} days"));
            ui.end_row();
        }
        if let Some(l) = library::describe_lookalike(a, lib) {
            ui.label("Lookalike");
            ui.label(l);
            ui.end_row();
        }
        ui.label("Created");
        ui.label(date_of(a.get("time_created")));
        ui.end_row();
        ui.label("Updated");
        ui.label(date_of(a.get("time_updated")));
        ui.end_row();
    });
    let (_, long) = library::audience_status(a);
    if !long.is_empty() {
        ui.label(RichText::new(long).color(gray()).small());
    }
    if st.loading.contains(&id) {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new());
            ui.label(RichText::new("Loading the rule from Meta…").color(gray()).small());
        });
    } else if let Some(e) = st.errors.get(&id).cloned() {
        let mut retry = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Could not load the rule: {e}")).color(amber()).small());
            retry = ui.small_button("Retry").clicked();
        });
        if retry {
            st.errors.remove(&id);
            acts.push(Act::AudienceDetails(id.clone()));
        }
    }
    for line in library::describe_audience_rule(a, lib, &ws.pages) {
        ui.label(line);
    }
    let desc = text(a, "description");
    if !desc.is_empty() {
        ui.label(RichText::new(desc).italics());
    }
    if kind == "Saved" {
        egui::CollapsingHeader::new("Targeting (JSON)").id_salt(("saved_t", &id)).show(ui, |ui| {
            let t = a.get("targeting").map(|t| serde_json::to_string_pretty(t).unwrap_or_default()).unwrap_or_default();
            ui.label(RichText::new(t).monospace().small());
        });
    }
    ui.separator();
    let u = usage.get(&id).cloned().unwrap_or_default();
    if kind != "Saved" {
        ui.label(RichText::new("Use in ad sets").strong());
        for (label, list) in [("Included in", &u.included), ("Excluded from", &u.excluded)] {
            if !list.is_empty() {
                ui.label(format!("{label} {} ad set(s):", list.len()));
                for s in list.iter() {
                    adset_link(ui, ws, s, acts);
                }
            }
        }
        ui.label(RichText::new(format!("{selected_adsets} ad set(s) selected in the main window")).color(gray()));
        ui.horizontal(|ui| {
            let on = selected_adsets > 0;
            for (label, mode) in [("Include", AudienceUse::Include), ("Exclude", AudienceUse::Exclude), ("Remove", AudienceUse::Remove)] {
                if ui.add_enabled(on, egui::Button::new(label)).on_disabled_hover_text(format!("Select ad sets in the main window (Ad sets tab, {}/Shift+click)", keys::CLICK_MOD)).clicked() {
                    acts.push(Act::AudienceUse { id: id.clone(), name: name.clone(), mode });
                }
            }
        });
        ui.label(RichText::new("These change the ad sets' targeting locally: check and push them like any edit.").color(gray()).small());
        ui.separator();
    }
    if kind == "Saved" {
        ui.label(RichText::new("Meta's API can read saved audiences but not change them: edit this one in Ads Manager.").color(gray()).small());
        return;
    }
    rename_and_delete(ui, &id, &name, &mut st.rename, &mut st.confirm_delete, acts, busy, u.included.len() + u.excluded.len());
}

fn audience_form(ui: &mut Ui, ws: &Workspace, st: &mut AudiencesUi, acts: &mut Vec<Act>, busy: bool) {
    let lib = &ws.library;
    let Some(form) = st.new.as_mut() else { return };
    let mut cancel = false;
    match form {
        NewAudience::Website { name, pixel, who, event, url, days, prefill } => {
            ui.heading("New website audience");
            egui::Grid::new("aud_web").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Name");
                ui.add(TextEdit::singleline(name).desired_width(280.0));
                ui.end_row();
                ui.label("Pixel");
                egui::ComboBox::from_id_salt("aud_px").selected_text(lib.pixel_name(pixel)).show_ui(ui, |ui| {
                    for p in &lib.pixels {
                        ui.selectable_value(pixel, text(p, "id"), text(p, "name"));
                    }
                });
                ui.end_row();
                ui.label("People who");
                ui.vertical(|ui| {
                    ui.radio_value(who, 0, "triggered an event");
                    ui.radio_value(who, 1, "visited any page");
                });
                ui.end_row();
                if *who == 0 {
                    ui.label("Event");
                    ui.horizontal(|ui| {
                        ui.add(TextEdit::singleline(event).desired_width(170.0));
                        ui.menu_button("Standard ▾", |ui| {
                            for e in library::STANDARD_EVENTS {
                                if ui.button(*e).clicked() {
                                    *event = e.to_string();
                                    ui.close();
                                }
                            }
                        });
                    });
                    ui.end_row();
                }
                ui.label("URL contains");
                ui.add(TextEdit::singleline(url).hint_text("optional").desired_width(280.0));
                ui.end_row();
                ui.label("In the last");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(days).range(1..=180));
                    ui.label("days");
                });
                ui.end_row();
                ui.label("");
                ui.checkbox(prefill, "Include people from before today");
                ui.end_row();
            });
            let ev = if *who == 0 { event.trim().to_string() } else { String::new() };
            let preview = serde_json::json!({ "rule": library::website_rule(pixel, &ev, url, *days) });
            for line in library::describe_audience_rule(preview.as_object().unwrap(), lib, &ws.pages) {
                ui.label(RichText::new(line).color(gray()));
            }
            let ok = !name.trim().is_empty() && !pixel.is_empty() && (*who == 1 || !ev.is_empty()) && !busy;
            ui.label(RichText::new("Creates the audience on Meta right away.").color(amber()).small());
            ui.horizontal(|ui| {
                if ui.add_enabled(ok, egui::Button::new(RichText::new("Create").strong())).clicked() {
                    acts.push(Act::LibOp(LibOp::Website {
                        name: name.trim().to_string(),
                        pixel: pixel.clone(),
                        event: ev.clone(),
                        url_contains: url.trim().to_string(),
                        days: *days,
                        prefill: *prefill,
                    }));
                }
                cancel = ui.button("Cancel").clicked();
            });
        }
        NewAudience::Lookalike { name, origin, country, percent } => {
            ui.heading("New lookalike audience");
            let sources: Vec<&crate::model::Obj> =
                lib.audiences.iter().filter(|a| !matches!(library::audience_type(a), "Lookalike" | "Saved")).collect();
            if sources.is_empty() {
                ui.label(RichText::new("A lookalike needs a source audience (website, customer list, engagement…). There is none yet.").color(amber()));
            }
            let source_name = lib.audience(origin).map(|a| text(a, "name")).unwrap_or_else(|| "— choose —".into());
            egui::Grid::new("aud_lal").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Source");
                egui::ComboBox::from_id_salt("aud_src").selected_text(model::truncate(&source_name, 40)).width(280.0).show_ui(ui, |ui| {
                    for a in &sources {
                        ui.selectable_value(origin, text(a, "id"), format!("{} · {}", text(a, "name"), library::audience_size(a)));
                    }
                });
                ui.end_row();
                ui.label("Country");
                ui.add(TextEdit::singleline(country).desired_width(50.0));
                ui.end_row();
                ui.label("Size");
                ui.add(egui::Slider::new(percent, 1..=10).suffix("%"));
                ui.end_row();
                ui.label("Name");
                ui.add(TextEdit::singleline(name).hint_text(format!("Lookalike ({}, {}%) - {}", country.trim().to_uppercase(), percent, source_name)).desired_width(280.0));
                ui.end_row();
            });
            let final_name = if name.trim().is_empty() {
                format!("Lookalike ({}, {}%) - {}", country.trim().to_uppercase(), percent, source_name)
            } else {
                name.trim().to_string()
            };
            let ok = lib.audience(origin).is_some() && country.trim().len() == 2 && !busy;
            ui.label(RichText::new("Creates the audience on Meta right away. Meta takes a few hours to fill it.").color(amber()).small());
            ui.horizontal(|ui| {
                if ui.add_enabled(ok, egui::Button::new(RichText::new("Create").strong())).clicked() {
                    acts.push(Act::LibOp(LibOp::Lookalike {
                        name: final_name.clone(),
                        origin: origin.clone(),
                        country: country.trim().to_uppercase(),
                        percent: *percent,
                    }));
                }
                cancel = ui.button("Cancel").clicked();
            });
        }
        NewAudience::CustomerList { name, description, file, preview } => {
            ui.heading("New customer list");
            egui::Grid::new("aud_cl").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Name");
                ui.add(TextEdit::singleline(name).desired_width(280.0));
                ui.end_row();
                ui.label("Description");
                ui.add(TextEdit::singleline(description).hint_text("optional").desired_width(280.0));
                ui.end_row();
                ui.label("File");
                ui.horizontal(|ui| {
                    if ui.button("Choose CSV…").clicked()
                        && let Some(p) = rfd::FileDialog::new().add_filter("CSV / TSV", &["csv", "tsv", "txt"]).pick_file()
                    {
                        *preview = Some(library::preview_customer_csv(&p, &ws.account.currency).map_err(|e| format!("{e:#}")));
                        *file = Some(p);
                    }
                    if let Some(f) = file {
                        ui.label(RichText::new(f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).color(gray()));
                    }
                });
                ui.end_row();
            });
            ui.label(
                RichText::new(
                    "Columns are recognized by name: email/e-mail, phone/telefone/celular/whatsapp, nome/first_name, sobrenome/last_name. \
                     Every value is normalized and hashed (SHA-256) on this computer; Meta only receives the hashes.",
                )
                .color(gray())
                .small(),
            );
            match preview {
                Some(Ok(list)) => {
                    ui.label(RichText::new(format!(
                        "{} people ready ({} rows without a valid email or phone skipped) · {}",
                        list.rows.len(),
                        list.skipped,
                        list.schema.join(", ")
                    ))
                    .color(green()));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e.as_str()).color(red()));
                }
                None => {}
            }
            let ready = matches!(preview, Some(Ok(_)));
            ui.label(RichText::new("Creates the audience and uploads the hashes to Meta right away.").color(amber()).small());
            ui.horizontal(|ui| {
                if ui.add_enabled(ready && !name.trim().is_empty() && !busy, egui::Button::new(RichText::new("Create and upload").strong())).clicked()
                    && let Some(Ok(list)) = preview
                {
                    acts.push(Act::LibOp(LibOp::CustomerList { name: name.trim().to_string(), description: description.trim().to_string(), list: list.clone() }));
                }
                cancel = ui.button("Cancel").clicked();
            });
        }
    }
    if cancel {
        st.new = None;
    }
}

/// "2027-01-12 (in 60 days)" or "never".
fn expiry_text(ts: Option<i64>) -> String {
    let Some(ts) = ts else { return "never".into() };
    let Some(t) = chrono::DateTime::from_timestamp(ts, 0) else { return ts.to_string() };
    let days = (ts - chrono::Utc::now().timestamp()) / 86_400;
    let when = t.with_timezone(&chrono::Local).format("%Y-%m-%d");
    if days < 0 { format!("{when} (expired)") } else { format!("{when} (in {days} days)") }
}

fn cta_label(cta: &str) -> String {
    let t = cta.replace('_', " ").to_lowercase();
    let mut c = t.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn link_domain(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or("").trim_start_matches("www.").to_uppercase()
}

/// A feed-style mock of the ad: page, primary text, media, headline, CTA. Then
/// buttons that open Meta's real preview in the browser.
#[expect(clippy::too_many_arguments, reason = "the card shows the ad, its creative and its media")]
fn preview_card(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    cr: &Entity,
    skin: Option<&Skin>,
    thumbs: &mut Thumbs,
    sel: &mut HashMap<String, usize>,
    on_instagram: &mut bool,
    acts: &mut Vec<Act>,
) {
    let media = view::creative_media(ws, cr);
    let width = ui.available_width().min(400.0);
    let inner = width - 22.0;
    let texts = |slot| edit::get_texts(&cr.local, slot);
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(8.0)
        .inner_margin(10.0)
        .show(ui, |ui| {
            ui.set_width(inner);
            // Who the ad runs as: its page on Facebook, its Instagram account on Instagram.
            ui.horizontal(|ui| {
                let (name, picture) = view::identity(ws, cr, *on_instagram);
                avatar(ui, thumbs, picture.as_ref(), &name, 30.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(name).strong());
                    ui.label(RichText::new("Sponsored").small().color(gray()));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                    ui.selectable_value(on_instagram, true, "Instagram");
                    ui.selectable_value(on_instagram, false, "Facebook");
                });
            });
            // Primary text
            let body = texts(TextSlot::PrimaryText);
            if let Some(b) = body.first() {
                ui.add(egui::Label::new(model::truncate(b, 320)).wrap());
                if body.len() > 1 {
                    ui.label(RichText::new(format!("+{} other primary text(s)", body.len() - 1)).small().color(gray()));
                }
            }
            ui.add_space(4.0);
            // Media
            if media.is_empty() {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(inner, inner * 0.4), Sense::hover());
                ui.painter().rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "No image", egui::FontId::proportional(13.0), gray());
            } else {
                let idx = sel.get(&cr.id).copied().unwrap_or(0).min(media.len() - 1);
                media_box(ui, thumbs, &media[idx], inner);
                if media.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        for (i, m) in media.iter().enumerate() {
                            if square_thumb(ui, thumbs, m, 44.0, i == idx).clicked() {
                                sel.insert(cr.id.clone(), i);
                            }
                        }
                    });
                    ui.label(
                        RichText::new(format!("{} of {} · Meta picks the image/video per placement", idx + 1, media.len()))
                            .small()
                            .color(gray()),
                    );
                }
            }
            ui.add_space(4.0);
            // Footer: domain, headline, description, CTA
            let link = texts(TextSlot::Link).into_iter().next().unwrap_or_default();
            let headline = texts(TextSlot::Headline).into_iter().next().unwrap_or_default();
            let desc = texts(TextSlot::Description).into_iter().next().unwrap_or_default();
            let cta = texts(TextSlot::CallToAction).into_iter().next().unwrap_or_default();
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_max_width(inner - 120.0);
                    if !link.is_empty() {
                        ui.label(RichText::new(link_domain(&link)).small().color(gray()));
                    }
                    if !headline.is_empty() {
                        ui.add(egui::Label::new(RichText::new(model::truncate(&headline, 80)).strong()).wrap());
                    }
                    if !desc.is_empty() {
                        ui.add(egui::Label::new(RichText::new(model::truncate(&desc.replace('\n', " "), 90)).small().color(gray())).wrap());
                    }
                });
                if !cta.is_empty() && cta != "NO_BUTTON" {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let _ = ui.add(egui::Button::new(cta_label(&cta)).sense(Sense::hover()));
                    });
                }
            });
        });
    // Meta's own rendering, in the browser.
    ui.horizontal(|ui| {
        theme::menu_button(ui, skin, "Meta's preview", BtnKind::Quiet, false, |ui| {
            for (label, format) in sync::PREVIEW_FORMATS {
                if ui.button(*label).clicked() {
                    acts.push(Act::MetaPreview(e.id.clone(), format));
                    ui.close();
                }
            }
        })
        .on_hover_text("Open Meta's own rendering of this ad in your browser: Facebook feed, Instagram feed, Stories or Reels");
    });
    if cr.is_new() || cr.is_modified() {
        ui.label(RichText::new("Shows your edited version (not uploaded yet).").small().color(amber()));
    }
}

fn links(ui: &mut Ui, cr: &Entity) {
    ui.horizontal_wrapped(|ui| {
        if let Some(u) = cr.get("thumbnail_url").and_then(Value::as_str) {
            ui.hyperlink_to("Thumbnail ↗", u);
        }
        if let Some(u) = cr.get("instagram_permalink_url").and_then(Value::as_str) {
            ui.hyperlink_to("Instagram post ↗", u);
        }
        if let Some(p) = cr.get("effective_object_story_id").and_then(Value::as_str) {
            ui.hyperlink_to("Facebook post ↗", format!("https://www.facebook.com/{p}"));
        }
    });
}

#[cfg(test)]
mod tests {
    /// The logo reaches the windows whole: 64 px, see-through corners, a solid tile.
    #[test]
    fn window_icon_is_the_logo() {
        let icon = super::app_icon();
        assert_eq!((icon.width, icon.height), (64, 64));
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        let px = |x: usize, y: usize| &icon.rgba[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
        assert_eq!(px(0, 0)[3], 0, "rounded corner");
        assert_eq!(px(32, 56)[3], 255, "solid tile");
        let [r, g, b, _] = px(32, 56) else { unreachable!() };
        assert!(b > r && b > g, "blue tile, got {r} {g} {b}");
    }

    /// A tree entry takes the width the tree has: widening the tree shows more of a long
    /// name (cut at a fixed number of letters, it left the extra width empty), and the
    /// entry never runs past the tree's edge.
    #[test]
    fn tree_names_follow_the_tree_width() {
        use eframe::egui;
        let ctx = egui::Context::default();
        let name = "[GYN] Conversão | Leads Formulário Instantâneo | Público Frio Interesses | Nov 2026";
        let entry_width = |tree: f32| {
            let mut width = 0.0;
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.allocate_ui(egui::vec2(tree, 100.0), |ui| {
                    let count = egui::text::LayoutJob::single_section("  (12)".into(), egui::TextFormat::default());
                    width = ui.add(super::tree_entry(false, name, Some(count.into()))).rect.width();
                });
            });
            // No renderer here to take the font texture.
            out.textures_delta.clear();
            width
        };
        let (narrow, wide) = (entry_width(200.0), entry_width(420.0));
        assert!(narrow <= 200.5 && wide <= 420.5, "past the tree's edge: {narrow}, {wide}");
        assert!(wide > narrow + 150.0, "a wider tree shows more of the name: {narrow} → {wide}");
    }

    /// One headless frame of `draw` with these input events: what `draw` returned, and the
    /// frame's output (with the accessibility tree, to find widgets).
    fn frame<T>(
        ctx: &eframe::egui::Context,
        events: Vec<eframe::egui::Event>,
        draw: &mut impl FnMut(&mut eframe::egui::Ui) -> T,
    ) -> (T, eframe::egui::FullOutput) {
        let mut result = None;
        let mut out = ctx.run_ui(eframe::egui::RawInput { events, ..Default::default() }, |ui| result = Some(draw(ui)));
        // No renderer here to take the font texture.
        out.textures_delta.clear();
        (result.expect("drawn"), out)
    }

    /// The middle of the widget labelled `label`, and whether it is enabled.
    fn widget(out: &eframe::egui::FullOutput, label: &str) -> (eframe::egui::Pos2, bool) {
        let tree = out.platform_output.accesskit_update.as_ref().expect("accessibility is on");
        let (_, node) = tree.nodes.iter().find(|(_, n)| n.label() == Some(label)).unwrap_or_else(|| panic!("no widget {label:?}"));
        let r = node.bounds().expect("laid out");
        (eframe::egui::pos2(((r.x0 + r.x1) / 2.0) as f32, ((r.y0 + r.y1) / 2.0) as f32), !node.is_disabled())
    }

    /// A click at `at`: a frame with the press, then one with the release. Returns what
    /// `draw` returned on the release, when the click lands.
    fn click<T>(ctx: &eframe::egui::Context, at: eframe::egui::Pos2, draw: &mut impl FnMut(&mut eframe::egui::Ui) -> T) -> T {
        use eframe::egui;
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        frame(ctx, vec![egui::Event::PointerMoved(at), button(true)], draw);
        frame(ctx, vec![button(false)], draw).0
    }

    /// Whether the frame has a widget labelled `label`.
    fn has(out: &eframe::egui::FullOutput, label: &str) -> bool {
        out.platform_output.accesskit_update.as_ref().is_some_and(|t| t.nodes.iter().any(|(_, n)| n.label() == Some(label)))
    }

    /// The connect card at one step of the login, to draw in a test frame.
    fn card<'a>(step: super::LoginStep<'a>, input: &'a mut String, busy: bool) -> impl FnMut(&mut eframe::egui::Ui) -> Option<super::CardAct> + 'a {
        move |ui| super::connect_card(ui, None, "Offline Ads Editor", step, "https://login.example/", &mut *input, busy)
    }

    /// The connect card stays inside the welcome window, also a narrow one, at every step of
    /// the login: its rows wrap instead of running past the edge.
    #[test]
    fn connect_card_fits_the_window() {
        use super::LoginStep;
        use eframe::egui;
        let ctx = egui::Context::default();
        let error = "The Facebook login did not finish: Meta said the user cancelled the login before approving the app";
        for width in [640.0, 360.0] {
            for step in [LoginStep::Off, LoginStep::Ready(None), LoginStep::Ready(Some(error)), LoginStep::Waiting(125), LoginStep::Finishing] {
                let mut input = String::new();
                let (used, _) = frame(&ctx, vec![], &mut |ui| {
                    ui.allocate_ui(egui::vec2(width, 600.0), |ui| {
                        card(step, &mut input, false)(ui);
                        ui.min_rect().width()
                    })
                    .inner
                });
                assert!(used <= width + 0.5, "{used} px wide in a {width} px window");
            }
        }
    }

    /// The card's buttons: the login starts from its button and, while it waits, opens
    /// again or stops; the token page opens at any time (it is the main button when there
    /// is no Meta app); a pasted token can be saved or used once it looks like one, and not
    /// while another token is being checked.
    #[test]
    fn connect_card_buttons() {
        use super::{CardAct, LoginStep};
        let ctx = eframe::egui::Context::default();
        ctx.enable_accesskit();
        let mut input = String::new();
        let ready = LoginStep::Ready(None);

        let (act, out) = frame(&ctx, vec![], &mut card(ready, &mut input, false));
        assert_eq!(act, None);
        let (log_in, enabled) = widget(&out, "Log in with Facebook");
        assert!(enabled);
        assert!(!widget(&out, "Save & use").1 && !widget(&out, "Use this session").1, "nothing pasted yet");
        assert_eq!(click(&ctx, log_in, &mut card(ready, &mut input, false)), Some(CardAct::LogIn));
        let (_, out) = frame(&ctx, vec![], &mut card(ready, &mut input, false));
        let page = widget(&out, "token page").0;
        assert_eq!(click(&ctx, page, &mut card(ready, &mut input, false)), Some(CardAct::OpenPage));

        let waiting = LoginStep::Waiting(12);
        let (_, out) = frame(&ctx, vec![], &mut card(waiting, &mut input, false));
        assert!(!has(&out, "Log in with Facebook") && has(&out, "token page"), "waiting: no second login, the fallback stays");
        let (again, cancel) = (widget(&out, "Open the login page again").0, widget(&out, "Cancel").0);
        assert_eq!(click(&ctx, again, &mut card(waiting, &mut input, false)), Some(CardAct::Reopen));
        assert_eq!(click(&ctx, cancel, &mut card(waiting, &mut input, false)), Some(CardAct::Cancel));

        let (_, out) = frame(&ctx, vec![], &mut card(LoginStep::Off, &mut input, false));
        assert!(!has(&out, "Log in with Facebook") && !has(&out, "token page"));
        let open = widget(&out, "Open the token page").0;
        assert_eq!(click(&ctx, open, &mut card(LoginStep::Off, &mut input, false)), Some(CardAct::OpenPage));

        let token = format!("EAA{}", "x".repeat(40));
        input = format!("  {token} ");
        let (_, out) = frame(&ctx, vec![], &mut card(ready, &mut input, false));
        let ((save, can_save), (session, can_use)) = (widget(&out, "Save & use"), widget(&out, "Use this session"));
        assert!(can_save && can_use);
        assert_eq!(click(&ctx, save, &mut card(ready, &mut input, false)), Some(CardAct::Save(token.clone())), "the pasted token, trimmed");
        assert_eq!(click(&ctx, session, &mut card(ready, &mut input, false)), Some(CardAct::Session(token)));
        let (_, out) = frame(&ctx, vec![], &mut card(ready, &mut input, true));
        assert!(!widget(&out, "Save & use").1 && !widget(&out, "Use this session").1, "busy with another token");
    }

    /// In the accounts lists, a long business name stops at 200 points (it shows whole on
    /// hover) and a short one keeps its own width.
    #[test]
    fn business_names_fit_their_column() {
        let ctx = eframe::egui::Context::default();
        let width = |name: &str| frame(&ctx, vec![], &mut |ui| ui.scope(|ui| super::business_cell(ui, name)).response.rect.width()).0;
        let long = width(&"Business Manager of a Very Long Clinic Name Ltda ".repeat(3));
        let short = width("Agency BM");
        assert!(long > 150.0 && long <= 200.5, "{long}");
        assert!(short < 100.0, "{short}");
    }
}
