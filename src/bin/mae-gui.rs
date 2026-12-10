//! `mae-gui [account] [entity id]`: graphical front end of the Meta Ads offline editor.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> eframe::Result<()> {
    let mut args = std::env::args().skip(1);
    let account = args.next();
    let focus = args.next();
    mae::gui::run(account, focus)
}
