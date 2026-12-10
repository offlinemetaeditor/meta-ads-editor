//! Background image loading for previews: download, shrink, cache on disk, hand
//! textures to the UI.
//!
//! Images come from Meta's CDN with signed links that expire after some days. Files
//! are cached under a stable key (creative id, image hash, video id), so an image seen
//! once keeps working offline. When every stored link fails, a fresh one is asked
//! from the Graph API and tried.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use serde_json::{Value, json};

use crate::api::Graph;
use crate::view::{Media, Refresh};

const WORKERS: usize = 4;
/// Big preview textures kept in memory (each up to ~2 MB).
const MAX_BIG: usize = 40;
/// Images whose links expired wait this long for others, to be looked up together.
const HASH_WAIT: Duration = Duration::from_millis(200);
/// Image hashes per lookup (`act/adimages?hashes=[…]`): one call for a whole screen.
const HASH_BATCH: usize = 50;

/// Links Meta gave during this session, by what they show (`refresh_key`), with the
/// size they were asked at: other sizes and other views of the same image use them
/// instead of asking again.
type Fresh = Arc<Mutex<HashMap<String, (u32, Vec<String>)>>>;

/// Image links found while refreshing, for the account's previews: (ad account, image
/// hash, url, permalink url).
pub type LearnedImage = (String, String, String, String);

#[derive(Clone, Copy, Debug)]
pub enum ThumbView {
    Ready { id: egui::TextureId, size: egui::Vec2 },
    Loading,
    Failed,
}

enum State {
    Loading,
    Ready(TextureHandle),
    Failed(String),
}

struct Req {
    key: String,
    urls: Vec<String>,
    refresh: Refresh,
    max_dim: u32,
}

pub struct Thumbs {
    req_tx: Sender<Req>,
    done_rx: Receiver<(String, Result<ColorImage, String>)>,
    states: HashMap<String, State>,
    big: VecDeque<String>,
    /// Graph client used to refresh expired links (set by the app once it has one).
    pub graph: Arc<Mutex<Option<Graph>>>,
    token_failed: Arc<AtomicBool>,
    learned: Arc<Mutex<Vec<LearnedImage>>>,
}

pub fn cache_dir() -> PathBuf {
    crate::model::data_dir().join("thumbs")
}

/// What a worker did with a request.
enum Load {
    Done(Result<ColorImage, String>),
    /// Its image's links expired: it goes to the hash lookup, with others.
    NeedsHashLookup,
}

impl Thumbs {
    pub fn new(ctx: egui::Context) -> Self {
        let (req_tx, req_rx) = channel::<Req>();
        let (done_tx, done_rx) = channel();
        let (hash_tx, hash_rx) = channel::<Req>();
        let req_rx = Arc::new(Mutex::new(req_rx));
        let graph: Arc<Mutex<Option<Graph>>> = Arc::new(Mutex::new(None));
        let token_failed = Arc::new(AtomicBool::new(false));
        let fresh: Fresh = Arc::new(Mutex::new(HashMap::new()));
        let learned: Arc<Mutex<Vec<LearnedImage>>> = Arc::new(Mutex::new(Vec::new()));
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(25))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) meta-ads-editor")
            .build()
            .expect("http client");
        for _ in 0..WORKERS {
            let req_rx = req_rx.clone();
            let done_tx = done_tx.clone();
            let hash_tx = hash_tx.clone();
            let ctx = ctx.clone();
            let graph = graph.clone();
            let token_failed = token_failed.clone();
            let fresh = fresh.clone();
            let http = http.clone();
            std::thread::spawn(move || {
                loop {
                    let req = match req_rx.lock().unwrap().recv() {
                        Ok(r) => r,
                        Err(_) => return,
                    };
                    match load(&req, &http, &graph, &token_failed, &fresh) {
                        Load::Done(result) => {
                            if done_tx.send((req_key(&req.key, req.max_dim), result)).is_err() {
                                return;
                            }
                            ctx.request_repaint();
                        }
                        Load::NeedsHashLookup => {
                            if hash_tx.send(req).is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
        let lookup = HashLookup { graph: graph.clone(), token_failed: token_failed.clone(), fresh, learned: learned.clone() };
        let (again_tx, ctx2) = (req_tx.clone(), ctx.clone());
        std::thread::spawn(move || lookup.run(&hash_rx, &again_tx, &done_tx, &ctx2));
        Thumbs { req_tx, done_rx, states: HashMap::new(), big: VecDeque::new(), graph, token_failed, learned }
    }

    /// Image links found while refreshing since the last call: the account keeps them
    /// (`Workspace::images`), so they work again after a restart.
    pub fn take_learned(&self) -> Vec<LearnedImage> {
        self.learned.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default()
    }

    /// Turn finished downloads into textures. Call once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((key, result)) = self.done_rx.try_recv() {
            match result {
                Ok(img) => {
                    let tex = ctx.load_texture(&key, img, TextureOptions::LINEAR);
                    self.states.insert(key, State::Ready(tex));
                }
                Err(e) => {
                    self.states.insert(key, State::Failed(e));
                }
            }
        }
    }

    /// The texture for `media` at up to `max_dim` pixels, starting the download if
    /// needed.
    pub fn get(&mut self, media: &Media, max_dim: u32) -> ThumbView {
        let key = req_key(&media.key, max_dim);
        match self.states.get(&key) {
            Some(State::Ready(t)) => ThumbView::Ready { id: t.id(), size: t.size_vec2() },
            Some(State::Loading) => ThumbView::Loading,
            Some(State::Failed(_)) => ThumbView::Failed,
            None => {
                self.states.insert(key.clone(), State::Loading);
                if max_dim > 200 {
                    self.big.push_back(key.clone());
                    while self.big.len() > MAX_BIG {
                        if let Some(old) = self.big.pop_front() {
                            self.states.remove(&old);
                        }
                    }
                }
                let _ = self.req_tx.send(Req {
                    key: media.key.clone(),
                    urls: media.urls.clone(),
                    refresh: media.refresh.clone(),
                    max_dim,
                });
                ThumbView::Loading
            }
        }
    }

    pub fn error(&self, media: &Media, max_dim: u32) -> Option<&str> {
        match self.states.get(&req_key(&media.key, max_dim)) {
            Some(State::Failed(e)) => Some(e),
            _ => None,
        }
    }

    /// After logging in again: look the token up again and retry failed images.
    pub fn reset_token(&mut self) {
        self.token_failed.store(false, Ordering::SeqCst);
        self.retry_failed();
    }

    /// Size of the image cache on disk, in bytes.
    pub fn disk_usage() -> u64 {
        let mut total = 0;
        for tier in ["big", "small"] {
            if let Ok(rd) = std::fs::read_dir(cache_dir().join(tier)) {
                total += rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum::<u64>();
            }
        }
        total
    }

    /// Delete the image cache on disk (images on screen stay until restart).
    pub fn clear_disk_cache() -> std::io::Result<()> {
        match std::fs::remove_dir_all(cache_dir()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Forget failures so they are tried again (e.g. after the token became available).
    pub fn retry_failed(&mut self) {
        self.states.retain(|_, s| !matches!(s, State::Failed(_)));
    }
}

fn req_key(key: &str, max_dim: u32) -> String {
    format!("{key}@{max_dim}")
}

fn cache_path(key: &str, max_dim: u32) -> PathBuf {
    let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let tier = if max_dim > 200 { "big" } else { "small" };
    cache_dir().join(tier).join(format!("{safe}.jpg"))
}

/// What a refresh is about, for `Fresh`: the same image whatever the view or size (a
/// creative's thumbnail is asked at a size, kept with it).
fn refresh_key(r: &Refresh) -> Option<(String, u32)> {
    match r {
        Refresh::None => None,
        Refresh::Creative(id, size) => Some((format!("cr:{id}"), *size)),
        Refresh::Video(id) => Some((format!("vid:{id}"), 0)),
        Refresh::ImageHash(_, hash) => Some((format!("img:{hash}"), 0)),
        Refresh::Page(id) => Some((format!("page:{id}"), 0)),
        Refresh::Instagram(id) => Some((format!("ig:{id}"), 0)),
    }
}

/// Links Meta gave this session for the same image, at least as big as `r` asks.
fn known_links(fresh: &Fresh, r: &Refresh) -> Option<Vec<String>> {
    let (k, size) = refresh_key(r)?;
    fresh.lock().ok()?.get(&k).filter(|(s, _)| *s >= size).map(|(_, urls)| urls.clone())
}

fn remember(fresh: &Fresh, r: &Refresh, urls: &[String]) {
    if let Some((k, size)) = refresh_key(r)
        && !urls.is_empty()
        && let Ok(mut f) = fresh.lock()
        && f.get(&k).is_none_or(|(s, _)| *s <= size)
    {
        f.insert(k, (size, urls.to_vec()));
    }
}

fn load(req: &Req, http: &reqwest::blocking::Client, graph: &Mutex<Option<Graph>>, token_failed: &AtomicBool, fresh: &Fresh) -> Load {
    let cached = cache_path(&req.key, req.max_dim);
    if let Ok(bytes) = std::fs::read(&cached)
        && let Ok((img, _)) = decode(&bytes, req.max_dim)
    {
        return Load::Done(Ok(to_color_image(&img)));
    }
    let mut last_err = String::from("no image link");
    // A link whose end (`oe`) has passed is not worth a try.
    let now = chrono::Utc::now().timestamp();
    let live: Vec<String> = req.urls.iter().filter(|u| crate::model::cdn_expiry(u).is_none_or(|t| t > now)).cloned().collect();
    let mut bytes = fetch_any(http, &live, &mut last_err);
    // Links Meta gave this session for the same image (another size, another view).
    if bytes.is_none()
        && let Some(urls) = known_links(fresh, &req.refresh)
    {
        bytes = fetch_any(http, &urls, &mut last_err);
    }
    let mut refreshed = false;
    if bytes.is_none() && req.refresh != Refresh::None {
        if matches!(req.refresh, Refresh::ImageHash(..)) {
            return Load::NeedsHashLookup;
        }
        match graph_client(graph, token_failed) {
            Some(g) => match fresh_urls(&g, &req.refresh) {
                Ok(urls) => {
                    remember(fresh, &req.refresh, &urls);
                    bytes = fetch_any(http, &urls, &mut last_err);
                    refreshed = true;
                }
                Err(e) => last_err = e,
            },
            None => last_err = format!("{last_err} (and no access token to get a fresh link)"),
        }
    }
    let Some(bytes) = bytes else { return Load::Done(Err(last_err)) };
    let (mut img, natural) = match decode(&bytes, req.max_dim) {
        Ok(x) => x,
        Err(e) => return Load::Done(Err(e)),
    };
    if wants_bigger_cover(req.max_dim, natural, refreshed)
        && let Some(better) = bigger_cover(req, http, graph, token_failed, fresh, &img)
    {
        img = better;
    }
    if let Some(dir) = cached.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::File::create(&cached) {
        let rgb = img.to_rgb8();
        let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 85).encode_image(&rgb);
    }
    Load::Done(Ok(to_color_image(&img)))
}

/// Flexible creatives store a tiny video frame (90x160). For a big preview, Meta is asked
/// for the full-size cover instead: only when the image (`natural`, its long side) is
/// smaller than asked for and under 400 px, and not right after asking for its link,
/// which gives the same answer.
fn wants_bigger_cover(max_dim: u32, natural: u32, refreshed: bool) -> bool {
    max_dim > 200 && natural < max_dim.min(400) && !refreshed
}

/// A video's or creative's cover bigger than `img`, from links Meta gives now.
fn bigger_cover(
    req: &Req,
    http: &reqwest::blocking::Client,
    graph: &Mutex<Option<Graph>>,
    token_failed: &AtomicBool,
    fresh: &Fresh,
    img: &image::DynamicImage,
) -> Option<image::DynamicImage> {
    if !matches!(req.refresh, Refresh::Video(_) | Refresh::Creative(..)) {
        return None;
    }
    let g = graph_client(graph, token_failed)?;
    let urls = fresh_urls(&g, &req.refresh).ok()?;
    remember(fresh, &req.refresh, &urls);
    let (better, _) = decode(&fetch_any(http, &urls, &mut String::new())?, req.max_dim).ok()?;
    let long_side = |i: &image::DynamicImage| i.width().max(i.height());
    (long_side(&better) > long_side(img)).then_some(better)
}

/// Looks expired image links up in batches. A request whose image links expired waits
/// a moment for others; then one `adimages?hashes=[…]` call per account answers them
/// all, and they go back to the workers with the fresh links.
struct HashLookup {
    graph: Arc<Mutex<Option<Graph>>>,
    token_failed: Arc<AtomicBool>,
    fresh: Fresh,
    learned: Arc<Mutex<Vec<LearnedImage>>>,
}

impl HashLookup {
    fn run(&self, rx: &Receiver<Req>, again: &Sender<Req>, done: &Sender<(String, Result<ColorImage, String>)>, ctx: &egui::Context) {
        let hash_of = |r: &Req| match &r.refresh {
            Refresh::ImageHash(act, hash) => (act.clone(), hash.clone()),
            _ => (String::new(), String::new()),
        };
        while let Ok(first) = rx.recv() {
            let mut waiting = vec![first];
            let until = Instant::now() + HASH_WAIT;
            while let Ok(r) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                waiting.push(r);
            }
            let mut by_account: HashMap<String, Vec<Req>> = HashMap::new();
            for r in waiting {
                by_account.entry(hash_of(&r).0).or_default().push(r);
            }
            for (act, mut reqs) in by_account {
                while !reqs.is_empty() {
                    let rest = reqs.split_off(reqs.len().min(HASH_BATCH));
                    let batch = std::mem::replace(&mut reqs, rest);
                    let found = self.look_up(&act, &batch);
                    for r in batch {
                        let (_, hash) = hash_of(&r);
                        let failed = |e: String| (req_key(&r.key, r.max_dim), Err(e));
                        match &found {
                            Ok(links) => match links.get(&hash) {
                                Some(urls) => {
                                    let _ = again.send(Req { urls: urls.clone(), refresh: Refresh::None, ..r });
                                }
                                None => {
                                    let _ = done.send(failed("Meta has no such image in this account any more".into()));
                                }
                            },
                            Err(e) => {
                                let _ = done.send(failed(e.clone()));
                            }
                        }
                    }
                    ctx.request_repaint();
                }
            }
        }
    }

    /// One call for the batch's images: hash → its links.
    fn look_up(&self, act: &str, batch: &[Req]) -> Result<HashMap<String, Vec<String>>, String> {
        let g = graph_client(&self.graph, &self.token_failed).ok_or("the image link expired, and there is no access token to get a fresh one")?;
        let mut hashes: Vec<&str> = batch
            .iter()
            .filter_map(|r| match &r.refresh {
                Refresh::ImageHash(_, h) => Some(h.as_str()),
                _ => None,
            })
            .collect();
        hashes.sort_unstable();
        hashes.dedup();
        let params = [("hashes", json!(hashes).to_string()), ("fields", "hash,url,permalink_url".to_string())];
        let rows = g.get_all(&format!("{act}/adimages"), &params, HASH_BATCH, &mut |_| {}).map_err(|e| e.to_string())?;
        let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
        let mut out = HashMap::new();
        for v in rows {
            let Some(hash) = s(&v, "hash") else { continue };
            let (url, permalink) = (s(&v, "url"), s(&v, "permalink_url"));
            let urls: Vec<String> = [url.clone(), permalink.clone()].into_iter().flatten().collect();
            remember(&self.fresh, &Refresh::ImageHash(act.to_string(), hash.clone()), &urls);
            if let Ok(mut l) = self.learned.lock() {
                l.push((act.to_string(), hash.clone(), url.unwrap_or_default(), permalink.unwrap_or_default()));
            }
            out.insert(hash, urls);
        }
        Ok(out)
    }
}

/// The image at most `max_dim` pixels on its long side, and its own long side.
fn decode(bytes: &[u8], max_dim: u32) -> Result<(image::DynamicImage, u32), String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("not an image: {e}"))?;
    let natural = img.width().max(img.height());
    Ok((if natural > max_dim { img.thumbnail(max_dim, max_dim) } else { img }, natural))
}

fn to_color_image(img: &image::DynamicImage) -> ColorImage {
    let rgba = img.to_rgba8();
    ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw())
}

fn fetch_any(http: &reqwest::blocking::Client, urls: &[String], last_err: &mut String) -> Option<Vec<u8>> {
    for u in urls.iter().filter(|u| u.starts_with("http")) {
        match http.get(u).send() {
            Ok(r) if r.status().is_success() => match r.bytes() {
                Ok(b) if !b.is_empty() => return Some(b.to_vec()),
                Ok(_) => *last_err = "empty response".into(),
                Err(e) => *last_err = format!("download failed: {}", e.without_url()),
            },
            Ok(r) => *last_err = format!("HTTP {} (link expired?)", r.status().as_u16()),
            Err(e) => *last_err = format!("download failed: {}", e.without_url()),
        }
    }
    None
}

/// The Graph client for refreshing links: the app's, or one made from the stored
/// token (looked up once).
fn graph_client(graph: &Mutex<Option<Graph>>, token_failed: &AtomicBool) -> Option<Graph> {
    let mut g = graph.lock().unwrap();
    if let Some(g) = g.as_ref() {
        return Some(g.clone());
    }
    if token_failed.load(Ordering::SeqCst) {
        return None;
    }
    match crate::token::resolve_token().and_then(|t| Graph::new(t, crate::model::DEFAULT_API_VERSION)) {
        Ok(client) => {
            *g = Some(client.clone());
            Some(client)
        }
        Err(_) => {
            token_failed.store(true, Ordering::SeqCst);
            None
        }
    }
}

fn fresh_urls(g: &Graph, refresh: &Refresh) -> Result<Vec<String>, String> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    match refresh {
        Refresh::None => Ok(Vec::new()),
        Refresh::Creative(id, size) => {
            let v = g
                .get(id, &[("fields", "thumbnail_url".into()), ("thumbnail_width", size.to_string()), ("thumbnail_height", size.to_string())])
                .map_err(|e| e.to_string())?;
            Ok(s(&v, "thumbnail_url").into_iter().collect())
        }
        Refresh::Video(id) => {
            let v = g.get(id, &[("fields", "picture,thumbnails{uri,is_preferred,width}".into())]).map_err(|e| e.to_string())?;
            let mut thumbs: Vec<(bool, u64, String)> = v
                .pointer("/thumbnails/data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| {
                    Some((
                        t.get("is_preferred").and_then(Value::as_bool).unwrap_or(false),
                        t.get("width").and_then(Value::as_u64).unwrap_or(0),
                        s(t, "uri")?,
                    ))
                })
                .collect();
            thumbs.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
            let mut urls: Vec<String> = thumbs.into_iter().map(|t| t.2).collect();
            urls.extend(s(&v, "picture"));
            Ok(urls)
        }
        Refresh::Page(id) => {
            let v = g.get(id, &[("fields", "picture.width(160).height(160)".into())]).map_err(|e| e.to_string())?;
            Ok(v.pointer("/picture/data/url").and_then(Value::as_str).map(str::to_string).into_iter().collect())
        }
        Refresh::Instagram(id) => {
            let v = g.get(id, &[("fields", "profile_picture_url".into())]).map_err(|e| e.to_string())?;
            Ok(s(&v, "profile_picture_url").into_iter().collect())
        }
        Refresh::ImageHash(act, hash) => {
            let v = g
                .get(&format!("{act}/adimages"), &[("hashes", json!([hash]).to_string()), ("fields", "url,permalink_url".into())])
                .map_err(|e| e.to_string())?;
            let first = v.pointer("/data/0").cloned().unwrap_or(Value::Null);
            Ok([s(&first, "url"), s(&first, "permalink_url")].into_iter().flatten().collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn a_bigger_cover_is_asked_for_only_when_it_helps() {
        assert!(wants_bigger_cover(720, 160, false), "a 90x160 frame for the big preview");
        assert!(wants_bigger_cover(320, 160, false), "and for the picker");
        assert!(!wants_bigger_cover(320, 1080, false), "the picker's 320 px out of a big image: nothing better to get");
        assert!(!wants_bigger_cover(720, 600, false));
        assert!(!wants_bigger_cover(720, 160, true), "its link was just asked for: the same answer");
        assert!(!wants_bigger_cover(128, 90, false), "small views take the frame");
    }

    #[test]
    fn links_found_once_serve_every_size_that_fits() {
        let fresh: Fresh = Arc::new(Mutex::new(HashMap::new()));
        remember(&fresh, &Refresh::Creative("c1".into(), 128), &["small".into()]);
        assert_eq!(known_links(&fresh, &Refresh::Creative("c1".into(), 128)), Some(vec!["small".to_string()]));
        assert_eq!(known_links(&fresh, &Refresh::Creative("c1".into(), 600)), None, "too small for the big preview");
        remember(&fresh, &Refresh::Creative("c1".into(), 600), &["big".into()]);
        assert_eq!(known_links(&fresh, &Refresh::Creative("c1".into(), 128)), Some(vec!["big".to_string()]), "the big one serves the table too");
        remember(&fresh, &Refresh::Creative("c1".into(), 128), &["small again".into()]);
        assert_eq!(known_links(&fresh, &Refresh::Creative("c1".into(), 600)), Some(vec!["big".to_string()]), "never replaced by a smaller one");
        assert_eq!(known_links(&fresh, &Refresh::Video("c1".into())), None);
    }

    /// A Graph mock answering `act_1/adimages` with a link per hash asked; counts calls.
    fn mock() -> (String, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    reader.read_line(&mut h).unwrap();
                    if h == "\r\n" || h.is_empty() {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                log.lock().unwrap().push(target.clone());
                let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
                let q: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
                let hashes: Vec<String> = serde_json::from_str(q.get("hashes").map_or("[]", |s| s.as_str())).unwrap_or_default();
                let data: Vec<Value> =
                    hashes.iter().filter(|h| *h != "gone").map(|h| json!({"hash": h, "url": format!("https://cdn/{h}.jpg"), "permalink_url": ""})).collect();
                let text = json!({ "data": data }).to_string();
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[test]
    fn expired_image_links_are_looked_up_together() {
        let (base, seen) = mock();
        let mut g = Graph::new("t".into(), "v26.0").unwrap();
        g.base_url = base;
        let lookup = HashLookup {
            graph: Arc::new(Mutex::new(Some(g))),
            token_failed: Arc::new(AtomicBool::new(false)),
            fresh: Arc::new(Mutex::new(HashMap::new())),
            learned: Arc::new(Mutex::new(Vec::new())),
        };
        let (tx, rx) = channel::<Req>();
        let (again_tx, again_rx) = channel::<Req>();
        let (done_tx, done_rx) = channel();
        // A screen of images whose links expired, two sizes of one of them, and one Meta
        // no longer has; they arrive within the wait.
        let hashes = ["h0", "h1", "h2", "h3", "h4", "h5", "h6", "h7", "h8", "h9", "h0", "gone"];
        for (i, h) in hashes.iter().enumerate() {
            let max_dim = if i == 10 { 720 } else { 128 };
            tx.send(Req { key: format!("img-{h}"), urls: vec![], refresh: Refresh::ImageHash("act_1".into(), (*h).into()), max_dim }).unwrap();
        }
        drop(tx);
        lookup.run(&rx, &again_tx, &done_tx, &egui::Context::default());

        assert_eq!(seen.lock().unwrap().len(), 1, "one call for the whole screen: {:?}", seen.lock().unwrap());
        let back: Vec<Req> = again_rx.try_iter().collect();
        assert_eq!(back.len(), 11, "each goes back to the workers with its fresh link");
        assert!(back.iter().all(|r| r.refresh == Refresh::None && r.urls.len() == 1));
        assert!(back.iter().any(|r| r.max_dim == 720 && r.urls == ["https://cdn/h0.jpg"]));
        let failed: Vec<(String, Result<ColorImage, String>)> = done_rx.try_iter().collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, "img-gone@128");
        // The links are kept: for this session, and for the account (`take_learned`).
        assert_eq!(known_links(&lookup.fresh, &Refresh::ImageHash("act_1".into(), "h3".into())), Some(vec!["https://cdn/h3.jpg".to_string()]));
        assert_eq!(lookup.learned.lock().unwrap().len(), 10);
    }
}
