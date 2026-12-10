//! Puts the logo in mae.exe and mae-gui.exe (Windows resource, 16 to 256 px), so Explorer,
//! shortcuts and a pinned taskbar button show it. assets/logo.svg is the source;
//! assets/mae.ico has its sizes, and assets/logo-64.png is the windows' own icon
//! (`app_icon` in gui.rs).

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/mae.ico");
    let dir = |var: &str| PathBuf::from(std::env::var(var).unwrap_or_else(|_| panic!("cargo sets {var}")));
    let ico = dir("CARGO_MANIFEST_DIR").join("assets").join("mae.ico");
    let rc = dir("OUT_DIR").join("mae.rc");
    // The resource compiler takes forward slashes, and reads backslashes as escapes.
    let path = ico.display().to_string().replace('\\', "/");
    std::fs::write(&rc, format!("1 ICON \"{path}\"\n")).expect("writing mae.rc");
    // Without a resource compiler (another OS, no Windows SDK) the programs only lack the icon;
    // a compiler that fails stops the build.
    if let Err(e) = embed_resource::compile(&rc, embed_resource::NONE).manifest_optional() {
        panic!("could not put the icon in the programs: {e:?}");
    }
}
