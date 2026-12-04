// Open CD: a 3D shelf of CD cases for your local and Jellyfin music library.
// Rust backend (replaces Electron's main.js / scanner.js); the shelf itself is the same page, shown in the system webview.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod media;
mod online;
mod scanner;

use regex::Regex;
use scanner::{Album, Lib};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::http::{Request, Response};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;

// ---------------- shared state ----------------
pub struct Dirs { pub user: PathBuf, pub covers: PathBuf, pub big: PathBuf, pub lyrics: PathBuf, pub spines: PathBuf, pub discs: PathBuf }
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct JfLib { pub albums: Vec<Album>, pub at: i64 }
pub struct Albums { pub list: Vec<Album>, pub map: HashMap<String, usize> }

pub struct Core {
    pub app: AppHandle,
    pub d: Dirs,
    pub lib: Mutex<Lib>,
    pub meta: Mutex<Value>,
    pub st: Mutex<Value>,
    pub jc: Mutex<Value>,
    pub jl: Mutex<JfLib>,
    pub alb: Mutex<Arc<Albums>>,
    pub covers: Mutex<HashSet<String>>,
    pub spines: Mutex<HashSet<String>>,
    pub dirty: AtomicU8,
    pub scan: Mutex<(bool, Option<bool>)>,
    pub jf_busy: AtomicBool,
    pub ready: Mutex<(Vec<String>, bool)>,
    pub http: reqwest::Client,
}
static CORE: OnceLock<Core> = OnceLock::new();
pub fn core() -> &'static Core { CORE.get().expect("core") }
pub fn emit<S: Serialize + Clone>(ch: &str, v: S) { let _ = core().app.emit(ch, v); }
pub fn now_ms() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0) }

// ---------------- small JSON stores in the user data folder ----------------
pub const LIB: u8 = 1; pub const META: u8 = 2; pub const ST: u8 = 4; pub const JC: u8 = 8; pub const JL: u8 = 16;
fn write_json(name: &str, bytes: Vec<u8>) {
    let dir = &core().d.user; let _ = std::fs::create_dir_all(dir);
    let p = dir.join(name); let tmp = dir.join(format!("{name}.tmp"));
    if let Err(e) = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &p)) { eprintln!("save failed {name}: {e}"); }
}
pub fn save_now(which: u8) {
    let c = core(); c.dirty.fetch_and(!which, Ordering::SeqCst);
    if which & LIB != 0 { let b = serde_json::to_vec(&*c.lib.lock().unwrap()).unwrap(); write_json("library.json", b); }
    if which & META != 0 { let b = serde_json::to_vec(&*c.meta.lock().unwrap()).unwrap(); write_json("meta.json", b); }
    if which & ST != 0 { let b = serde_json::to_vec(&*c.st.lock().unwrap()).unwrap(); write_json("settings.json", b); }
    if which & JC != 0 { let b = serde_json::to_vec(&*c.jc.lock().unwrap()).unwrap(); write_json("jellyfin.json", b); }
    if which & JL != 0 { let b = serde_json::to_vec(&*c.jl.lock().unwrap()).unwrap(); write_json("jellyfin-library.json", b); }
}
pub fn save_later(which: u8) { core().dirty.fetch_or(which, Ordering::SeqCst); }
fn load_json<T: for<'a> Deserialize<'a> + Default>(dir: &Path, name: &str) -> T {
    std::fs::read(dir.join(name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn obj(v: &mut Value) -> &mut Map<String, Value> { if !v.is_object() { *v = json!({}); } v.as_object_mut().unwrap() }
fn meta_album<'a>(meta: &'a mut Value, id: &str) -> &'a mut Map<String, Value> { obj(obj(meta).entry("albums").or_insert(json!({}))).entry(id.to_string()).or_insert(json!({})); obj(&mut meta["albums"][id]) }

// ---------------- albums ----------------
pub fn rebuild() {
    let c = core();
    let mut list = scanner::build_albums(&c.lib.lock().unwrap());
    list.extend(c.jl.lock().unwrap().albums.iter().cloned());
    let map = list.iter().enumerate().map(|(i, a)| (a.id.clone(), i)).collect();
    *c.alb.lock().unwrap() = Arc::new(Albums { list, map });
}
fn albums() -> Arc<Albums> { core().alb.lock().unwrap().clone() }
fn has_album(id: &str) -> bool { albums().map.contains_key(id) }
fn list_dir(p: &Path) -> HashSet<String> { std::fs::read_dir(p).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default() }
pub fn refresh_cover_set() { *core().covers.lock().unwrap() = list_dir(&core().d.covers); }
fn refresh_spine_set() { *core().spines.lock().unwrap() = list_dir(&core().d.spines); }
fn sig() -> String { scanner::fnv(&albums().list.iter().map(|a| format!("{}:{}", a.id, a.tracks.len())).collect::<Vec<_>>().join(",")) }
pub fn payload() -> Value {
    let c = core(); let al = albums();
    let covers = c.covers.lock().unwrap(); let spines = c.spines.lock().unwrap(); let meta = c.meta.lock().unwrap();
    let list: Vec<Value> = al.list.iter().map(|a| {
        let mut v = serde_json::to_value(a).unwrap(); let o = v.as_object_mut().unwrap();
        o.insert("thumb".into(), json!(covers.contains(&format!("{}.jpg", a.id))));
        let spc = if spines.contains(&format!("{}.o.jpg", a.id)) { json!("o") } else if spines.contains(&format!("{}.b.jpg", a.id)) { json!("b") } else { Value::Null };
        o.insert("spc".into(), spc);
        o.insert("m".into(), meta.get("albums").and_then(|m| m.get(&a.id)).cloned().unwrap_or(Value::Null));
        v
    }).collect();
    let sig = scanner::fnv(&al.list.iter().map(|a| format!("{}:{}", a.id, a.tracks.len())).collect::<Vec<_>>().join(","));
    json!({ "sig": sig, "roots": c.lib.lock().unwrap().roots, "albums": list })
}

// ---------------- covers ----------------
async fn make_cover(a: Album, size: u32) -> Option<Vec<u8>> {
    if a.jf.is_some() { let b = online::jf_image(&a).await?; return tauri::async_runtime::spawn_blocking(move || media::to_square(&b, size, 86)).await.ok().flatten(); }   // the cover comes from the server
    tauri::async_runtime::spawn_blocking(move || {
        for t in a.tracks.iter().take(3) { if let Some(b) = scanner::read_picture(&t.p) { if let Some(j) = media::to_square(&b, size, 86) { return Some(j); } } }
        if let Some(f) = a.local.get("front") { if let Ok(b) = std::fs::read(f) { if let Some(j) = media::to_square(&b, size, 86) { return Some(j); } } }
        None
    }).await.ok().flatten()
}
fn cover_ready(id: String) {   // batched, so a big first run doesn't flood the page
    let mut r = core().ready.lock().unwrap(); r.0.push(id);
    if !r.1 { r.1 = true; tauri::async_runtime::spawn(async { tokio::time::sleep(Duration::from_millis(400)).await; let ids = { let mut r = core().ready.lock().unwrap(); r.1 = false; std::mem::take(&mut r.0) }; emit("cover:ready", ids); }); }
}
pub async fn thumbs_phase() {
    refresh_cover_set();
    let c = core();
    let need: Vec<Album> = { let covers = c.covers.lock().unwrap(); let meta = c.meta.lock().unwrap();
        albums().list.iter().filter(|a| !covers.contains(&format!("{}.jpg", a.id)) && meta.pointer(&format!("/albums/{}/nt", a.id)).map_or(true, |v| v.is_null() || v == &json!(0))).cloned().collect() };
    if need.is_empty() { return; }
    let _ = std::fs::create_dir_all(&c.d.covers);
    let total = need.len(); let n = Arc::new(AtomicUsize::new(0)); let last = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1)));
    let sem = Arc::new(tokio::sync::Semaphore::new(3)); let mut set = tokio::task::JoinSet::new();
    for a in need {
        let (sem, n, last) = (sem.clone(), n.clone(), last.clone());
        set.spawn(async move {
            let _p = sem.acquire().await;
            let id = a.id.clone();
            match make_cover(a, 256).await {
                Some(j) => { if std::fs::write(core().d.covers.join(format!("{id}.jpg")), j).is_ok() { core().covers.lock().unwrap().insert(format!("{id}.jpg")); cover_ready(id); } }
                None => { meta_album(&mut core().meta.lock().unwrap(), &id).insert("nt".into(), json!(1)); }
            }
            let k = n.fetch_add(1, Ordering::SeqCst) + 1;
            let mut l = last.lock().unwrap(); if l.elapsed() > Duration::from_millis(200) { *l = Instant::now(); emit("scan:progress", json!({ "text": format!("Preparing covers {k} of {total}"), "pct": k as f64 / total as f64 * 100.0 })); }
        });
    }
    while set.join_next().await.is_some() {}
    save_later(META);
}
async fn big_cover(id: &str) -> Option<PathBuf> {
    let c = core(); let out = c.d.big.join(format!("{id}.jpg")); if out.exists() { return Some(out); }
    let thumb = c.d.covers.join(format!("{id}.jpg"));
    let a = { let al = albums(); al.map.get(id).map(|&i| al.list[i].clone()) };
    let online = online_front(id);
    let j = match a { Some(a) => make_cover(a, 720).await, None => None };
    // no art in the files: the cover came from online, so make the big one from the full-size scan rather than blowing up the shelf thumbnail
    let j = match (j, online) { (Some(j), _) => Some(j), (None, Some(u)) => online_square(u, 720).await, _ => None };
    if let Some(j) = j { let _ = std::fs::create_dir_all(&c.d.big); if std::fs::write(&out, j).is_ok() { return Some(out); } }
    thumb.exists().then_some(thumb)
}

/// The online front cover the page found for an album (unless you set your own), at its largest size.
fn online_front(id: &str) -> Option<String> {
    let meta = core().meta.lock().unwrap();
    let m = meta.pointer(&format!("/albums/{id}"))?;
    if m.get("cu").is_some_and(|v| !v.is_null()) { return None; }
    m.pointer("/art/front").and_then(|v| v.as_str()).map(hi_url)
}
pub fn hi_url(u: &str) -> String {
    static CAA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(https://coverartarchive\.org/.*)-(?:250|500)\.jpg$").unwrap());
    static ITUNES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(https://is\d-ssl\.mzstatic\.com/.*/)600x600bb\.jpg$").unwrap());
    let u = u.replacen("http://coverartarchive.org/", "https://coverartarchive.org/", 1);
    let u = CAA.replace(&u, "$1-1200.jpg").into_owned();
    ITUNES.replace(&u, "${1}1200x1200bb.jpg").into_owned()
}
async fn online_square(u: String, size: u32) -> Option<Vec<u8>> {
    let r = web_image(u).await; if r.status() != 200 { return None; }
    let b = r.into_body();
    tauri::async_runtime::spawn_blocking(move || media::to_square(&b, size, 86)).await.ok().flatten()
}
/// Once: big covers made from the old 500px online scans are dropped, so they get rebuilt sharper the next time the case opens.
fn upgrade_big_covers() {
    let c = core(); let marker = c.d.big.join(".hires");
    if marker.exists() { return; }
    let ids: Vec<String> = c.meta.lock().unwrap().get("albums").and_then(|a| a.as_object()).map(|a| a.iter()
        .filter(|(_, m)| m.pointer("/art/front").is_some_and(|v| v.is_string()) && m.get("cu").map_or(true, |v| v.is_null()))
        .map(|(id, _)| id.clone()).collect()).unwrap_or_default();
    for id in ids { let _ = std::fs::remove_file(c.d.big.join(format!("{id}.jpg"))); }
    let _ = std::fs::create_dir_all(&c.d.big); let _ = std::fs::write(marker, b"1");
}

// ---------------- scanning ----------------
async fn run_scan(mut full: bool) {
    { let mut s = core().scan.lock().unwrap(); if s.0 { s.1 = Some(s.1.unwrap_or(false) || full); return; } s.0 = true; }
    loop {
        emit("scan:state", json!({ "on": true }));
        if let Err(e) = scan_once(full).await { emit("scan:progress", json!({ "text": format!("Scan problem: {e}") })); }
        emit("scan:state", json!({ "on": false }));
        let mut s = core().scan.lock().unwrap();
        match s.1.take() { Some(f) => full = f, None => { s.0 = false; break; } }
    }
}
async fn scan_once(full: bool) -> Result<(), String> {
    let c = core();
    if full { if let Some(m) = c.meta.lock().unwrap().get_mut("albums").and_then(|m| m.as_object_mut()) { for v in m.values_mut() { if let Some(o) = v.as_object_mut() { o.remove("nt"); } } } }
    let before = sig();
    let snap = c.lib.lock().unwrap().clone();
    let (seen, imgs) = tauri::async_runtime::spawn_blocking(move || {
        let progress = |text: String, pct: Option<f64>| { let mut v = json!({ "text": text }); if let Some(p) = pct { v["pct"] = json!(p); } emit("scan:progress", v); };
        let commit = |recs: Vec<(String, scanner::FileRec)>| { { let mut l = core().lib.lock().unwrap(); for (p, r) in recs { l.files.insert(p, r); } } save_now(LIB); };   // a long first scan survives being closed
        scanner::scan(&snap, full, &progress, &commit)
    }).await.map_err(|e| e.to_string())?;
    { let mut l = c.lib.lock().unwrap(); scanner::prune(&mut l, &seen); l.imgs = imgs; }
    save_now(LIB); rebuild(); refresh_cover_set();
    if full || sig() != before { emit("lib:data", payload()); }
    thumbs_phase().await;
    Ok(())
}

// ---------------- shelf:// protocol: audio (with Range) and the cached artwork, with CORS so WebGL and the equalizer may use them ----------------
const AUDIO_CHUNK: u64 = 2 * 1024 * 1024;   // open-ended ranges are answered in pieces, so a song is never read into memory whole
static RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^bytes=(\d*)-(\d*)$").unwrap());
static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]+$").unwrap());
static SPINE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]+\.[ob]$").unwrap());
static USER_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]+\.(back|tray|booklet)$").unwrap());

fn resp(status: u16, headers: Vec<(String, String)>, body: Vec<u8>) -> Response<Vec<u8>> {
    let mut b = Response::builder().status(status).header("Access-Control-Allow-Origin", "*").header("Access-Control-Expose-Headers", "Content-Range, Content-Length, Accept-Ranges");
    for (k, v) in headers { b = b.header(k, v); }
    b.body(body).unwrap()
}
fn mime(p: &str) -> &'static str {
    match Path::new(p).extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("mp3") => "audio/mpeg", Some("flac") => "audio/flac", Some("m4a") => "audio/mp4", Some("aac") => "audio/aac",
        Some("ogg") | Some("opus") => "audio/ogg", Some("wav") => "audio/wav",
        Some("jpg") | Some("jpeg") => "image/jpeg", Some("png") => "image/png", Some("webp") => "image/webp", _ => "application/octet-stream",
    }
}
fn in_roots(p: &str) -> bool { core().lib.lock().unwrap().roots.iter().any(|r| scanner::under(r, p)) }
fn audio_response(p: &str, range: Option<&str>) -> Response<Vec<u8>> {
    let Ok(mut f) = std::fs::File::open(p) else { return resp(404, vec![], vec![]) };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut h = vec![("Content-Type".to_string(), mime(p).to_string()), ("Accept-Ranges".into(), "bytes".into())];
    if size == 0 { return resp(200, h, vec![]); }
    let (mut start, mut end, mut code) = (0u64, size - 1, 200u16);
    match range.and_then(|r| RANGE.captures(r)) {
        Some(c) if !(c[1].is_empty() && c[2].is_empty()) => {
            if c[1].is_empty() { start = size.saturating_sub(c[2].parse().unwrap_or(0)); }
            else { start = c[1].parse().unwrap_or(0); if !c[2].is_empty() { end = end.min(c[2].parse().unwrap_or(end)); } else { end = end.min(start.saturating_add(AUDIO_CHUNK - 1)); } }
            if start > end || start >= size { h.push(("Content-Range".into(), format!("bytes */{size}"))); return resp(416, h, vec![]); }
            code = 206;
        }
        _ => if size > AUDIO_CHUNK * 4 { end = AUDIO_CHUNK - 1; code = 206; }
    }
    if code == 206 { h.push(("Content-Range".into(), format!("bytes {start}-{end}/{size}"))); }
    let len = (end - start + 1) as usize; let mut buf = vec![0u8; len];
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() { return resp(500, vec![], vec![]); }
    h.push(("Content-Length".into(), len.to_string()));
    resp(code, h, buf)
}
async fn serve(req: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let uri = req.uri().to_string();
    let Ok(u) = url::Url::parse(&uri) else { return resp(400, vec![], vec![]) };
    let path = u.path().trim_start_matches('/').to_string();
    let (kind, rest) = path.split_once('/').unwrap_or((path.as_str(), ""));
    let rest = percent_decode(rest);
    let id = rest.rsplit('/').next().unwrap_or("").strip_suffix(".jpg").unwrap_or("").to_string();
    let q = |k: &str| u.query_pairs().find(|(a, _)| a == k).map(|(_, v)| v.into_owned());
    let c = core();
    if kind == "a" {
        let range = req.headers().get("range").and_then(|v| v.to_str().ok()).map(String::from);
        let Some(p) = q("p") else { return resp(404, vec![], vec![]) };
        if let Some(jid) = p.strip_prefix("jf:") {
            let (st, h, body) = online::jf_audio(jid, range).await;
            let mut h = h; h.push(("Accept-Ranges".into(), "bytes".into())); h.push(("Content-Length".into(), body.len().to_string()));
            return resp(st, h, body);
        }
        if !scanner::AUD.is_match(&p) || !in_roots(&p) { return resp(404, vec![], vec![]); }
        return tauri::async_runtime::spawn_blocking(move || audio_response(&p, range.as_deref())).await.unwrap_or_else(|_| resp(500, vec![], vec![]));
    }
    if kind == "w" { return web_image(q("u").unwrap_or_default()).await; }
    let file: Option<PathBuf> = match kind {
        "f" => q("p").filter(|p| scanner::IMGX.is_match(p) && in_roots(p)).map(PathBuf::from),
        "c" if ID.is_match(&id) => Some(c.d.covers.join(format!("{id}.jpg"))),
        "b" if ID.is_match(&id) => big_cover(&id).await,
        "s" if SPINE_ID.is_match(&id) => Some(c.d.spines.join(format!("{id}.jpg"))),
        "d" if ID.is_match(&id) => Some(c.d.discs.join(format!("{id}.jpg"))),          // the user's own disc print
        "u" if USER_ID.is_match(&id) => Some(c.d.discs.join(format!("{id}.jpg"))),     // the user's own back / inside pages
        _ => None,
    };
    let Some(file) = file else { return resp(404, vec![], vec![]) };
    match tokio::fs::read(&file).await {
        Ok(b) => resp(200, vec![("Content-Type".into(), mime(&file.to_string_lossy()).into()), ("Content-Length".into(), b.len().to_string())], b),
        Err(_) => resp(404, vec![], vec![]),
    }
}
/// Online artwork, fetched here: the archive's image servers sometimes answer without the cross-site header, which leaves a blank texture.
/// A 1200px scan the archive doesn't have falls back to its 500px version.
async fn web_image(u: String) -> Response<Vec<u8>> {
    static OK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https?://(coverartarchive\.org|([a-z0-9-]+\.)*archive\.org|[a-z0-9-]+\.mzstatic\.com|upload\.wikimedia\.org)/").unwrap());
    if !OK.is_match(&u) { return resp(404, vec![], vec![]); }
    let mut tries = vec![u.replacen("http://", "https://", 1)];
    if let Some(b) = tries[0].strip_suffix("-1200.jpg") { tries.push(format!("{b}-500.jpg")); }
    for url in tries {
        for _ in 0..2 {
            let Ok(r) = core().http.get(&url).timeout(Duration::from_secs(30)).send().await else { continue };
            let st = r.status();
            if st.as_u16() == 404 { break; }
            if !st.is_success() { tokio::time::sleep(Duration::from_millis(600)).await; continue; }
            let ct = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("image/jpeg").to_string();
            if let Ok(b) = r.bytes().await { return resp(200, vec![("Content-Type".into(), ct)], b.to_vec()); }
        }
    }
    resp(404, vec![], vec![])
}
fn percent_decode(s: &str) -> String { url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or_default() }

// ---------------- commands (the page's window.shelf API) ----------------
#[tauri::command]
async fn lib_load() -> Value {
    rebuild(); refresh_cover_set(); refresh_spine_set();
    let mut p = payload(); let c = core();
    p["settings"] = c.st.lock().unwrap().clone();
    p["photos"] = c.meta.lock().unwrap().get("photos").cloned().unwrap_or(json!({}));
    p["jf"] = online::jf_status();
    p
}
#[tauri::command]
async fn lib_pick(window: tauri::WebviewWindow) -> bool {
    let app = core().app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || app.dialog().file().set_parent(&window).set_title("Choose music folders").blocking_pick_folders()).await.ok().flatten();
    let Some(dirs) = picked else { return false };
    let dirs: Vec<String> = dirs.into_iter().filter_map(|d| d.into_path().ok()).map(|p| p.to_string_lossy().into_owned()).collect();
    if dirs.is_empty() { return false; }
    { let mut l = core().lib.lock().unwrap(); for d in dirs { if !l.roots.contains(&d) { l.roots.push(d); } } }
    save_now(LIB); tauri::async_runtime::spawn(run_scan(false)); true
}
#[tauri::command]
fn lib_remove_root(r: String) -> bool {
    core().lib.lock().unwrap().roots.retain(|x| *x != r); save_now(LIB); tauri::async_runtime::spawn(run_scan(false)); true
}
#[tauri::command]
fn lib_scan(full: bool) -> bool { tauri::async_runtime::spawn(run_scan(full)); tauri::async_runtime::spawn(online::jf_sync()); true }
#[tauri::command]
async fn lib_forget() -> Value {
    let c = core();
    *c.lib.lock().unwrap() = Lib::default(); save_now(LIB);
    *c.meta.lock().unwrap() = json!({ "albums": {}, "photos": {} }); save_now(META);
    for d in [&c.d.covers, &c.d.big, &c.d.lyrics, &c.d.spines, &c.d.discs] { let _ = tokio::fs::remove_dir_all(d).await; }
    *c.jl.lock().unwrap() = JfLib::default(); save_now(JL);
    { let mut jc = c.jc.lock().unwrap(); let dev = jc.get("deviceId").cloned().unwrap_or(json!("")); *jc = json!({ "deviceId": dev }); } save_now(JC);
    online::jf_state();
    rebuild(); c.covers.lock().unwrap().clear(); c.spines.lock().unwrap().clear();
    payload()
}
#[tauri::command]
async fn cover_cache(id: String, url: String) -> bool {   // online front cover -> same on-disk cache as embedded art
    if !has_album(&id) || !(url.starts_with("https://") || url.starts_with("http://")) { return false; }
    let r = web_image(url).await;
    if r.status() != 200 { return false; }
    let buf = r.into_body();
    let (t, big) = tauri::async_runtime::spawn_blocking(move || { let mut v = media::to_squares(&buf, &[256, 720], 86); let big = v.pop().flatten(); (v.pop().flatten(), big) }).await.unwrap_or((None, None));
    let Some(t) = t else { return false };
    let c = core(); let _ = std::fs::create_dir_all(&c.d.covers); let _ = std::fs::create_dir_all(&c.d.big);
    if std::fs::write(c.d.covers.join(format!("{id}.jpg")), t).is_err() { return false; }
    if let Some(b) = big { let _ = std::fs::write(c.d.big.join(format!("{id}.jpg")), b); }
    c.covers.lock().unwrap().insert(format!("{id}.jpg")); true
}
#[tauri::command]
fn spine_cache(id: String, url: String, kind: String) -> bool {   // finished shelf spine -> small jpg on disk
    use base64::Engine;
    static DATA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^data:image/jpeg;base64,([A-Za-z0-9+/=]+)$").unwrap());
    let Some(m) = DATA.captures(&url) else { return false };
    if !has_album(&id) || (kind != "o" && kind != "b") || m[1].len() > 2_000_000 { return false; }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&m[1]) else { return false };
    let c = core(); let _ = std::fs::create_dir_all(&c.d.spines);
    if std::fs::write(c.d.spines.join(format!("{id}.{kind}.jpg")), bytes).is_err() { return false; }
    let mut s = c.spines.lock().unwrap(); s.insert(format!("{id}.{kind}.jpg"));
    if kind == "o" { let _ = std::fs::remove_file(c.d.spines.join(format!("{id}.b.jpg"))); s.remove(&format!("{id}.b.jpg")); }
    true
}
fn art_key(kind: &str) -> Option<&'static str> { match kind { "front" => Some("cu"), "disc" => Some("cd"), "back" => Some("cb"), "tray" => Some("ct"), "booklet" => Some("cl"), _ => None } }
fn art_file(id: &str, kind: &str) -> PathBuf { core().d.discs.join(if kind == "disc" { format!("{id}.jpg") } else { format!("{id}.{kind}.jpg") }) }
#[tauri::command]
async fn art_custom(window: tauri::WebviewWindow, id: String, kind: String) -> Value {
    let Some(key) = art_key(&kind) else { return Value::Null };
    if !has_album(&id) { return Value::Null; }
    let title = match kind.as_str() { "front" => "front cover", "disc" => "the disc", "back" => "the back", "tray" => "the inside tray", _ => "the inside page" };
    let app = core().app.clone(); let t = format!("Choose artwork for {title}");
    let picked = tauri::async_runtime::spawn_blocking(move || app.dialog().file().set_parent(&window).set_title(t).add_filter("Images", &["jpg", "jpeg", "png", "bmp"]).blocking_pick_file()).await.ok().flatten();
    let Some(path) = picked.and_then(|p| p.into_path().ok()) else { return Value::Null };
    let idc = id.clone();
    let saved = tauri::async_runtime::spawn_blocking(move || -> Result<(), &'static str> {
        let c = core();
        if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 60_000_000 { return Err("That image is too large."); }
        let buf = std::fs::read(&path).map_err(|_| "Could not save that artwork.")?;
        if kind == "front" {
            let mut v = media::to_squares(&buf, &[256, 720], 86); let (Some(big), Some(t)) = (v.pop().flatten(), v.pop().flatten()) else { return Err("That image could not be read.") };
            let _ = std::fs::create_dir_all(&c.d.covers); let _ = std::fs::create_dir_all(&c.d.big);
            std::fs::write(c.d.covers.join(format!("{id}.jpg")), t).and_then(|_| std::fs::write(c.d.big.join(format!("{id}.jpg")), big)).map_err(|_| "Could not save that artwork.")?;
            c.covers.lock().unwrap().insert(format!("{id}.jpg"));
            let mut meta = c.meta.lock().unwrap(); let m = meta_album(&mut meta, &id); m.remove("nt"); m.remove("col");
        } else {
            let d = if kind == "disc" { media::to_square(&buf, 1024, 92) } else { media::fit_edge(&buf, 1400, 90) }.ok_or("That image could not be read.")?;
            let _ = std::fs::create_dir_all(&c.d.discs); std::fs::write(art_file(&id, &kind), d).map_err(|_| "Could not save that artwork.")?;
        }
        Ok(())
    }).await.unwrap_or(Err("Could not save that artwork."));
    if let Err(e) = saved { return json!({ "err": e }); }
    let now = now_ms();
    meta_album(&mut core().meta.lock().unwrap(), &idc).insert(key.into(), json!(now)); save_later(META);
    json!({ "ok": true, "t": now })
}
#[tauri::command]
async fn art_reset(id: String, kind: String) -> Value {   // back to the embedded / online artwork
    let Some(key) = art_key(&kind) else { return Value::Null };
    if !has_album(&id) { return Value::Null; }
    let c = core(); let mut thumb = true;
    if kind == "front" {
        let _ = std::fs::remove_file(c.d.covers.join(format!("{id}.jpg"))); let _ = std::fs::remove_file(c.d.big.join(format!("{id}.jpg")));
        c.covers.lock().unwrap().remove(&format!("{id}.jpg"));
        meta_album(&mut c.meta.lock().unwrap(), &id).remove("col");
        let a = { let al = albums(); al.map.get(&id).map(|&i| al.list[i].clone()) };
        match match a { Some(a) => make_cover(a, 256).await, None => None } {
            Some(j) => { let _ = std::fs::create_dir_all(&c.d.covers); let _ = std::fs::write(c.d.covers.join(format!("{id}.jpg")), j); c.covers.lock().unwrap().insert(format!("{id}.jpg")); }
            None => { thumb = false; meta_album(&mut c.meta.lock().unwrap(), &id).insert("nt".into(), json!(1)); }
        }
    } else { let _ = std::fs::remove_file(art_file(&id, &kind)); }
    meta_album(&mut c.meta.lock().unwrap(), &id).remove(key); save_later(META);
    json!({ "ok": true, "thumb": thumb })
}
#[tauri::command]
async fn jf_connect(server: String, user: String, pw: String) -> Value { online::jf_connect(&server, &user, &pw).await }
#[tauri::command]
fn jf_sync() -> bool { tauri::async_runtime::spawn(online::jf_sync()); true }
#[tauri::command]
async fn jf_disconnect() -> Value { online::jf_disconnect().await; rebuild(); payload() }

fn spotify_installed() -> bool {
    #[cfg(windows)] { winreg::RegKey::predef(winreg::enums::HKEY_CLASSES_ROOT).open_subkey("spotify").is_ok() }
    #[cfg(not(windows))] { std::process::Command::new("xdg-mime").args(["query", "default", "x-scheme-handler/spotify"]).output().map(|o| !o.stdout.trim_ascii().is_empty()).unwrap_or(false) }
}
fn enc(q: &str) -> String { url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>().replace('+', "%20") }
fn open_ext(u: String) -> bool { open::that_detached(u).is_ok() }
#[tauri::command]
fn open_spotify(q: String) -> bool {   // the Spotify app if it is installed, otherwise the web player, both on a search for the song
    let q: String = q.trim().chars().take(200).collect(); if q.is_empty() { return false; }
    if spotify_installed() { open_ext(format!("spotify:search:{}", enc(&q))) } else { open_ext(format!("https://open.spotify.com/search/{}", enc(&q))) }
}
#[tauri::command]
fn open_web(svc: String, q: String) -> bool {
    let q: String = q.trim().chars().take(200).collect();
    match svc.as_str() {
        "github" => open_ext("https://github.com/txkex/Open-CD".into()),
        _ if q.is_empty() => false,
        "musicbrainz" => open_ext(format!("https://musicbrainz.org/search?query={}&type=recording&method=indexed", enc(&q))),
        "youtube" => open_ext(format!("https://music.youtube.com/search?q={}", enc(&q))),
        "spotify" => open_spotify(q),
        _ => false,
    }
}
#[tauri::command]
fn open_url(url: String) -> bool {   // window.open from the page: only our own destinations, in the real browser
    static OK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://(github\.com/txkex/Open-CD|music\.youtube\.com/search\?|open\.spotify\.com/search/|musicbrainz\.org/search\?)").unwrap());
    OK.is_match(&url) && open_ext(url)
}
#[tauri::command]
async fn lyrics_get(p: String) -> Value {   // sidecar .lrc next to the song (same name, any letter case); Jellyfin songs ask the server
    if let Some(id) = p.strip_prefix("jf:") { return if online::HEX32.is_match(id) && online::has_token() { online::jf_lyrics(id).await } else { Value::Null }; }
    if !scanner::AUD.is_match(&p) || !in_roots(&p) { return Value::Null; }
    tauri::async_runtime::spawn_blocking(move || {
        let dir = scanner::dirname(&p); let b = scanner::basename(&p);
        let want = format!("{}.lrc", b.rfind('.').map(|i| &b[..i]).unwrap_or(&b).to_lowercase());
        let hit = std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).find(|f| f.to_lowercase() == want)?;
        let buf = std::fs::read(Path::new(&dir).join(hit)).ok()?; if buf.len() > 512 * 1024 { return None; }
        let mut t = if buf.len() >= 2 && buf[0] == 0xff && buf[1] == 0xfe { String::from_utf16_lossy(&buf[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()) } else { String::from_utf8_lossy(&buf).into_owned() };
        if t.contains('\u{fffd}') { t = buf.iter().map(|&b| b as char).collect(); }
        Some(Value::String(t.trim_start_matches('\u{feff}').to_string()))
    }).await.ok().flatten().unwrap_or(Value::Null)
}
#[tauri::command]
async fn lyrics_online(m: Value) -> Value { online::online_lyrics(&m).await }
// artwork lookups for the page: done here so they carry a proper User-Agent (MusicBrainz throttles anonymous browser requests)
// and MusicBrainz is asked at most once a second, as its rules ask. Only the lookup services the page uses are allowed.
#[tauri::command]
async fn net_json(url: String) -> Value {
    static OK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://(musicbrainz\.org/ws/2/|coverartarchive\.org/release/|itunes\.apple\.com/search\?|en\.wikipedia\.org/w/api\.php\?)").unwrap());
    static MB_NEXT: LazyLock<tokio::sync::Mutex<Instant>> = LazyLock::new(|| tokio::sync::Mutex::new(Instant::now()));
    if !OK.is_match(&url) { return json!({ "ok": false, "status": 0 }); }
    if url.starts_with("https://musicbrainz.org/") {
        let mut next = MB_NEXT.lock().await;
        let now = Instant::now(); if *next > now { tokio::time::sleep(*next - now).await; }
        *next = Instant::now() + Duration::from_millis(1100);
    }
    let mut r = core().http.get(&url).header("Accept", "application/json").timeout(Duration::from_secs(20)).send().await;
    if matches!(&r, Ok(x) if x.status().as_u16() == 503) { tokio::time::sleep(Duration::from_millis(2500)).await; r = core().http.get(&url).header("Accept", "application/json").timeout(Duration::from_secs(20)).send().await; }
    let Ok(r) = r else { return json!({ "ok": false, "status": 0 }) };
    let status = r.status().as_u16();
    if !r.status().is_success() { return json!({ "ok": false, "status": status }); }
    match r.json::<Value>().await { Ok(j) => json!({ "ok": true, "status": status, "json": j }), Err(_) => json!({ "ok": false, "status": status }) }
}
#[tauri::command]
async fn lyrics_clear() -> bool { let _ = tokio::fs::remove_dir_all(&core().d.lyrics).await; true }
#[tauri::command]
fn settings_save(s: Value) {
    if let Some(o) = s.as_object() { let mut st = core().st.lock().unwrap(); let t = obj(&mut st); for (k, v) in o { t.insert(k.clone(), v.clone()); } }
    save_later(ST);
}
#[tauri::command]
fn meta_patch(p: Value) {
    let al = albums(); let mut meta = core().meta.lock().unwrap();
    if let Some(a) = p.get("albums").and_then(|x| x.as_object()) {
        for (id, v) in a { if !al.map.contains_key(id) { continue; } if let Some(o) = v.as_object() { let m = meta_album(&mut meta, id); for (k, x) in o { m.insert(k.clone(), x.clone()); } } }
    }
    if let Some(ph) = p.get("photos").and_then(|x| x.as_object()) { let t = obj(obj(&mut meta).entry("photos").or_insert(json!({}))); for (k, v) in ph { t.insert(k.clone(), v.clone()); } }
    drop(meta); save_later(META);
}

// ---------------- window ----------------
fn keep_bounds(w: &tauri::WebviewWindow) {
    if w.is_minimized().unwrap_or(false) { return; }
    let max = w.is_maximized().unwrap_or(false);
    let mut st = core().st.lock().unwrap(); let s = obj(&mut st);
    let mut b = s.get("win").cloned().unwrap_or(json!({}));
    if !max {
        let k = w.scale_factor().unwrap_or(1.0);
        if let (Ok(sz), Ok(pos)) = (w.inner_size(), w.outer_position()) {
            let (sz, pos) = (sz.to_logical::<f64>(k), pos.to_logical::<f64>(k));
            b = json!({ "w": sz.width.round(), "h": sz.height.round(), "x": pos.x.round(), "y": pos.y.round() });
        }
    }
    b["max"] = json!(max); s.insert("win".into(), b);
    drop(st); save_later(ST);
}

// minimized: ask WebView2 to give back what it can (caches, decoded images); restored: back to normal
#[cfg(windows)]
fn set_low_memory(w: &tauri::WebviewWindow, low: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL};
    use windows_core::Interface;
    let _ = w.with_webview(move |pw| unsafe {
        if let Ok(c) = pw.controller().CoreWebView2() {
            if let Ok(c19) = c.cast::<ICoreWebView2_19>() {
                let _ = c19.SetMemoryUsageTargetLevel(if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL });
            }
        }
    });
}
#[cfg(not(windows))]
fn set_low_memory(_: &tauri::WebviewWindow, _: bool) {}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| { if let Some(w) = app.get_webview_window("main") { let _ = w.unminimize(); let _ = w.show(); let _ = w.set_focus(); } }))
        .plugin(tauri_plugin_dialog::init())
        .register_asynchronous_uri_scheme_protocol("shelf", |_ctx, req, responder| { tauri::async_runtime::spawn(async move { responder.respond(serve(req).await) }); })
        .invoke_handler(tauri::generate_handler![lib_load, lib_pick, lib_remove_root, lib_scan, lib_forget, cover_cache, spine_cache, art_custom, art_reset,
            jf_connect, jf_sync, jf_disconnect, open_spotify, open_web, open_url, lyrics_get, lyrics_online, lyrics_clear, net_json, settings_save, meta_patch])
        .setup(|app| {
            // the app was renamed once: keep using the old data folder (library, covers, settings) if it exists, so nothing has to be rebuilt
            let base = app.path().config_dir()?;
            let user = if base.join("Album Shelf").exists() { base.join("Album Shelf") } else { base.join("Open CD") };
            let d = Dirs { covers: user.join("covers"), big: user.join("covers-big"), lyrics: user.join("lyrics"), spines: user.join("spines"), discs: user.join("discs"), user: user.clone() };
            let mut lib: Lib = load_json(&user, "library.json"); if lib.v != 2 { lib = Lib { roots: lib.roots, ..Lib::default() }; }
            let mut meta: Value = load_json(&user, "meta.json"); { let o = obj(&mut meta); o.entry("albums").or_insert(json!({})); o.entry("photos").or_insert(json!({})); }
            let mut st: Value = load_json(&user, "settings.json"); obj(&mut st);
            let mut jc: Value = load_json(&user, "jellyfin.json"); if jc.get("deviceId").and_then(|x| x.as_str()).map_or(true, |s| s.is_empty()) { obj(&mut jc).insert("deviceId".into(), json!(uuid::Uuid::new_v4().to_string())); }
            let jl: JfLib = load_json(&user, "jellyfin-library.json");
            let http = reqwest::Client::builder().user_agent(online::ua()).connect_timeout(Duration::from_secs(10)).build()?;
            let _ = CORE.set(Core {
                app: app.handle().clone(), d, lib: Mutex::new(lib), meta: Mutex::new(meta), st: Mutex::new(st), jc: Mutex::new(jc), jl: Mutex::new(jl),
                alb: Mutex::new(Arc::new(Albums { list: vec![], map: HashMap::new() })), covers: Mutex::new(HashSet::new()), spines: Mutex::new(HashSet::new()),
                dirty: AtomicU8::new(0), scan: Mutex::new((false, None)), jf_busy: AtomicBool::new(false), ready: Mutex::new((vec![], false)), http,
            });
            save_now(JC);
            std::thread::spawn(upgrade_big_covers);
            // stores are written a moment after they change, like the old 900 ms debounce
            std::thread::spawn(|| loop { std::thread::sleep(Duration::from_millis(900)); let d = core().dirty.load(Ordering::SeqCst); if d != 0 { save_now(d); } });

            let b = core().st.lock().unwrap().get("win").cloned().unwrap_or(json!({}));
            let num = |k: &str| b.get(k).and_then(|x| x.as_f64());
            let mut wb = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Open CD").inner_size(num("w").unwrap_or(1280.0), num("h").unwrap_or(800.0)).min_inner_size(480.0, 360.0)
                .background_color(tauri::window::Color(20, 17, 15, 255))
                .additional_browser_args("--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required")
                .disable_drag_drop_handler().visible(false);
            if let (Some(x), Some(y)) = (num("x"), num("y")) { wb = wb.position(x, y); }
            let win = wb.build()?;
            if b.get("max").and_then(|x| x.as_bool()).unwrap_or(false) { let _ = win.maximize(); }
            let _ = win.show();
            let w2 = win.clone(); let low = AtomicBool::new(false);
            win.on_window_event(move |e| match e {
                tauri::WindowEvent::Resized(_) => {
                    let min = w2.is_minimized().unwrap_or(false);
                    if min != low.swap(min, Ordering::SeqCst) { set_low_memory(&w2, min); }
                    keep_bounds(&w2);
                }
                tauri::WindowEvent::Moved(_) => keep_bounds(&w2),
                tauri::WindowEvent::CloseRequested { .. } => { keep_bounds(&w2); save_now(LIB | META | ST | JC | JL); }
                _ => {}
            });
            if online::has_token() { tauri::async_runtime::spawn(async { tokio::time::sleep(Duration::from_millis(2500)).await; online::jf_sync().await; }); }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Open CD");
}
