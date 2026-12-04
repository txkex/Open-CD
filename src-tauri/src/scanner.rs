// Library scanner: walks folders, reads tags (cached by size+mtime), groups tracks into albums.
// Port of scanner.js. Album ids and the library.json layout are kept identical, so an existing library and its caches carry over.
use indexmap::IndexMap;
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering as AO};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

pub static AUD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(mp3|flac|m4a|aac|ogg|opus|wav)$").unwrap());
pub static IMGX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(jpe?g|png|webp)$").unwrap());
static K_SPINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)spine").unwrap());
static K_BOOK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(booklet|inlay|inside|inner|insert|liner)").unwrap());
static K_TRAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)tray").unwrap());
static K_MED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(^|[^a-z])(cd|disc|disk|medium)[ _-]?\d*\.[a-z]+$").unwrap());
static K_BACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(back|rear)").unwrap());
static K_PHOTO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(band|artist|group|photo|portrait)").unwrap());
static K_FRONT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(cover|folder|front|album)").unwrap());
static STRIP1: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*[\[(]\s*(disc|cd|disk)\s*\d+[^\])]*[\])]").unwrap());
static STRIP2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*[-–:,]?\s*(disc|cd|disk)\s*\d+\s*$").unwrap());
static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static DISCDIR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:cd|disc|disk)[\s_-]*\d+").unwrap());

pub fn kind_of(n: &str) -> Option<&'static str> {
    if K_SPINE.is_match(n) { Some("spine") }
    else if K_BOOK.is_match(n) { Some("booklet") }
    else if K_TRAY.is_match(n) { Some("tray") }
    else if K_MED.is_match(n) { Some("medium") }
    else if K_BACK.is_match(n) { Some("back") }
    else if K_PHOTO.is_match(n) { Some("photo") }
    else if K_FRONT.is_match(n) { Some("front") }
    else { None }
}
pub fn strip_disc(s: &str) -> String { STRIP2.replace(&STRIP1.replace_all(s, ""), "").trim().to_string() }

pub fn dirname(p: &str) -> String { Path::new(p).parent().map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string()) }
pub fn basename(p: &str) -> String { Path::new(p).file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default() }
fn base_dir(d: &str) -> String { if DISCDIR.is_match(&basename(d)) { dirname(d) } else { d.to_string() } }   // "Album/CD 2" belongs to "Album"

/// Numeric-aware, case-insensitive comparison (close to Intl.Collator with numeric: true).
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => break,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let mut n1 = String::new(); while let Some(&c) = x.peek() { if c.is_ascii_digit() { n1.push(c); x.next(); } else { break; } }
                let mut n2 = String::new(); while let Some(&d) = y.peek() { if d.is_ascii_digit() { n2.push(d); y.next(); } else { break; } }
                let (t1, t2) = (n1.trim_start_matches('0'), n2.trim_start_matches('0'));
                let o = t1.len().cmp(&t2.len()).then_with(|| t1.cmp(t2));
                if o != Ordering::Equal { return o; }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal { return o; }
                x.next(); y.next();
            }
        }
    }
    a.cmp(b).reverse()   // same letters: lowercase first, like the ICU collator
}

/// FNV-1a over UTF-16 code units, base 36: the same ids scanner.js made.
pub fn fnv(s: &str) -> String {
    let mut h: u32 = 0x811c9dc5;
    for c in s.encode_utf16() { h ^= c as u32; h = h.wrapping_mul(0x01000193); }
    base36(h)
}
pub fn base36(mut n: u32) -> String {
    if n == 0 { return "0".into(); }
    let d = b"0123456789abcdefghijklmnopqrstuvwxyz"; let mut v = Vec::new();
    while n > 0 { v.push(d[(n % 36) as usize]); n /= 36; }
    v.reverse(); String::from_utf8(v).unwrap()
}
pub fn parse_int(s: &str) -> i64 {   // JS parseInt: leading digits (after optional sign), else 0
    let s = s.trim(); let (neg, r) = if let Some(r) = s.strip_prefix('-') { (true, r) } else { (false, s.strip_prefix('+').unwrap_or(s)) };
    let digits: String = r.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n = digits.parse::<i64>().unwrap_or(0); if neg { -n } else { n }
}

fn num_i64<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v { serde_json::Value::Number(n) => n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or(0.0).round() as i64), serde_json::Value::String(s) => parse_int(&s), _ => 0 })
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct FileRec {
    #[serde(deserialize_with = "num_i64")] pub m: i64,
    #[serde(deserialize_with = "num_i64")] pub s: i64,
    pub t: String, pub ar: String, pub al: String, pub y: String,
    #[serde(deserialize_with = "num_i64")] pub d: i64,
    #[serde(deserialize_with = "num_i64")] pub n: i64,
}
pub type Imgs = IndexMap<String, IndexMap<String, Vec<String>>>;
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Lib { pub v: i64, pub roots: Vec<String>, pub files: IndexMap<String, FileRec>, pub imgs: Imgs }
impl Default for Lib { fn default() -> Self { Lib { v: 2, roots: vec![], files: IndexMap::new(), imgs: IndexMap::new() } } }

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Track { pub p: String, pub n: i64, pub t: String }
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Album {
    pub id: String, pub title: String, pub artist: String, #[serde(deserialize_with = "num_i64")] pub year: i64,
    pub local: IndexMap<String, String>, pub tracks: Vec<Track>,
    #[serde(skip_serializing_if = "Option::is_none")] pub jf: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub jfi: Option<String>,
}

// ---- paths ----
fn norm_path(p: &str) -> String {
    let s = if cfg!(windows) { p.replace('/', "\\").to_lowercase() } else { p.to_string() };
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let t = s.trim_end_matches(sep); if t.is_empty() || t.ends_with(':') { format!("{t}{sep}") } else { t.to_string() }
}
/// Is p strictly inside root (no ".." tricks)? Case-insensitive on Windows, like path.relative.
pub fn under(root: &str, p: &str) -> bool {
    if Path::new(p).components().any(|c| matches!(c, std::path::Component::ParentDir)) { return false; }
    let (r, q) = (norm_path(root), norm_path(p)); let sep = if cfg!(windows) { '\\' } else { '/' };
    let pre = if r.ends_with(sep) { r.clone() } else { format!("{r}{sep}") };
    q.len() > pre.len() && q.starts_with(&pre)
}

// ---- tags ----
fn read_tags(p: &str) -> (String, String, String, String, i64, i64) {
    use lofty::config::ParseOptions; use lofty::prelude::*; use lofty::probe::Probe; use lofty::tag::ItemKey;
    let r = Probe::open(p).and_then(|x| x.options(ParseOptions::new().read_properties(false).read_cover_art(false)).read());
    let Ok(f) = r else { return Default::default() };
    let Some(tag) = f.primary_tag().or_else(|| f.first_tag()) else { return Default::default() };
    let g = |k: &ItemKey| tag.get_string(k).map(|s| s.trim().to_string()).unwrap_or_default();
    let title = tag.title().map(|s| s.trim().to_string()).unwrap_or_default();
    let album = tag.album().map(|s| s.trim().to_string()).unwrap_or_default();
    let mut artist = g(&ItemKey::AlbumArtist); if artist.is_empty() { artist = tag.artist().map(|s| s.trim().to_string()).unwrap_or_default(); }
    let mut year = g(&ItemKey::Year); if year.is_empty() { year = g(&ItemKey::RecordingDate); } if year.is_empty() { year = g(&ItemKey::OriginalReleaseDate); }
    let year: String = year.chars().take(4).collect();
    let disc = tag.disk().map(|x| x as i64).unwrap_or_else(|| parse_int(&g(&ItemKey::DiscNumber)));
    let track = tag.track().map(|x| x as i64).unwrap_or_else(|| parse_int(&g(&ItemKey::TrackNumber)));
    (title, artist, album, year, disc, track)
}
/// First embedded picture (front cover preferred), if the file has one.
pub fn read_picture(p: &str) -> Option<Vec<u8>> {
    use lofty::config::ParseOptions; use lofty::prelude::*; use lofty::probe::Probe; use lofty::picture::PictureType;
    let f = Probe::open(p).ok()?.options(ParseOptions::new().read_properties(false)).read().ok()?;
    let mut best: Option<Vec<u8>> = None;
    for tag in f.tags() {
        for pic in tag.pictures() {
            if pic.pic_type() == PictureType::CoverFront { return Some(pic.data().to_vec()); }
            if best.is_none() { best = Some(pic.data().to_vec()); }
        }
    }
    best
}

struct DirRec { audio: Vec<String>, imgs: IndexMap<String, Vec<String>> }
fn walk(root: &str, dirs: &mut IndexMap<String, DirRec>, tick: &mut dyn FnMut(usize)) {
    let mut stack = vec![root.to_string()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut rec = DirRec { audio: vec![], imgs: IndexMap::new() };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') { continue; }
            let full = Path::new(&dir).join(&name).to_string_lossy().into_owned();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() { stack.push(full); }
            else if AUD.is_match(&name) { rec.audio.push(full); }
            else if IMGX.is_match(&name) { if let Some(k) = kind_of(&name) { rec.imgs.entry(k.to_string()).or_default().push(full); } }
        }
        if !rec.audio.is_empty() || !rec.imgs.is_empty() { dirs.insert(dir, rec); }
        tick(dirs.len());
    }
}

fn mtime_ms(md: &std::fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| (d.as_nanos() as f64 / 1e6).round() as i64).unwrap_or(0)
}

/// Scan the library. Works on a snapshot; `commit` merges a batch of new records into the shared library (and may save it),
/// so a long first scan survives being closed.
pub fn scan(snapshot: &Lib, full: bool, progress: &(dyn Fn(String, Option<f64>) + Sync), commit: &(dyn Fn(Vec<(String, FileRec)>) + Sync)) -> (Vec<String>, Imgs) {
    let live: Vec<String> = snapshot.roots.iter().filter(|r| Path::new(r).exists()).cloned().collect();   // an unplugged drive must not wipe its albums
    let mut dirs: IndexMap<String, DirRec> = IndexMap::new();
    let mut last = Instant::now() - Duration::from_secs(1);
    for r in &live { walk(r, &mut dirs, &mut |n| { if last.elapsed() > Duration::from_millis(150) { last = Instant::now(); progress(format!("Looking for music… {n} folders"), None); } }); }

    let audio: Vec<String> = dirs.values().flat_map(|r| r.audio.iter().cloned()).collect();
    let checked = AtomicUsize::new(0);
    let todo: Vec<(String, i64, i64)> = audio.par_iter().filter_map(|p| {
        let md = std::fs::metadata(p).ok()?; let (m, s) = (mtime_ms(&md), md.len() as i64);
        if !full { if let Some(o) = snapshot.files.get(p) { if o.m == m && o.s == s { return None; } } }
        let c = checked.fetch_add(1, AO::Relaxed) + 1; if c % 500 == 0 { progress(format!("Checking files… {c}"), None); }
        Some((p.clone(), m, s))
    }).collect();

    let pool = rayon::ThreadPoolBuilder::new().num_threads(12).build().unwrap();
    let done = AtomicUsize::new(0); let lastp = Mutex::new(Instant::now() - Duration::from_secs(1)); let total = todo.len();
    for chunk in todo.chunks(2000) {
        let recs: Vec<(String, FileRec)> = pool.install(|| chunk.par_iter().map(|(p, m, s)| {
            let (t, ar, al, y, d, n) = read_tags(p);
            let k = done.fetch_add(1, AO::Relaxed) + 1;
            if let Ok(mut l) = lastp.try_lock() { if l.elapsed() > Duration::from_millis(120) { *l = Instant::now(); progress(format!("Reading tags {k} of {total}"), Some(k as f64 / total as f64 * 100.0)); } }
            (p.clone(), FileRec { m: *m, s: *s, t, ar, al, y, d, n })
        }).collect());
        commit(recs);
    }

    let mut imgs: Imgs = IndexMap::new();
    for (d, rec) in &dirs { if !rec.imgs.is_empty() { imgs.insert(d.clone(), rec.imgs.clone()); } }
    for (d, v) in &snapshot.imgs { if !live.iter().any(|r| under(r, d)) && snapshot.roots.iter().any(|r| under(r, d)) { imgs.insert(d.clone(), v.clone()); } }
    (audio, imgs)
}
/// After a scan: drop files gone from a reachable root, or whose root was removed.
pub fn prune(lib: &mut Lib, seen: &[String]) {
    let seen: HashSet<&str> = seen.iter().map(|s| s.as_str()).collect();
    let live: Vec<String> = lib.roots.iter().filter(|r| Path::new(r).exists()).cloned().collect();
    let roots = lib.roots.clone();
    lib.files.retain(|p, _| seen.contains(p.as_str()) || !(live.iter().any(|r| under(r, p)) || !roots.iter().any(|r| under(r, p))));
}

pub fn build_albums(db: &Lib) -> Vec<Album> {
    struct G { key: String, title: String, dir: String, year: i64, tracks: Vec<(String, i64, i64, String, String)>, who: IndexMap<String, usize> }
    let mut by: IndexMap<String, G> = IndexMap::new();
    for (p, f) in &db.files {
        let dir = dirname(p); let base = base_dir(&dir); let mut folder = basename(&base); if folder.is_empty() { folder = "Unknown album".into(); }
        let raw = if f.al.is_empty() { folder } else { f.al.clone() };
        let st = strip_disc(&raw); let title = if st.is_empty() { raw } else { st };
        let key = format!("{}|{}", WS.replace_all(&title.to_lowercase(), " "), base.to_lowercase());
        let a = by.entry(key.clone()).or_insert_with(|| G { key, title: title.clone(), dir: base.clone(), year: 0, tracks: vec![], who: IndexMap::new() });
        let ar = if f.ar.is_empty() { "Unknown Artist".to_string() } else { f.ar.clone() };
        *a.who.entry(ar).or_insert(0) += 1;
        if a.year == 0 && !f.y.is_empty() { a.year = parse_int(&f.y); }
        let t = if f.t.is_empty() { let b = basename(p); match b.rfind('.') { Some(i) => b[..i].to_string(), None => b } } else { f.t.clone() };
        a.tracks.push((p.clone(), f.d, f.n, t, dir));
    }
    let img_dirs: Vec<&String> = db.imgs.keys().collect();
    let mut ids = HashSet::new(); let mut out = Vec::new();
    let sep = std::path::MAIN_SEPARATOR;
    for mut a in by.into_values() {
        let all: usize = a.who.values().sum();
        let mut known: Vec<(&String, &usize)> = a.who.iter().filter(|e| e.0 != "Unknown Artist").collect();
        known.sort_by(|x, y| y.1.cmp(x.1));
        let artist = if known.is_empty() { "Unknown Artist".to_string() } else if known.len() > 1 && (*known[0].1 as f64) < all as f64 * 0.5 { "Various Artists".to_string() } else { known[0].0.clone() };
        a.tracks.sort_by(|x, y| x.1.cmp(&y.1).then_with(|| natural(&x.4, &y.4)).then_with(|| x.2.cmp(&y.2)).then_with(|| natural(&x.3, &y.3)));
        let mut local: IndexMap<String, String> = IndexMap::new();
        let pre = format!("{}{}", a.dir, sep);
        let mut cand: Vec<&String> = vec![&a.dir]; cand.extend(img_dirs.iter().copied().filter(|k| **k != a.dir && k.starts_with(&pre)));
        for d in cand {
            let Some(m) = db.imgs.get(d) else { continue };
            for (k, list) in m {
                if local.contains_key(k) { continue; }
                let mut l = list.clone(); l.sort_by(|x, y| natural(x, y));
                let pick = if k == "booklet" { l.get(1).or(l.first()) } else { l.first() };
                if let Some(v) = pick { local.insert(k.clone(), v.clone()); }
            }
        }
        let mut id = fnv(&a.key); while ids.contains(&id) { id.push('x'); } ids.insert(id.clone());
        out.push(Album { id, title: a.title, artist, year: a.year, local, tracks: a.tracks.into_iter().map(|t| Track { p: t.0, n: t.2, t: t.3 }).collect(), jf: None, jfi: None });
    }
    out.sort_by(|x, y| natural(&x.artist, &y.artist).then_with(|| natural(&x.title, &y.title)));
    out
}

#[allow(dead_code)]
pub fn index(albums: &[Album]) -> HashMap<String, usize> { albums.iter().enumerate().map(|(i, a)| (a.id.clone(), i)).collect() }
