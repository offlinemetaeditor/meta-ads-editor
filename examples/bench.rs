//! Times the work the GUI does per frame / per edit on a real workspace (read-only).
use std::time::Instant;

fn t<R>(label: &str, n: u32, mut f: impl FnMut() -> R) -> R {
    let start = Instant::now();
    let mut r = f();
    for _ in 1..n {
        r = f();
    }
    println!("{label:<34} {:>8.2} ms", start.elapsed().as_secs_f64() * 1000.0 / n as f64);
    r
}

fn main() {
    let path = std::env::args().nth(1).expect("workspace path");
    let ws = t("load workspace", 1, || mae::model::Workspace::load(std::path::Path::new(&path)).unwrap());
    println!("entities: {}", ws.entities.len());
    t("modified_count (every frame)", 20, || ws.modified_count());
    t("Stats::compute (every edit)", 20, || mae::view::Stats::compute(&ws));
    t("tree (every frame)", 20, || mae::view::tree(&ws, "", mae::view::TreeShow::All, mae::view::TreeSort::NameAsc).len());
    t("clone workspace (push/check/pull)", 5, || ws.clone().entities.len());
    t("serialize (autosave)", 3, || serde_json::to_vec(&ws).unwrap().len());
}
