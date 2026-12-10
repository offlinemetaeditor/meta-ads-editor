//! `mae`: command-line front end of the Meta Ads offline editor.

use std::collections::HashSet;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use mae::api::{self, Graph};
use mae::edit;
use mae::library::{self, AudienceUse, text};
use mae::model::{self, Kind, OnDisk, PullOptions, Workspace};
use mae::settings::AppSettings;
use mae::sync::{self, Outcome};
use mae::media::{self, MediaRef};
use mae::{csv_io, token};

#[derive(Parser)]
#[command(name = "mae", version, about = "Meta Ads offline editor: pull an ad account, edit locally, push the changes back")]
struct Cli {
    /// Ad account (act_123 or 123). Default: MAE_ACCOUNT, or the only downloaded account.
    #[arg(short, long, global = true, env = "MAE_ACCOUNT")]
    account: Option<String>,
    /// Workspace file to use instead of the default location.
    #[arg(short, long, global = true)]
    workspace: Option<PathBuf>,
    /// Graph API version (default: from settings, v26.0).
    #[arg(long, global = true, env = "MAE_API_VERSION")]
    api_version: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List the ad accounts your token can access.
    Accounts,
    /// List workspaces already downloaded on this computer.
    Local,
    /// Download (or refresh) an account. Local edits are kept (3-way merge).
    Pull {
        /// Account to download (same as --account).
        account: Option<String>,
        /// Also download archived campaigns, ad sets and ads.
        #[arg(long)]
        archived: bool,
        /// Only these campaign ids (repeatable). Default: the whole account.
        #[arg(long = "campaign")]
        campaigns: Vec<String>,
    },
    /// Summary of pending local changes.
    Status,
    /// Every pending change, field by field.
    Diff,
    /// List entities.
    Ls {
        /// campaigns | adsets | ads | creatives
        #[arg(default_value = "campaigns")]
        kind: String,
        /// Only children of this campaign or ad set.
        #[arg(long)]
        parent: Option<String>,
        /// Only names containing this text (case-insensitive).
        #[arg(long)]
        search: Option<String>,
        /// Only entities with pending changes.
        #[arg(long)]
        changed: bool,
    },
    /// Show every field of one entity (local value, and server value when different).
    Show { id: String },
    /// Set fields: mae set <id>[,<id>...] status=PAUSED daily_budget=50 name="New name"
    Set {
        ids: String,
        #[arg(required = true)]
        assignments: Vec<String>,
    },
    /// Change text: mae text <ad_id or creative_id> primary_text "New copy" (headline, description, link,
    /// call_to_action). With an ad id only that ad changes; with a creative id every ad that uses it.
    Text {
        creative_id: String,
        slot: String,
        /// One value, or several for flexible (asset feed) creatives.
        #[arg(required = true)]
        values: Vec<String>,
    },
    /// An ad's images and videos per placement. `mae media <ad_id>` lists its lines;
    /// `mae media <ad_id> <line number|all> <image hash|video id>` puts one on a line.
    Media { ad_id: String, line: Option<String>, media: Option<String> },
    /// Scale or set budgets: mae budget <ids> +20%  |  -15%  |  =50,00
    Budget { ids: String, change: String },
    /// Duplicate a campaign, ad set or ad (copies start PAUSED).
    Duplicate {
        id: String,
        /// Also copy ad sets / ads underneath.
        #[arg(long)]
        deep: bool,
        /// Put the copy under another parent (campaign for ad sets, ad set for ads).
        #[arg(long)]
        into: Option<String>,
    },
    /// Create a new campaign, ad set (--parent campaign) or ad (--parent ad set).
    New {
        kind: String,
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        name: Option<String>,
    },
    /// Mark entities for deletion (local-only entities are removed right away).
    Delete { ids: String },
    /// Discard local changes.
    Revert {
        /// Entity ids (comma-separated). Omit with --all.
        ids: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Export a level to CSV/TSV for editing in a spreadsheet.
    Export {
        kind: String,
        file: PathBuf,
        /// Field separator: ',', ';' or 'tab'. Default: from the file extension.
        #[arg(long)]
        delimiter: Option<String>,
    },
    /// Import an edited CSV/TSV as local changes (empty cell = unchanged, empty id = new).
    Import {
        file: PathBuf,
        /// Level of the file; detected from the header when omitted.
        #[arg(long)]
        kind: Option<String>,
    },
    /// Ask Meta to validate every change without applying anything.
    Check {
        /// Pause between writes in ms (default: from settings, 300).
        #[arg(long)]
        delay_ms: Option<u64>,
    },
    /// Upload pending changes.
    Push {
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
        /// Push even if the same fields changed on the server since the pull.
        #[arg(long)]
        force: bool,
        /// Pause between writes (Meta rate-limits bursts of edits).
        /// Pause between writes in ms (default: from settings, 300).
        #[arg(long)]
        delay_ms: Option<u64>,
        /// Only these entity ids (comma-separated), with what they need created first.
        #[arg(long)]
        only: Option<String>,
    },
    /// Link to Meta's preview of an ad or creative (edited ones are previewed from your local version).
    Preview {
        id: String,
        /// MOBILE_FEED_STANDARD, INSTAGRAM_STANDARD, INSTAGRAM_STORY, INSTAGRAM_REELS, ...
        #[arg(long, default_value = "MOBILE_FEED_STANDARD")]
        format: String,
        /// Open it in the browser.
        #[arg(long)]
        open: bool,
    },
    /// Meta's API limits for the account, read now (one light call).
    Limits,
    /// What the campaigns, ad sets or ads spent and got in a period, read from Meta (the
    /// numbers of the editor's Analytics mode, which then shows them offline too).
    Stats {
        /// campaigns, adsets, ads or account
        #[arg(default_value = "campaigns")]
        level: String,
        /// today, yesterday, last_3d, last_7d, last_14d, last_28d, last_30d, last_90d,
        /// this_week_mon_today, last_week_mon_sun, this_month, last_month, this_year,
        /// maximum, or days: 2026-11-01..2026-11-13
        #[arg(long, default_value = "last_7d")]
        period: String,
        /// spend, results, cpr, impressions, reach, clicks, ctr, cpc, cpm, leads, purchases, roas
        #[arg(long, default_value = "spend")]
        sort: String,
        /// Show only the first N rows.
        #[arg(long)]
        limit: Option<usize>,
        /// Read Meta again even when the numbers kept on this computer are still current.
        #[arg(long)]
        refresh: bool,
    },
    /// Pixels, custom conversions and audiences (downloaded with the account).
    Library {
        /// Download them again first.
        #[arg(long)]
        refresh: bool,
    },
    /// Event activity of a pixel, read live from Meta (a few hours behind).
    Events {
        /// Pixel id (default: the account's first pixel).
        pixel: Option<String>,
        #[arg(long, default_value_t = 7)]
        days: i64,
        /// Read Meta again even when the counts were read in the last 30 minutes.
        #[arg(long)]
        refresh: bool,
    },
    /// Show an audience, or include/exclude/remove it in ad sets (a local edit: check and push it).
    Audience {
        /// Audience id (see `mae library`).
        id: String,
        /// show, include, exclude or remove
        #[arg(default_value = "show")]
        action: String,
        /// Ad set ids, comma-separated (for include, exclude and remove).
        adsets: Option<String>,
    },
    /// Access token: status (and test), set, connect (from the browser), logout, login, delete.
    Token {
        #[command(subcommand)]
        action: TokenCmd,
    },
    /// Open the graphical editor.
    Gui,
    /// Print the workspace file path.
    Path,
    /// Serve the editor to AI agents (Claude Code, Claude Desktop, other MCP clients) over
    /// stdio: add `mae mcp` as an MCP server in the agent. Agents read and edit the local
    /// copy; what they change shows in the editor window, pending until it is pushed.
    Mcp {
        /// Also offer the push_changes tool, which uploads to Meta. Without it, pushing
        /// stays with you (the editor window or `mae push`).
        #[arg(long)]
        allow_push: bool,
    },
}

#[derive(Subcommand)]
enum TokenCmd {
    /// Where the token comes from, whose it is, permissions and expiry.
    Status,
    /// Store a new token in the system's password store (Windows Credential Manager, the
    /// macOS Keychain, the Linux keyring). Reads it from stdin (e.g. `Get-Clipboard | mae
    /// token set` on Windows, `pbpaste | mae token set` on a Mac). `mae token connect` gets
    /// and stores a token by itself; for one to paste, log in on the token page (run this
    /// in a terminal and it shows the address).
    Set,
    /// Connect through the browser (recommended): logs in with Facebook and stores a
    /// ~60-day token by itself, no copy and paste. With --bookmark (or when no Meta app is
    /// set up), opens the helper page with a one-click bookmark for a token made in Graph
    /// API Explorer instead.
    Connect {
        /// Just print the token (masked); don't store it.
        #[arg(long)]
        no_save: bool,
        /// Seconds to wait for the browser.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// Use the bookmark page instead of logging in with Facebook.
        #[arg(long)]
        bookmark: bool,
    },
    /// Stop using the token (it stays stored for other tools).
    Logout,
    /// Use the stored token again.
    Login,
    /// Delete the stored token from the password store (other tools lose it too).
    Delete {
        #[arg(long)]
        yes: bool,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn graph(cli: &Cli) -> Result<Graph> {
    let version = cli.api_version.clone().unwrap_or_else(|| AppSettings::load().api_version);
    Graph::new(token::resolve_token()?, &version)
}

fn split_ids(s: &str) -> Vec<String> {
    s.split([',', ' ', ';']).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect()
}

fn ws_path(cli: &Cli, account: Option<&str>) -> Result<PathBuf> {
    if let Some(p) = &cli.workspace {
        return Ok(p.clone());
    }
    if let Some(a) = account.or(cli.account.as_deref()) {
        return Ok(model::workspace_path(a));
    }
    let local = model::list_workspaces();
    match local.len() {
        1 => Ok(local[0].0.clone()),
        0 => bail!("no account downloaded yet: run `mae accounts`, then `mae pull <account>`"),
        _ => {
            let names: Vec<String> = local.iter().map(|(_, a, _, _)| format!("  {}  {}", a.id, a.name)).collect();
            bail!("several accounts downloaded; pick one with -a:\n{}", names.join("\n"))
        }
    }
}

/// The workspace, and the file as it was read (to save without losing what another
/// program, such as the editor window, saves meanwhile).
fn load(cli: &Cli) -> Result<(PathBuf, Workspace, OnDisk)> {
    let p = ws_path(cli, None)?;
    if !p.exists() {
        bail!("{} does not exist: run `mae pull` first", p.display());
    }
    let disk = OnDisk::load(&p)?;
    let ws = disk.ws.clone();
    Ok((p, ws, disk))
}

/// Save, merging in what another program saved since the file was read.
fn save(p: &Path, ws: &mut Workspace, disk: &mut OnDisk) -> Result<()> {
    let rep = model::save_merging(p, ws, disk)?;
    if rep.theirs > 0 {
        println!("note: kept {} item(s) another program changed meanwhile", rep.theirs);
    }
    for n in rep.notes() {
        println!("note: {n}");
    }
    Ok(())
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    match &cli.cmd {
        Cmd::Accounts => {
            let g = graph(&cli)?;
            let accounts = api::list_ad_accounts(&g).map_err(|e| anyhow::anyhow!("{e}"))?;
            let local: HashSet<String> = model::list_workspaces().into_iter().map(|(_, a, _, _)| a.id).collect();
            for a in accounts {
                let mark = if local.contains(&a.id) { "*" } else { " " };
                let business = if a.business.is_empty() { String::new() } else { format!("  [{}]", a.business) };
                println!("{mark} {:<22} {:<5} {:<10} {}{business}", a.id, a.currency, a.status_label(), a.name);
            }
            println!("\n* = downloaded; [business portfolio]. Download with: mae pull <account>");
        }
        Cmd::Local => {
            let l = model::list_workspaces();
            if l.is_empty() {
                println!("No accounts downloaded yet.");
            }
            for (p, a, pulled, n) in l {
                println!(
                    "{:<22} {:<40} {:<30} pulled {:<19} {:>4} pending  {}",
                    a.id,
                    model::truncate(&a.name, 40),
                    model::truncate(&a.business, 30),
                    pulled.unwrap_or_default(),
                    n,
                    p.display()
                );
            }
        }
        Cmd::Pull { account, archived, campaigns } => {
            let p = ws_path(&cli, account.as_deref())?;
            let mut disk = if p.exists() {
                OnDisk::load(&p)?
            } else {
                let a = account.clone().or(cli.account.clone()).context("which account? mae pull <account>")?;
                OnDisk::new_file(Workspace::new(&a))
            };
            let mut ws = disk.ws.clone();
            let g = graph(&cli)?;
            let opts = PullOptions { include_archived: *archived, campaigns: campaigns.clone() };
            let rep = sync::pull(&g, &mut ws, &opts, &mut |m| println!("{m}"))?;
            save(&p, &mut ws, &mut disk)?;
            for c in &rep.conflicts {
                println!("conflict: {c}");
            }
            for o in &rep.orphans {
                println!("warning: {o}");
            }
            println!("{} ({}): {}", ws.account.name, ws.account.id, rep.summary());
            print_status(&ws);
            println!("Workspace: {}", p.display());
        }
        Cmd::Status => {
            let (_, ws, _) = load(&cli)?;
            println!("{} ({}), {}, pulled {}", ws.account.name, ws.account.id, ws.account.currency, ws.pulled_at.clone().unwrap_or_default());
            print_status(&ws);
        }
        Cmd::Diff => {
            let (_, ws, _) = load(&cli)?;
            print_diff(&ws);
        }
        Cmd::Ls { kind, parent, search, changed } => {
            let (_, ws, _) = load(&cli)?;
            let kind = Kind::parse(kind).context("kind must be campaigns, adsets, ads or creatives")?;
            let search = search.as_ref().map(|s| s.to_lowercase());
            for e in ws.of_kind(kind) {
                if let Some(p) = parent {
                    let under = e.parent_id() == Some(p.as_str()) || ws.campaign_of(e) == Some(p.as_str());
                    if !under {
                        continue;
                    }
                }
                if search.as_ref().is_some_and(|s| !e.name().to_lowercase().contains(s)) {
                    continue;
                }
                if *changed && !e.is_modified() {
                    continue;
                }
                let mark = if e.is_new() { "+" } else if e.is_modified() { "~" } else { " " };
                let budget = edit::budget_key(e).map(|k| edit::display_value(&ws, kind, k, e.get(k), 20)).unwrap_or_default();
                let extra = match kind {
                    Kind::Ad => e.creative_id().map(|c| format!("creative {c}")).unwrap_or_default(),
                    Kind::Creative => format!("{} ads", edit::creative_usage(&ws, &e.id)),
                    _ => budget,
                };
                println!("{mark} {:<20} {:<16} {:<14} {}", e.id, model::truncate(e.delivery(), 16), extra, e.name());
            }
        }
        Cmd::Show { id } => {
            let (_, ws, _) = load(&cli)?;
            let e = ws.get(id).context("not in the workspace")?;
            println!("{} {}{}", e.kind, e.id, if e.is_new() { " (new, not on the server yet)" } else { "" });
            if let Some(err) = &e.error {
                println!("last error: {err}");
            }
            for spec in e.kind.fields() {
                let v = e.get(spec.key);
                if v.is_none() && !e.field_changed(spec.key) {
                    continue;
                }
                let shown = match spec.ty {
                    model::FieldType::Json => v.map(|v| serde_json::to_string_pretty(v).unwrap_or_default()).unwrap_or_default(),
                    _ => edit::display_value(&ws, e.kind, spec.key, v, 200),
                };
                let changed = !e.is_new() && e.field_changed(spec.key);
                println!("{}{:<24} {}", if changed { "~ " } else { "  " }, spec.key, shown.replace('\n', "\n                           "));
                if changed {
                    println!("  {:<24} (server: {})", "", edit::display_value(&ws, e.kind, spec.key, e.base_get(spec.key), 200));
                }
            }
            if e.kind == Kind::Creative {
                for slot in edit::TextSlot::ALL {
                    let t = edit::get_texts(&e.local, slot);
                    if !t.is_empty() {
                        println!("  [{}] {}", slot.key(), t.join(" | ").replace('\n', " "));
                    }
                }
            }
            if e.kind == Kind::Ad
                && let Some(fb) = e.get("ad_review_feedback") {
                    println!("  review feedback: {}", model::short_value(Some(fb), 300));
                }
        }
        Cmd::Set { ids, assignments } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let ids = split_ids(ids);
            let mut n = 0;
            for id in &ids {
                for a in assignments {
                    let (k, v) = a.split_once('=').with_context(|| format!("expected key=value, got {a}"))?;
                    let k = if k == "creative_id" { "creative" } else { k };
                    edit::set_from_text(&mut ws, id, k.trim(), v).with_context(|| id.to_string())?;
                    n += 1;
                }
            }
            save(&p, &mut ws, &mut disk)?;
            println!("{n} field(s) set. Pending: {} entities. Review with `mae diff`, upload with `mae push`.", ws.modified_count());
        }
        Cmd::Text { creative_id, slot, values } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let slot = edit::TextSlot::ALL
                .into_iter()
                .find(|s| s.key() == slot.as_str())
                .context("slot must be primary_text, headline, description, link or call_to_action")?;
            if ws.get(creative_id).is_some_and(|e| e.kind == Kind::Ad) {
                edit::set_ad_texts(&mut ws, creative_id, slot, values)?;
                save(&p, &mut ws, &mut disk)?;
                println!("Text changed on this ad only (it gets its own creative on push).");
            } else {
                edit::set_creative_texts(&mut ws, creative_id, slot, values)?;
                save(&p, &mut ws, &mut disk)?;
                let n = edit::creative_usage(&ws, creative_id);
                println!("Text changed. On push a new creative is created and {n} ad(s) switch to it.");
            }
        }
        Cmd::Media { ad_id, line, media: picked } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let ad = ws.get(ad_id).filter(|e| e.kind == Kind::Ad).context("not an ad in this workspace")?;
            let cid = ad.creative_id().context("this ad has no creative")?.to_string();
            let lines = media::slots(&ws.get(&cid).context("this ad's creative was not downloaded")?.local);
            match (line, picked) {
                (None, None) => {
                    println!("creative {cid}");
                    if lines.is_empty() {
                        println!("  uses an existing post: its image or video is the post's");
                    }
                    for (i, l) in lines.iter().enumerate() {
                        let what = match &l.media {
                            Some(MediaRef::Image { hash }) => format!("image {hash}"),
                            Some(MediaRef::Video { id, .. }) => format!("video {id}"),
                            None => "(none)".to_string(),
                        };
                        let fixed = if l.editable { "" } else { "  [Meta picks; edit as JSON]" };
                        println!("  {}. {}: {what} {}{fixed}
     {}", i + 1, l.title, l.name, l.places);
                    }
                }
                (Some(line), Some(m)) => {
                    let rule = if line == "all" {
                        None
                    } else {
                        let n: usize = line.parse().context("line: a number from `mae media <ad>`, or all")?;
                        lines.get(n.wrapping_sub(1)).context("no such line")?.rule
                    };
                    // Video ids are numbers; image hashes are hex.
                    let m = if m.chars().all(|c| c.is_ascii_digit()) {
                        MediaRef::Video { id: m.clone(), thumbnail: String::new() }
                    } else {
                        MediaRef::Image { hash: m.clone() }
                    };
                    edit::set_ad_media(&mut ws, ad_id, rule, &m)?;
                    save(&p, &mut ws, &mut disk)?;
                    println!("Media set. Review with `mae check`, upload with `mae push`.");
                }
                _ => bail!("give the line and the image hash or video id, or neither to list the lines"),
            }
        }
        Cmd::Budget { ids, change } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let ids = split_ids(ids);
            let c = change.trim();
            let n = if let Some(amount) = c.strip_prefix('=') {
                edit::set_budgets(&mut ws, &ids, amount)?
            } else if let Some(pct) = c.strip_suffix('%') {
                let pct: f64 = pct.replace(',', ".").parse().context("expected e.g. +20% or -10%")?;
                edit::scale_budgets(&mut ws, &ids, 1.0 + pct / 100.0)
            } else {
                bail!("expected +20%, -10% or =50,00");
            };
            save(&p, &mut ws, &mut disk)?;
            println!("{n} budget(s) changed.");
        }
        Cmd::Duplicate { id, deep, into } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let new_id = edit::duplicate(&mut ws, id, *deep, into.as_deref())?;
            save(&p, &mut ws, &mut disk)?;
            println!("Created {new_id} (paused). It is uploaded on the next push.");
        }
        Cmd::New { kind, parent, name } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let kind = Kind::parse(kind).context("kind must be campaign, adset or ad")?;
            let id = match kind {
                Kind::Campaign => edit::new_campaign(&mut ws),
                Kind::AdSet => edit::new_adset(&mut ws, parent.as_deref().context("--parent <campaign id>")?)?,
                Kind::Ad => edit::new_ad(&mut ws, parent.as_deref().context("--parent <ad set id>")?)?,
                Kind::Creative => bail!("new creatives: duplicate an ad's creative in the GUI, or edit its text with `mae text`"),
            };
            if let Some(n) = name {
                edit::set_from_text(&mut ws, &id, "name", n)?;
            }
            save(&p, &mut ws, &mut disk)?;
            println!("Created {id}. Set its fields with `mae set {id} key=value`.");
        }
        Cmd::Delete { ids } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let n = edit::delete(&mut ws, &split_ids(ids));
            save(&p, &mut ws, &mut disk)?;
            println!("{n} marked for deletion.");
        }
        Cmd::Revert { ids, all } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            if *all {
                edit::revert_all(&mut ws);
            } else {
                let ids = ids.as_deref().context("pass ids or --all")?;
                for id in split_ids(ids) {
                    edit::revert_entity(&mut ws, &id);
                }
            }
            save(&p, &mut ws, &mut disk)?;
            println!("Reverted. Pending: {} entities.", ws.modified_count());
        }
        Cmd::Export { kind, file, delimiter } => {
            let (_, ws, _) = load(&cli)?;
            let kind = Kind::parse(kind).context("kind must be campaigns, adsets, ads or creatives")?;
            let d = delimiter.as_deref().map(|d| match d {
                "tab" | "\\t" => b'\t',
                other => other.as_bytes().first().copied().unwrap_or(b','),
            });
            let n = csv_io::export(&ws, kind, file, d, None)?;
            println!("{n} {} written to {}", kind.plural().to_lowercase(), file.display());
        }
        Cmd::Import { file, kind } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let kind = match kind {
                Some(k) => Kind::parse(k).context("kind must be campaigns, adsets, ads or creatives")?,
                None => csv_io::detect_kind(file)?,
            };
            let rep = csv_io::import(&mut ws, kind, file)?;
            save(&p, &mut ws, &mut disk)?;
            for e in &rep.errors {
                println!("error: {e}");
            }
            println!("{} ({})", rep.summary(), kind.plural());
        }
        Cmd::Check { delay_ms } => {
            let (_, ws, _) = load(&cli)?;
            let g = graph(&cli)?;
            let delay = delay_ms.unwrap_or_else(|| AppSettings::load().push_delay_ms);
            let rep = sync::check(&g, &ws, delay, None, &mut |m| println!("{m}"));
            for n in &rep.notes {
                println!("note: {n}");
            }
            println!("Check: {}", rep.summary());
        }
        Cmd::Push { yes, force, delay_ms, only } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let mut preview = ws.clone();
            let notes = sync::normalize_creative_forks(&mut preview);
            let mut ops = sync::plan(&preview);
            let only_set: Option<HashSet<String>> = only.as_deref().map(|o| split_ids(o).into_iter().collect());
            if let Some(o) = &only_set {
                // The same as the push: those items and what they need created first.
                ops = sync::only_with_needs(ops, o);
            }
            if ops.is_empty() {
                println!("Nothing to push.");
                return Ok(());
            }
            for n in &notes {
                println!("note: {n}");
            }
            print_ops(&preview, &ops);
            if !*yes {
                if !std::io::stdin().is_terminal() {
                    bail!("refusing to push without confirmation; pass --yes");
                }
                print!("Push {} change(s) to {} ({})? [y/N] ", ops.len(), ws.account.name, ws.account.id);
                std::io::stdout().flush()?;
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line)?;
                if !matches!(line.trim().to_lowercase().as_str(), "y" | "yes" | "s" | "sim") {
                    println!("Cancelled.");
                    return Ok(());
                }
            }
            let g = graph(&cli)?;
            let delay = delay_ms.unwrap_or_else(|| AppSettings::load().push_delay_ms);
            let opts = sync::PushOptions { force: *force, delay_ms: delay, only: only_set };
            let rep = sync::push(
                &g,
                &mut ws,
                &opts,
                &mut |w| {
                    if let Err(e) = model::save_merging(&p, w, &mut disk) {
                        eprintln!("warning: could not save workspace: {e:#}");
                    }
                },
                &mut |m| println!("{m}"),
            )?;
            save(&p, &mut ws, &mut disk)?;
            println!("Push: {}", rep.summary());
            let bad = rep.count(|o| matches!(o, Outcome::Failed(_) | Outcome::Conflict(_)));
            if bad > 0 {
                println!("Changes that failed stay pending; fix them and push again (`mae diff` shows them).");
                std::process::exit(2);
            }
        }
        Cmd::Preview { id, format, open } => {
            let (_, ws, _) = load(&cli)?;
            let (path, params) = sync::preview_request(&ws, id, format)?;
            let g = graph(&cli)?;
            let v = g.get(&path, &params).map_err(|e| anyhow::anyhow!("{e}"))?;
            let url = sync::preview_iframe_url(&v).context("Meta returned no preview for this format")?;
            println!("{url}");
            if *open {
                webbrowser::open(&url).context("could not open the browser")?;
            }
        }
        Cmd::Limits => {
            let (_, ws, _) = load(&cli)?;
            let g = graph(&cli)?;
            let acc = ws.account.id.clone();
            if let Err(e) = g.get(&format!("{acc}/campaigns"), &[("fields", "id".into()), ("limit", "1".into())]) {
                // A refusal is an answer too: its headers carry the reading.
                println!("Meta answered: {e}");
            }
            match g.usage_of(&acc).or_else(|| g.last_usage()) {
                None => println!("Meta sent no usage reading for {}.", ws.account.name),
                Some(u) => {
                    println!("{}: {}% of Meta's API limit, on {}", ws.account.name, u.pct, u.counter);
                    for (c, p) in &u.counters {
                        println!("  {c}: {p}%");
                    }
                    match u.blocked_until() {
                        Some(t) => println!(
                            "Blocked: Meta expects calls to work again in about {} min, around {}.",
                            u.regain_minutes.unwrap_or(0),
                            t.format("%H:%M")
                        ),
                        None => println!("Not blocked. The editor slows down from 75% and stops at 100%."),
                    }
                    if let Some(t) = &u.tier {
                        let note = if t == "development_access" { " (much lower limits than standard_access)" } else { "" };
                        println!("Access tier: {t}{note}");
                    }
                }
            }
        }
        Cmd::Library { refresh } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            if *refresh {
                let g = graph(&cli)?;
                let old = std::mem::take(&mut ws.library);
                ws.library = library::fetch_library(&g, &ws.account.id, &mut |m| println!("{m}"));
                ws.library.carry_over(old);
                save(&p, &mut ws, &mut disk)?;
            }
            print_library(&ws);
        }
        Cmd::Stats { level, period, sort, limit, refresh } => {
            use mae::insights::{self, Level, Metrics, Period};
            let (_, ws, _) = load(&cli)?;
            let level = match level.to_lowercase().replace([' ', '_', '-'], "").as_str() {
                "campaigns" | "campaign" | "c" => Level::Campaign,
                "adsets" | "adset" | "s" => Level::AdSet,
                "ads" | "ad" | "a" => Level::Ad,
                "account" | "total" => Level::Account,
                other => bail!("level {other:?}: campaigns, adsets, ads or account"),
            };
            let period = Period::parse(period).with_context(|| {
                format!("period {period:?}: today, yesterday, last_7d, last_30d, this_month, last_month, maximum… or 2026-11-01..2026-11-13")
            })?;
            let col = match sort.to_lowercase().as_str() {
                "spend" | "spent" => "m_spend",
                "results" => "m_results",
                "cpr" | "cost" => "m_cpr",
                "impressions" => "m_impressions",
                "reach" => "m_reach",
                "clicks" => "m_link_clicks",
                "ctr" => "m_ctr_link",
                "cpc" => "m_cpc_link",
                "cpm" => "m_cpm",
                "leads" => "m_leads",
                "purchases" => "m_purchases",
                "roas" => "m_roas",
                other => bail!("sort {other:?}: spend, results, cpr, impressions, reach, clicks, ctr, cpc, cpm, leads, purchases or roas"),
            };
            let today = insights::account_today(&ws);
            // Numbers read a moment ago are still Meta's (`insights::stale`): no call.
            let cache = insights::Cache::load(&ws.account.id);
            let kept = cache
                .rows(&period.key(), level)
                .filter(|r| !*refresh && !insights::stale(&r.fetched_at, &r.day, &period, today, chrono::Local::now()))
                .cloned();
            let from_cache = kept.is_some();
            let rows = match kept {
                Some(r) => r,
                None => {
                    let g = graph(&cli)?;
                    let skip = cache.refused(&g.version);
                    let rows = insights::fetch(&g, &ws.account.id, level, &period, today, &skip).map_err(|e| anyhow::anyhow!("{e}"))?;
                    let kept = insights::store(&ws.account.id, |c| {
                        c.note_refused(&g.version, &rows.missing);
                        c.put_rows(&period.key(), level, rows.clone());
                    });
                    if let Err(e) = kept {
                        println!("note: could not keep the numbers on this computer: {e:#}");
                    }
                    rows
                }
            };
            let days = rows.days().map(|(a, b)| insights::days_text(a, b)).unwrap_or_default();
            let what = match level {
                Level::Account => "Account".to_string(),
                Level::Campaign => "Campaigns".to_string(),
                Level::AdSet => "Ad sets".to_string(),
                Level::Ad => "Ads".to_string(),
            };
            let when = if matches!(period, Period::Range(..)) { days } else { format!("{} ({days})", period.label()) };
            println!("{} · {what} · {when}", ws.account.name);
            if from_cache && let Some(t) = rows.fetched() {
                println!("as read at {} (kept on this computer; --refresh reads Meta again)", t.format("%H:%M"));
            }
            if !rows.missing.is_empty() {
                println!("note: Meta did not give {} with this API version", rows.missing.join(", "));
            }
            if rows.rows.is_empty() {
                println!("Nothing delivered in this period.");
                return Ok(());
            }
            let (cur, lib) = (ws.account.currency.as_str(), &ws.library);
            let cell = |m: &Metrics, c: &str| insights::cell(Some(m), c, cur, lib);
            let mut ids: Vec<String> = rows.rows.keys().cloned().collect();
            ids.sort();
            let ascending = !insights::sorts_descending(col);
            mae::view::sort_ids_by(&mut ids, ascending, |id| cell(&rows.rows[id], col).sort);
            let cols = ["m_spend", "m_results", "m_cpr", "m_impressions", "m_reach", "m_link_clicks", "m_ctr_link", "m_cpc_link", "m_cpm"];
            let titles = ["Spent", "Results", "Cost/result", "Impressions", "Reach", "Link clicks", "CTR", "CPC", "CPM"];
            print!("{:<44}", if level == Level::Account { "" } else { "name" });
            for t in titles {
                print!(" {t:>13}");
            }
            println!("  result");
            let line = |name: &str, m: &Metrics| {
                print!("{:<44}", model::truncate(name, 44));
                for c in cols {
                    let text = if c == "m_results" { m.results.map_or_else(|| "—".to_string(), insights::count_text) } else { cell(m, c).text };
                    print!(" {:>13}", if text.is_empty() { "—" } else { text.as_str() });
                }
                println!("  {}", insights::results_parts(m, lib).map(|r| r.1).unwrap_or_default());
            };
            for id in ids.iter().take(limit.unwrap_or(usize::MAX)) {
                let name = if level == Level::Account { ws.account.name.clone() } else { ws.display_name(id) };
                line(&name, &rows.rows[id]);
            }
            if ids.len() > 1 {
                line(&format!("Total of {} (reach does not add up)", ids.len()), &Metrics::total(rows.rows.values()));
            }
        }
        Cmd::Events { pixel, days, refresh } => {
            let (p, mut ws, mut disk) = load(&cli)?;
            let pixel = match pixel {
                Some(px) => px.clone(),
                None => ws.library.pixels.first().map(|x| text(x, "id")).context("no pixel known: pass its id, or run `mae library --refresh`")?,
            };
            let days = (*days).clamp(1, 90);
            // Meta's counts lag hours behind: the same days read a moment ago are still them.
            let kept = ws.library.stats.get(&pixel).filter(|st| {
                !*refresh && i64::try_from(st.days.len()).is_ok_and(|n| n == days) && library::minutes_since(&st.fetched_at).is_some_and(|m| m < 30)
            });
            let st = match kept {
                Some(st) => {
                    println!("(as read {}; --refresh reads Meta again)", library::ago_text(&st.fetched_at));
                    st.clone()
                }
                None => {
                    let g = graph(&cli)?;
                    library::fetch_pixel_stats(&g, &pixel, days).map_err(|e| anyhow::anyhow!("{e}"))?
                }
            };
            println!("{} ({pixel}), {} to {}", ws.library.pixel_name(&pixel), st.days.first().cloned().unwrap_or_default(), st.days.last().cloned().unwrap_or_default());
            if st.daily.is_empty() {
                println!("No events in this period.");
                ws.library.stats.insert(pixel, st);
                save(&p, &mut ws, &mut disk)?;
                return Ok(());
            }
            let mut events: Vec<&String> = st.daily.keys().collect();
            events.sort_by_key(|e| std::cmp::Reverse(st.total(e)));
            print!("{:<28} {:>9}", "event", "last 24h");
            for d in &st.days {
                print!(" {:>7}", d.get(5..).unwrap_or(d));
            }
            println!(" {:>9}", "total");
            for e in events {
                print!("{:<28} {:>9}", model::truncate(e, 28), st.last_24h.get(e).copied().unwrap_or(0));
                for v in &st.daily[e] {
                    print!(" {v:>7}");
                }
                println!(" {:>9}", st.total(e));
            }
            ws.library.stats.insert(pixel, st);
            save(&p, &mut ws, &mut disk)?;
        }
        Cmd::Audience { id, action, adsets } if action.eq_ignore_ascii_case("show") => {
            let _ = adsets;
            let (p, mut ws, mut disk) = load(&cli)?;
            let a = ws.library.audience(id).cloned().context("audience not in the downloaded library (`mae library --refresh`)")?;
            if ws.library.needs_details(&a) {
                let g = graph(&cli)?;
                let d = library::fetch_audience_details(&g, id).map_err(|e| anyhow::anyhow!("{e}"))?;
                ws.library.details.insert(id.clone(), d);
                save(&p, &mut ws, &mut disk)?;
            }
            let a = ws.library.audience_full(id).unwrap_or(a);
            let (status, long) = library::audience_status(&a);
            println!("{} ({id})", text(&a, "name"));
            println!("  type    {}", library::audience_type(&a));
            println!("  size    {}", library::audience_size(&a));
            println!("  status  {status}  {long}");
            for line in library::describe_audience_rule(&a, &ws.library, &ws.pages) {
                println!("  {line}");
            }
            if let Some(l) = library::describe_lookalike(&a, &ws.library) {
                println!("  lookalike {l}");
            }
            let u = library::audience_usage(&ws).remove(id).unwrap_or_default();
            for (label, list) in [("included in", &u.included), ("excluded from", &u.excluded)] {
                for s in list.iter() {
                    println!("  {label} {s}  {}", ws.display_name(s));
                }
            }
        }
        Cmd::Audience { id, action, adsets } => {
            let adsets = adsets.as_deref().context("which ad sets? mae audience <id> include <adset ids>")?;
            let (p, mut ws, mut disk) = load(&cli)?;
            let mode = match action.to_lowercase().as_str() {
                "include" | "add" => AudienceUse::Include,
                "exclude" => AudienceUse::Exclude,
                "remove" | "rm" => AudienceUse::Remove,
                other => bail!("unknown action {other:?}: use show, include, exclude or remove"),
            };
            let name = match ws.library.audience(id) {
                Some(a) => text(a, "name"),
                None => {
                    if mode != AudienceUse::Remove {
                        println!("warning: audience {id} is not in the downloaded library (`mae library --refresh`)");
                    }
                    String::new()
                }
            };
            let ids = split_ids(adsets);
            for i in &ids {
                match ws.get(i) {
                    Some(e) if e.kind == Kind::AdSet => {}
                    Some(e) => bail!("{i} is a {}, not an ad set", e.kind.label()),
                    None => bail!("ad set {i} is not in the workspace"),
                }
            }
            let n = library::set_audience_use(&mut ws, id, &name, &ids, mode)?;
            save(&p, &mut ws, &mut disk)?;
            println!("{n} ad set(s) changed. Check with `mae check`, upload with `mae push`.");
        }
        Cmd::Token { action } => match action {
            TokenCmd::Status => {
                let settings = AppSettings::load();
                if settings.logged_out {
                    println!("Logged out. Run `mae token login` to use the stored token again.");
                    return Ok(());
                }
                let (t, source) = token::resolve_token_with_source()?;
                println!("Token: {} from {source}", token::mask(&t));
                let page = mae::login::token_page_url(&settings);
                let version = cli.api_version.clone().unwrap_or(settings.api_version);
                let g = Graph::new(t, &version)?;
                let info = api::token_info(&g).map_err(|e| anyhow::anyhow!("{e}"))?;
                println!("Valid: {}", if info.valid { "yes" } else { "NO" });
                println!("User: {} ({})", info.user_name, info.user_id);
                if !info.app_name.is_empty() {
                    println!("App: {}", info.app_name);
                }
                let date = |ts: Option<i64>| match ts.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
                    Some(d) => d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
                    None => "never".into(),
                };
                println!("Expires: {}", date(info.expires_at));
                if info.data_access_expires_at.is_some() {
                    println!("Data access until: {}", date(info.data_access_expires_at));
                }
                println!("Permissions: {}", info.scopes.join(", "));
                let missing = info.missing_scopes();
                if !missing.is_empty() {
                    println!("warning: missing {}", missing.join(", "));
                }
                let left = mae::login::days_left(info.expires_at, info.data_access_expires_at, chrono::Utc::now().timestamp());
                if let Some(d) = left.filter(|d| *d <= 14) {
                    let when = if d < 0 { "has ended".to_string() } else { format!("ends in {d} days") };
                    println!("This login {when}: run `mae token connect` to log in again (or get a new token on the token page, {page}, and run `mae token set`).");
                }
            }
            TokenCmd::Set => {
                if std::io::stdin().is_terminal() {
                    let page = mae::login::token_page_url(&AppSettings::load());
                    eprintln!("`mae token connect` logs in with Facebook and stores the token by itself, no copy and paste.");
                    eprintln!("For a token to paste here, log in on the token page, {page}, and click Copy.");
                    eprintln!("Paste the token and press Enter:");
                }
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line)?;
                token::store_token(line.trim())?;
                println!("Saved ({}). Check it with `mae token status`.", token::mask(line.trim()));
            }
            TokenCmd::Connect { no_save, timeout, bookmark } => {
                use mae::bridge::{Bridge, BridgeMsg};
                let wait = std::time::Duration::from_secs(*timeout);
                let login = if *bookmark { None } else { mae::login::LoginConfig::from_settings(&AppSettings::load()) };
                let token = if let Some(cfg) = login {
                    // Log in with Facebook: Meta's answer comes back to the listener.
                    let b = Bridge::start(wait)?;
                    let pkce = mae::login::Pkce::new()?;
                    let url = mae::login::dialog_url(&cfg, &b.oauth_state(), &pkce, &mae::login::random_nonce()?);
                    println!("Opening Facebook in your browser. If it doesn't open, go to:\n  {url}\n");
                    println!("Approve Offline Ads Editor there. Waiting… (Ctrl+C to stop)\n");
                    let _ = webbrowser::open(&url);
                    let code = loop {
                        match b.poll() {
                            Some(BridgeMsg::Code(c)) => break c,
                            Some(BridgeMsg::LoginFailed(why)) => bail!("the login did not finish: {why}"),
                            Some(BridgeMsg::TimedOut) => bail!("timed out waiting for the browser"),
                            Some(BridgeMsg::Token(_)) | None => std::thread::sleep(std::time::Duration::from_millis(200)),
                        }
                    };
                    println!("Logged in on Facebook. Getting the token…");
                    let t = mae::login::finish(&cfg, &code, &pkce)?;
                    if let Some(note) = &t.note {
                        println!("Note: {note}.");
                    }
                    t.token
                } else {
                    let b = Bridge::start(wait)?;
                    let url = b.landing_url();
                    println!("Opening your browser. If it doesn't open, go to:\n  {url}\n");
                    println!("On that page, drag the bookmark to your bookmarks bar, generate a token in the");
                    println!("Graph API Explorer, then click the bookmark. Waiting… (Ctrl+C to stop)\n");
                    let _ = webbrowser::open(&url);
                    loop {
                        match b.poll() {
                            Some(BridgeMsg::Token(t)) => break t,
                            Some(BridgeMsg::TimedOut) => bail!("timed out waiting for the browser"),
                            Some(BridgeMsg::Code(_) | BridgeMsg::LoginFailed(_)) | None => {
                                std::thread::sleep(std::time::Duration::from_millis(200));
                            }
                        }
                    }
                };
                let version = cli.api_version.clone().unwrap_or_else(|| AppSettings::load().api_version);
                let info = Graph::new(token.clone(), &version).and_then(|g| api::token_info(&g).map_err(|e| anyhow::anyhow!("{e}")));
                match info {
                    Ok(i) => println!("Got a token for {} ({}).", i.user_name, i.user_id),
                    Err(e) => println!("Got a token, but checking it failed: {e}"),
                }
                if *no_save {
                    println!("Not saved (--no-save): {}", token::mask(&token));
                } else {
                    token::store_token(&token)?;
                    println!("Saved in {} ({}). Check it with `mae token status`.", mae::keychain::STORE_NAME, token::mask(&token));
                }
            }
            TokenCmd::Logout => {
                token::set_logged_out(true)?;
                println!(
                    "Logged out. The token stays in {} for your other tools; `mae token login` to use it again.",
                    mae::keychain::STORE_NAME
                );
            }
            TokenCmd::Login => {
                token::set_logged_out(false)?;
                println!("Logged in with the stored token.");
            }
            TokenCmd::Delete { yes } => {
                if !*yes {
                    bail!("this deletes the token for every tool that reads it; pass --yes to confirm");
                }
                token::delete_stored_token()?;
                println!("Deleted from {}.", mae::keychain::STORE_NAME);
            }
        },
        Cmd::Gui => {
            let exe = std::env::current_exe()?;
            let gui = exe.with_file_name(if cfg!(windows) { "mae-gui.exe" } else { "mae-gui" });
            let mut cmd = std::process::Command::new(gui);
            if let Some(a) = &cli.account {
                cmd.arg(a);
            }
            cmd.spawn().context("could not start mae-gui")?;
        }
        Cmd::Path => {
            println!("{}", ws_path(&cli, None)?.display());
        }
        Cmd::Mcp { allow_push } => {
            mae::mcp::serve(mae::mcp::Options {
                account: cli.account.clone(),
                workspace: cli.workspace.clone(),
                api_version: cli.api_version.clone(),
                allow_push: *allow_push,
            })?;
        }
    }
    Ok(())
}

fn print_status(ws: &Workspace) {
    for kind in Kind::ALL {
        let all = ws.of_kind(kind).count();
        let new = ws.of_kind(kind).filter(|e| e.is_new()).count();
        let changed = ws.of_kind(kind).filter(|e| !e.is_new() && e.is_modified()).count();
        let errs = ws.of_kind(kind).filter(|e| e.error.is_some()).count();
        let mut line = format!("  {:<10} {:>5}", kind.plural(), all);
        if new + changed > 0 {
            line.push_str(&format!("   {new} new, {changed} changed"));
        }
        if errs > 0 {
            line.push_str(&format!(", {errs} with errors"));
        }
        println!("{line}");
    }
}

fn print_ops(ws: &Workspace, ops: &[sync::Op]) {
    for op in ops {
        println!("{} {} \"{}\" ({})", op.action.label().to_uppercase(), op.kind.label().to_lowercase(), op.name, op.id);
        for d in &op.diffs {
            let new = edit::display_value(ws, op.kind, d.key, d.new.as_ref(), 90);
            if op.action == sync::Action::Create {
                println!("    {}: {}", d.key, new);
            } else {
                let old = edit::display_value(ws, op.kind, d.key, d.old.as_ref(), 90);
                println!("    {}: {} → {}", d.key, if old.is_empty() { "(empty)" } else { &old }, if new.is_empty() { "(empty)" } else { &new });
            }
        }
        for r in op.temp_refs() {
            println!("    (after {} is created)", ws.display_name(&r));
        }
    }
}

fn print_diff(ws: &Workspace) {
    let mut preview = ws.clone();
    let notes = sync::normalize_creative_forks(&mut preview);
    let ops = sync::plan(&preview);
    if ops.is_empty() {
        println!("No pending changes.");
        return;
    }
    for n in notes {
        println!("note: {n}");
    }
    print_ops(&preview, &ops);
    for e in ws.entities.values().filter(|e| e.error.is_some()) {
        println!("last error on {} {}: {}", e.kind, e.id, e.error.as_deref().unwrap_or(""));
    }
}

fn print_library(ws: &Workspace) {
    let lib = &ws.library;
    match &lib.fetched_at {
        Some(t) => println!("{} ({}), library downloaded {t}", ws.account.name, ws.account.id),
        None => {
            println!("Not downloaded yet: run `mae library --refresh` (or `mae pull`).");
            return;
        }
    }
    for e in &lib.errors {
        println!("warning: could not read {e}");
    }
    println!("\nPixels ({})", lib.pixels.len());
    let usage = library::pixel_usage(ws);
    for px in &lib.pixels {
        let id = text(px, "id");
        let n = usage.get(&id).map(Vec::len).unwrap_or(0);
        println!("  {:<18} last event {:<14} {:>3} ad set(s) optimize on it  {}", id, library::ago_text(&text(px, "last_fired_time")), n, text(px, "name"));
    }
    println!("\nCustom conversions ({})", lib.conversions.len());
    for c in &lib.conversions {
        println!(
            "  {:<18} {:<22} last event {:<14} {}  ({})",
            text(c, "id"),
            library::pretty_event(&text(c, "custom_event_type")),
            library::ago_text(&text(c, "last_fired_time")),
            text(c, "name"),
            library::describe_conversion_rule(&text(c, "rule"))
        );
    }
    let usage = library::audience_usage(ws);
    for (title, list) in [("Audiences", &lib.audiences), ("Saved audiences", &lib.saved_audiences)] {
        println!("\n{title} ({})", list.len());
        for a in list.iter() {
            let id = text(a, "id");
            let used = usage.get(&id).map(|u| format!("{} incl/{} excl", u.included.len(), u.excluded.len())).unwrap_or_default();
            println!(
                "  {:<18} {:<14} {:<16} {:<15} {:<14} {}",
                id,
                library::audience_type(a),
                library::audience_size(a),
                library::audience_status(a).0,
                used,
                text(a, "name")
            );
        }
    }
}
