//! Keyboard shortcuts (Ctrl is Cmd on a Mac). One table drives the keys, the menus'
//! shortcut text and Help → Keyboard shortcuts.
//!
//! Keys match exactly: Ctrl+Shift+P pauses and never falls back to Ctrl+P (egui's own
//! `consume_key` ignores an extra Shift or Alt). While a text box has the keyboard,
//! the keys that edit text there (Ctrl+A, Ctrl+Z, Ctrl+C/X/V, Delete, the arrows…) are
//! left to it.

use eframe::egui::{Event, InputState, Key, KeyboardShortcut, ModifierNames, Modifiers};

/// Moving the row cursor of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    // Download, check and post
    OpenAccount,
    AddAccount,
    Download,
    DownloadMore,
    Check,
    Post,
    Import,
    ImportText,
    Save,
    // Search and edit
    Find,
    ClearFilters,
    SelectAll,
    MultipleChanges,
    Undo,
    Redo,
    RevertSelected,
    Delete,
    Pause,
    Activate,
    Copy,
    CopyNames,
    Cut,
    Paste,
    ReplaceText,
    AppendText,
    Capitalization,
    Budgets,
    // Navigate
    /// Campaigns, Ad sets, Ads (index in the level tabs).
    Level(usize),
    LevelUp,
    LevelDown,
    /// (where to, also select the rows on the way)
    Row(Move, bool),
    EditName,
    /// Edit mode (settings) ↔ Analytics mode (numbers).
    Analytics,
    /// Analytics mode: read the numbers again.
    RefreshNumbers,
    // Tabs and the rest
    CloseTab,
    NextTab,
    PrevTab,
    /// Tab number (0-based); 8 is the last tab.
    Tab(usize),
    Favorite,
    Settings,
    Help,
}

impl Cmd {
    /// Held down, the key repeats the command (moving through rows, undoing step by
    /// step). Other commands run once per press.
    fn repeats(self) -> bool {
        matches!(self, Cmd::Row(..) | Cmd::Undo | Cmd::Redo | Cmd::NextTab | Cmd::PrevTab)
    }
}

/// Where a shortcut works.
#[derive(Clone, Copy, PartialEq, Eq)]
enum When {
    /// Also while typing in a text box: the box has no use for the key.
    Always,
    /// Not while typing: the box uses the key (Ctrl+A, Ctrl+Z, Delete, the arrows…).
    NotTyping,
    /// Ctrl+C, Ctrl+X, Ctrl+V: they arrive as clipboard events, not as keys. Not while
    /// typing, nor while text of a label is selected (Ctrl+C copies that text).
    Clipboard,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Account,
    Edit,
    Navigate,
    Tabs,
}

impl Section {
    pub const ALL: [Section; 4] = [Section::Account, Section::Edit, Section::Navigate, Section::Tabs];

    pub fn title(self) -> &'static str {
        match self {
            Section::Account => "Download, check and post",
            Section::Edit => "Search and edit",
            Section::Navigate => "Navigate",
            Section::Tabs => "Tabs, favorites and windows",
        }
    }
}

pub struct Binding {
    pub cmd: Cmd,
    pub keys: KeyboardShortcut,
    when: When,
    pub section: Section,
    /// What it does, for Help → Keyboard shortcuts. Empty: another key for the line
    /// above (Ctrl+Y redoes, like Ctrl+Shift+Z).
    pub what: &'static str,
}

const fn b(cmd: Cmd, mods: Modifiers, key: Key, when: When, section: Section, what: &'static str) -> Binding {
    Binding { cmd, keys: KeyboardShortcut::new(mods, key), when, section, what }
}

const NONE: Modifiers = Modifiers::NONE;
const SHIFT: Modifiers = Modifiers::SHIFT;
const ALT: Modifiers = Modifiers::ALT;
const CTRL: Modifiers = Modifiers::COMMAND;
const CTRL_SHIFT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);
/// The Control key itself, also on a Mac, for keys whose Cmd form a Mac keeps for itself:
/// ⌘Tab switches apps, ⌘H and ⌥⌘H hide them. On Windows and Linux it is the same Ctrl.
const CONTROL: Modifiers = Modifiers::CTRL;
const CONTROL_SHIFT: Modifiers = Modifiers::CTRL.plus(Modifiers::SHIFT);
const CONTROL_ALT: Modifiers = Modifiers::CTRL.plus(Modifiers::ALT);

use Section::{Account, Edit, Navigate, Tabs};
use When::{Always, Clipboard, NotTyping};

pub const BINDINGS: &[Binding] = &[
    // Download, check and post.
    b(Cmd::OpenAccount, CTRL, Key::O, Always, Account, "Open an account"),
    b(Cmd::AddAccount, CTRL, Key::N, Always, Account, "Add an account in a new tab: a downloaded one, or one from Meta"),
    b(Cmd::Download, CTRL, Key::T, Always, Account, "Get recent changes: download from Meta (your changes are kept)"),
    b(Cmd::DownloadMore, CTRL_SHIFT, Key::T, Always, Account, "Get recent changes: the same download (it always brings pixels, conversions and audiences)"),
    b(Cmd::Check, CTRL, Key::K, Always, Account, "Check changes: Meta validates them and applies nothing"),
    b(Cmd::Post, CTRL, Key::P, Always, Account, "Post changes: shows what will be sent; nothing goes before you confirm"),
    b(Cmd::Import, CTRL, Key::I, Always, Account, "Import a CSV file"),
    b(Cmd::ImportText, CTRL_SHIFT, Key::I, Always, Account, "Import from text: paste rows"),
    b(Cmd::Save, CTRL, Key::S, Always, Account, "Save now (the editor also saves by itself)"),
    // Search and edit.
    b(Cmd::Find, CTRL, Key::F, Always, Edit, "Search the rows (name or id)"),
    b(Cmd::ClearFilters, CTRL, Key::L, Always, Edit, "Clear the search and the filters"),
    b(Cmd::SelectAll, CTRL, Key::A, NotTyping, Edit, "Select every row shown"),
    b(Cmd::MultipleChanges, CTRL_SHIFT, Key::B, Always, Edit, "Make multiple changes: paste rows from a spreadsheet"),
    b(Cmd::Undo, CTRL, Key::Z, NotTyping, Edit, "Undo"),
    b(Cmd::Redo, CTRL_SHIFT, Key::Z, NotTyping, Edit, "Redo"),
    b(Cmd::Redo, CTRL, Key::Y, NotTyping, Edit, ""),
    b(Cmd::RevertSelected, CTRL_SHIFT, Key::R, NotTyping, Edit, "Revert the changes of the selected rows"),
    b(Cmd::Delete, NONE, Key::Delete, NotTyping, Edit, "Delete the selected rows (on Meta when you post)"),
    // A Mac keyboard's delete key is Backspace (fn+delete sends Delete).
    #[cfg(target_os = "macos")]
    b(Cmd::Delete, NONE, Key::Backspace, NotTyping, Edit, ""),
    b(Cmd::Pause, CTRL_SHIFT, Key::P, NotTyping, Edit, "Pause the selected rows"),
    b(Cmd::Activate, CTRL_SHIFT, Key::A, NotTyping, Edit, "Activate the selected rows"),
    b(Cmd::Copy, CTRL, Key::C, Clipboard, Edit, "Copy the selected rows (also as a table, for a spreadsheet)"),
    b(Cmd::CopyNames, CTRL_SHIFT, Key::C, NotTyping, Edit, "Copy just the names"),
    b(Cmd::Cut, CTRL, Key::X, Clipboard, Edit, "Cut the selected rows: pasting moves them"),
    b(Cmd::Paste, CTRL, Key::V, Clipboard, Edit, "Paste into the selected campaign or ad set (rows from a spreadsheet: import them)"),
    b(Cmd::ReplaceText, CONTROL, Key::H, Always, Edit, "Replace text in the selected names"),
    b(Cmd::AppendText, CONTROL_SHIFT, Key::H, Always, Edit, "Append text to the selected names"),
    b(Cmd::Capitalization, CONTROL_ALT, Key::H, Always, Edit, "Change the capitalization of the selected names"),
    b(Cmd::Budgets, CTRL, Key::B, Always, Edit, "Change the budgets of the selected campaigns or ad sets"),
    // Navigate.
    b(Cmd::Row(Move::Up, false), NONE, Key::ArrowUp, NotTyping, Navigate, "Row above / below"),
    b(Cmd::Row(Move::Down, false), NONE, Key::ArrowDown, NotTyping, Navigate, ""),
    b(Cmd::Row(Move::First, false), NONE, Key::Home, NotTyping, Navigate, "First / last row"),
    b(Cmd::Row(Move::Last, false), NONE, Key::End, NotTyping, Navigate, ""),
    b(Cmd::Row(Move::PageUp, false), NONE, Key::PageUp, NotTyping, Navigate, "A page up / down"),
    b(Cmd::Row(Move::PageDown, false), NONE, Key::PageDown, NotTyping, Navigate, ""),
    b(Cmd::Row(Move::Up, true), SHIFT, Key::ArrowUp, NotTyping, Navigate, "Select up to the row above / below"),
    b(Cmd::Row(Move::Down, true), SHIFT, Key::ArrowDown, NotTyping, Navigate, ""),
    b(Cmd::Row(Move::First, true), SHIFT, Key::Home, NotTyping, Navigate, "Select up to the first / last row"),
    b(Cmd::Row(Move::Last, true), SHIFT, Key::End, NotTyping, Navigate, ""),
    b(Cmd::Row(Move::PageUp, true), SHIFT, Key::PageUp, NotTyping, Navigate, "Select a page up / down"),
    b(Cmd::Row(Move::PageDown, true), SHIFT, Key::PageDown, NotTyping, Navigate, ""),
    b(Cmd::LevelUp, ALT, Key::ArrowLeft, NotTyping, Navigate, "Up a level: ads → ad sets → campaigns"),
    b(Cmd::LevelDown, ALT, Key::ArrowRight, NotTyping, Navigate, "Down a level, into the selected rows"),
    b(Cmd::Level(0), CTRL, Key::Num1, Always, Navigate, "Campaigns / Ad sets / Ads"),
    b(Cmd::Level(1), CTRL, Key::Num2, Always, Navigate, ""),
    b(Cmd::Level(2), CTRL, Key::Num3, Always, Navigate, ""),
    b(Cmd::EditName, NONE, Key::F2, NotTyping, Navigate, "Edit the name of the selected row (in Properties)"),
    b(Cmd::Analytics, CTRL, Key::M, Always, Navigate, "Edit mode (the settings) / Analytics mode (what was spent and got in a period)"),
    b(Cmd::RefreshNumbers, NONE, Key::F5, Always, Navigate, "Analytics mode: read the numbers from Meta again"),
    // Tabs, favorites and windows.
    b(Cmd::CloseTab, CTRL, Key::W, Always, Tabs, "Close the tab"),
    b(Cmd::NextTab, CONTROL, Key::Tab, Always, Tabs, "Next tab"),
    b(Cmd::NextTab, CTRL, Key::PageDown, Always, Tabs, ""),
    b(Cmd::PrevTab, CONTROL_SHIFT, Key::Tab, Always, Tabs, "Previous tab"),
    b(Cmd::PrevTab, CTRL, Key::PageUp, Always, Tabs, ""),
    b(Cmd::Tab(0), ALT, Key::Num1, NotTyping, Tabs, "Go to tab 1 … 8"),
    b(Cmd::Tab(1), ALT, Key::Num2, NotTyping, Tabs, ""),
    b(Cmd::Tab(2), ALT, Key::Num3, NotTyping, Tabs, ""),
    b(Cmd::Tab(3), ALT, Key::Num4, NotTyping, Tabs, ""),
    b(Cmd::Tab(4), ALT, Key::Num5, NotTyping, Tabs, ""),
    b(Cmd::Tab(5), ALT, Key::Num6, NotTyping, Tabs, ""),
    b(Cmd::Tab(6), ALT, Key::Num7, NotTyping, Tabs, ""),
    b(Cmd::Tab(7), ALT, Key::Num8, NotTyping, Tabs, ""),
    b(Cmd::Tab(8), ALT, Key::Num9, NotTyping, Tabs, "Go to the last tab"),
    b(Cmd::Favorite, CTRL, Key::D, Always, Tabs, "Add to favorites (the selection, or the view when nothing is selected)"),
    b(Cmd::Settings, CTRL, Key::Comma, Always, Tabs, "Settings"),
    b(Cmd::Help, NONE, Key::F1, Always, Tabs, "This list of shortcuts"),
];

/// The first key of a command, for a menu's shortcut text.
pub fn shortcut(cmd: Cmd) -> Option<KeyboardShortcut> {
    BINDINGS.iter().find(|b| b.cmd == cmd).map(|b| b.keys)
}

/// A command's key as text, the way this system writes it ("Ctrl+Shift+P" on Windows and
/// Linux, "Shift+Cmd+P" on a Mac), for hints inside sentences. Menus and Help use egui's
/// `format_shortcut` instead, which shows a Mac's ⇧⌘ symbols.
pub fn key_text(cmd: Cmd) -> String {
    key_text_nth(cmd, 0)
}

/// Like [`key_text`], for the command's `nth` key (Redo: 0 is Ctrl+Shift+Z, 1 is Ctrl+Y).
pub fn key_text_nth(cmd: Cmd, nth: usize) -> String {
    BINDINGS
        .iter()
        .filter(|b| b.cmd == cmd)
        .nth(nth)
        .map(|b| b.keys.format(&ModifierNames::NAMES, cfg!(target_os = "macos")))
        .unwrap_or_default()
}

/// The key held to add to a selection with a click: Ctrl, or Cmd on a Mac (egui's
/// `command`).
pub const CLICK_MOD: &str = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };

/// The lines of Help → Keyboard shortcuts for one section: (keys, what they do). Keys
/// of one line are joined ("Ctrl+Shift+Z / Ctrl+Y"); a longer run shows its ends
/// ("Alt+1 … Alt+8").
pub fn lines(section: Section, fmt: impl Fn(&KeyboardShortcut) -> String) -> Vec<(String, &'static str)> {
    let mut out: Vec<(Vec<String>, &'static str)> = Vec::new();
    for b in BINDINGS.iter().filter(|b| b.section == section) {
        match out.last_mut() {
            Some(last) if b.what.is_empty() => last.0.push(fmt(&b.keys)),
            _ => out.push((vec![fmt(&b.keys)], b.what)),
        }
    }
    out.into_iter()
        .map(|(k, what)| {
            let keys = if k.len() > 2 { format!("{} … {}", k[0], k[k.len() - 1]) } else { k.join(" / ") };
            (keys, what)
        })
        .collect()
}

/// Pressed modifiers equal to a binding's. Ctrl is Cmd on a Mac (egui's `command`).
fn same_mods(pressed: Modifiers, want: Modifiers) -> bool {
    pressed.alt == want.alt && pressed.shift == want.shift && (pressed.command || pressed.ctrl) == (want.command || want.ctrl)
}

/// What was pressed this frame.
#[derive(Debug, Default, PartialEq)]
pub struct Pressed {
    pub cmds: Vec<Cmd>,
    /// Text of a paste (Ctrl+V outside a text box): `Cmd::Paste` is in `cmds` too.
    pub paste: Option<String>,
}

/// Take this frame's shortcuts out of the input. `typing`: a text box has the
/// keyboard; `label_selected`: text of a label is selected (Ctrl+C copies it).
pub fn read(i: &mut InputState, typing: bool, label_selected: bool) -> Pressed {
    let mut out = Pressed::default();
    let clipboard_ours = !typing && !label_selected;
    i.events.retain(|e| match e {
        Event::Copy if clipboard_ours => {
            out.cmds.push(Cmd::Copy);
            false
        }
        Event::Cut if clipboard_ours => {
            out.cmds.push(Cmd::Cut);
            false
        }
        // A paste goes to a selected label's text never: only text boxes take it.
        Event::Paste(text) if !typing => {
            out.cmds.push(Cmd::Paste);
            out.paste = Some(text.clone());
            false
        }
        Event::Key { key, pressed: true, repeat, modifiers, .. } => {
            let found = BINDINGS
                .iter()
                .find(|b| b.when != Clipboard && b.keys.logical_key == *key && same_mods(*modifiers, b.keys.modifiers));
            match found {
                Some(b) if typing && b.when == NotTyping => true,
                Some(b) => {
                    if !*repeat || b.cmd.repeats() {
                        out.cmds.push(b.cmd);
                    }
                    false
                }
                None => true,
            }
        }
        _ => true,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(mods: Modifiers, key: Key) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: mods }
    }

    fn press(events: Vec<Event>, typing: bool) -> (Pressed, Vec<Event>) {
        let mut i = InputState::default();
        i.events = events;
        let p = read(&mut i, typing, false);
        (p, i.events)
    }

    fn cmds(events: Vec<Event>) -> Vec<Cmd> {
        press(events, false).0.cmds
    }

    #[test]
    fn each_key_runs_its_command() {
        assert_eq!(cmds(vec![key(CTRL, Key::T)]), [Cmd::Download]);
        assert_eq!(cmds(vec![key(CTRL_SHIFT, Key::T)]), [Cmd::DownloadMore]);
        assert_eq!(cmds(vec![key(CTRL, Key::K)]), [Cmd::Check]);
        assert_eq!(cmds(vec![key(CTRL, Key::P)]), [Cmd::Post]);
        assert_eq!(cmds(vec![key(CTRL_SHIFT, Key::P)]), [Cmd::Pause], "never Post as well");
        assert_eq!(cmds(vec![key(CTRL_SHIFT, Key::A)]), [Cmd::Activate]);
        assert_eq!(cmds(vec![key(CTRL, Key::H)]), [Cmd::ReplaceText]);
        assert_eq!(cmds(vec![key(CTRL_SHIFT, Key::H)]), [Cmd::AppendText]);
        assert_eq!(cmds(vec![key(CTRL.plus(ALT), Key::H)]), [Cmd::Capitalization]);
        assert_eq!(cmds(vec![key(CTRL_SHIFT, Key::Z)]), [Cmd::Redo]);
        assert_eq!(cmds(vec![key(CTRL, Key::Y)]), [Cmd::Redo]);
        assert_eq!(cmds(vec![key(CTRL_SHIFT, Key::R)]), [Cmd::RevertSelected]);
        assert_eq!(cmds(vec![key(CTRL, Key::R)]), [], "only Ctrl+Shift+R reverts");
        assert_eq!(cmds(vec![key(SHIFT, Key::ArrowDown)]), [Cmd::Row(Move::Down, true)]);
        assert_eq!(cmds(vec![key(ALT, Key::ArrowLeft)]), [Cmd::LevelUp]);
        assert_eq!(cmds(vec![key(CTRL, Key::Num2)]), [Cmd::Level(1)]);
        assert_eq!(cmds(vec![key(ALT, Key::Num9)]), [Cmd::Tab(8)]);
        assert_eq!(cmds(vec![key(NONE, Key::T)]), [], "a plain letter is typing, not a shortcut");
    }

    /// A Mac keeps ⌘Tab and ⌘H for itself, so those commands also take the Control key
    /// itself (egui's `ctrl`, not `command`); on Windows and Linux both are the same Ctrl.
    #[test]
    fn the_control_key_itself_works_too() {
        assert_eq!(cmds(vec![key(Modifiers::CTRL, Key::Tab)]), [Cmd::NextTab]);
        assert_eq!(cmds(vec![key(Modifiers::CTRL.plus(SHIFT), Key::Tab)]), [Cmd::PrevTab]);
        assert_eq!(cmds(vec![key(Modifiers::CTRL, Key::H)]), [Cmd::ReplaceText]);
        assert_eq!(cmds(vec![key(Modifiers::CTRL.plus(ALT), Key::H)]), [Cmd::Capitalization]);
        assert_eq!(cmds(vec![key(CTRL, Key::Tab)]), [Cmd::NextTab], "Windows sends Ctrl as both");
    }

    /// Hints inside sentences name the keys the way this system writes them.
    #[test]
    fn key_text_follows_the_system() {
        if cfg!(target_os = "macos") {
            assert_eq!(key_text(Cmd::Find), "Cmd+F");
            assert_eq!(key_text(Cmd::Pause), "Shift+Cmd+P");
            assert_eq!(key_text(Cmd::ReplaceText), "Ctrl+H");
            assert_eq!(key_text(Cmd::Tab(0)), "Option+1");
            assert_eq!(cmds(vec![key(NONE, Key::Backspace)]), [Cmd::Delete], "a Mac's delete key");
        } else {
            assert_eq!(key_text(Cmd::Find), "Ctrl+F");
            assert_eq!(key_text(Cmd::Pause), "Ctrl+Shift+P");
            assert_eq!(key_text(Cmd::ReplaceText), "Ctrl+H");
            assert_eq!(key_text(Cmd::Tab(0)), "Alt+1");
            assert_eq!(cmds(vec![key(NONE, Key::Backspace)]), [], "Backspace deletes rows only on a Mac");
        }
        assert_eq!(key_text_nth(Cmd::Redo, 1), if cfg!(target_os = "macos") { "Cmd+Y" } else { "Ctrl+Y" });
        assert_eq!(key_text_nth(Cmd::Redo, 2), "", "Redo has two keys");
    }

    #[test]
    fn typing_keeps_the_text_keys() {
        let text_keys = vec![
            key(CTRL, Key::A),
            key(CTRL, Key::Z),
            key(CTRL_SHIFT, Key::Z),
            key(NONE, Key::Delete),
            key(NONE, Key::ArrowUp),
            key(SHIFT, Key::Home),
            Event::Copy,
            Event::Cut,
            Event::Paste("x".into()),
        ];
        let n = text_keys.len();
        let (p, left) = press(text_keys, true);
        assert!(p.cmds.is_empty(), "{:?}", p.cmds);
        assert_eq!(left.len(), n, "the text box still gets every one of them");
        // Ctrl+Shift+P is not Post while typing either.
        let (p, left) = press(vec![key(CTRL_SHIFT, Key::P)], true);
        assert!(p.cmds.is_empty() && left.len() == 1);
        // The keys a text box has no use for still work.
        let (p, left) = press(vec![key(CTRL, Key::K), key(CTRL, Key::T)], true);
        assert_eq!(p.cmds, [Cmd::Check, Cmd::Download]);
        assert!(left.is_empty());
    }

    #[test]
    fn clipboard_events() {
        let (p, left) = press(vec![Event::Copy, Event::Paste("a\tb".into())], false);
        assert_eq!(p.cmds, [Cmd::Copy, Cmd::Paste]);
        assert_eq!(p.paste.as_deref(), Some("a\tb"));
        assert!(left.is_empty());
        // Text selected in a label: Ctrl+C copies that text, not the rows.
        let mut i = InputState::default();
        i.events = vec![Event::Copy];
        assert!(read(&mut i, false, true).cmds.is_empty());
        assert_eq!(i.events.len(), 1);
    }

    #[test]
    fn held_keys_repeat_only_where_it_makes_sense() {
        let repeat = |mods, k| Event::Key { key: k, physical_key: None, pressed: true, repeat: true, modifiers: mods };
        assert_eq!(cmds(vec![repeat(NONE, Key::ArrowDown)]), [Cmd::Row(Move::Down, false)]);
        assert_eq!(cmds(vec![repeat(CTRL, Key::Z)]), [Cmd::Undo]);
        // A held Ctrl+T downloads once; the repeats are swallowed.
        let (p, left) = press(vec![repeat(CTRL, Key::T)], false);
        assert!(p.cmds.is_empty() && left.is_empty());
        let released = Event::Key { key: Key::T, physical_key: None, pressed: false, repeat: false, modifiers: CTRL };
        assert_eq!(cmds(vec![released]), []);
    }

    #[test]
    fn help_lines() {
        let fmt = |k: &KeyboardShortcut| k.format(&eframe::egui::ModifierNames::NAMES, false);
        let edit = lines(Section::Edit, fmt);
        assert!(edit.contains(&("Ctrl+Shift+Z / Ctrl+Y".to_string(), "Redo")), "{edit:?}");
        assert!(edit.contains(&("Ctrl+Alt+H".to_string(), "Change the capitalization of the selected names")));
        let nav = lines(Section::Navigate, fmt);
        assert!(nav.contains(&("Up / Down".to_string(), "Row above / below")), "{nav:?}");
        assert!(nav.contains(&("Ctrl+1 … Ctrl+3".to_string(), "Campaigns / Ad sets / Ads")));
        let tabs = lines(Section::Tabs, fmt);
        assert!(tabs.contains(&("Alt+1 … Alt+8".to_string(), "Go to tab 1 … 8")), "{tabs:?}");
        assert!(tabs.contains(&("Alt+9".to_string(), "Go to the last tab")));
    }

    #[test]
    fn every_key_once_and_every_line_named() {
        for (i, a) in BINDINGS.iter().enumerate() {
            for b in &BINDINGS[i + 1..] {
                assert!(
                    !(a.keys.logical_key == b.keys.logical_key && a.keys.modifiers == b.keys.modifiers),
                    "{:?} and {:?} share a key",
                    a.cmd,
                    b.cmd
                );
            }
        }
        // A line without words continues the one above it, in the same section.
        assert!(!BINDINGS[0].what.is_empty());
        for w in BINDINGS.windows(2) {
            if w[1].what.is_empty() {
                assert_eq!(w[0].section, w[1].section, "{:?}", w[1].cmd);
            }
        }
    }
}
