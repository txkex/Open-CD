// Network: online lyrics (LRCLIB, lyrics.ovh) and the Jellyfin server. Port of the matching parts of main.js.
use crate::scanner::{self, fnv, Album, Track};
use crate::{core, emit, now_ms, save_now, JC, JL};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::LazyLock;
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub fn ua() -> String { format!("OpenCD/{VERSION} (desktop music library)") }

// ---------------- lyrics ----------------
static PARENS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(.*?\)|\[.*?\]").unwrap());
static NONALNUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
static SIMP1: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*[\[(][^\])]*\b(feat|ft|with|remaster(ed)?|live|mono|stereo|version|edit|mix)\b[^\])]*[\])]").unwrap());
static SIMP2: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+-\s+(\d{4}\s+)?(remaster(ed)?|live|mono|stereo|single|radio edit).*$").unwrap());
static VARIOUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(various artists|unknown artist)$").unwrap());
pub static HEX32: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[0-9a-f]{32}$").unwrap());

pub fn norm(s: &str) -> String {
    let s: String = s.to_lowercase().nfkd().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).collect();
    let s = PARENS.replace_all(&s, " ");
    NONALNUM.replace_all(&s, " ").trim().to_string()
}
fn simplify(s: &str) -> String { SIMP2.replace(&SIMP1.replace_all(s, ""), "").trim().to_string() }
fn qs(pairs: &[(&str, &str)]) -> String { let mut s = url::form_urlencoded::Serializer::new(String::new()); for (k, v) in pairs { s.append_pair(k, v); } s.finish() }
fn sv(v: &Value, k: &str) -> Option<String> { v.get(k).and_then(|x| x.as_str()).filter(|s| !s.is_empty()).map(String::from) }
fn truthy(v: &Value, k: &str) -> bool { match v.get(k) { Some(Value::Bool(b)) => *b, Some(Value::Null) | None => false, Some(Value::Number(n)) => n.as_f64() != Some(0.0), Some(Value::String(s)) => !s.is_empty(), _ => true } }

async fn get_json(url: &str) -> Result<Option<Value>, ()> {
    let r = core().http.get(url).timeout(Duration::from_secs(8)).send().await.map_err(|_| ())?;
    if r.status().as_u16() == 404 { return Ok(None); }
    if !r.status().is_success() { return Err(()); }
    r.json::<Value>().await.map(Some).map_err(|_| ())
}
fn text(r: &Value) -> Option<String> { if r.is_null() || truthy(r, "instrumental") { None } else { sv(r, "syncedLyrics").or_else(|| sv(r, "plainLyrics")) } }

async fn lrclib(title: &str, artist: &str, album: &str, dur: f64) -> Result<Option<String>, ()> {
    let (nt, na) = (norm(title), norm(artist));
    let ds = format!("{}", dur.round() as i64);
    // timings only fit one recording: pass the real length so a live / remastered / single edit with different timing is not picked
    if !artist.is_empty() && dur > 0.0 {
        let mut p = vec![("track_name", title), ("artist_name", artist)]; if !album.is_empty() { p.push(("album_name", album)); } p.push(("duration", &ds));
        if let Some(r) = get_json(&format!("https://lrclib.net/api/get?{}", qs(&p))).await? { if !truthy(&r, "instrumental") { if let Some(s) = sv(&r, "syncedLyrics") { return Ok(Some(s)); } } }
    }
    if !artist.is_empty() && dur <= 0.0 {
        let mut p = vec![("track_name", title), ("artist_name", artist)]; if !album.is_empty() { p.push(("album_name", album)); }
        if let Some(r) = get_json(&format!("https://lrclib.net/api/get?{}", qs(&p))).await? { if let Some(t) = text(&r) { return Ok(Some(t)); } }
    }
    let p: Vec<(&str, &str)> = if !artist.is_empty() { vec![("track_name", title), ("artist_name", artist)] } else { vec![("track_name", title)] };
    let Some(Value::Array(list)) = get_json(&format!("https://lrclib.net/api/search?{}", qs(&p))).await? else { return Ok(None) };
    let ok: Vec<&Value> = list.iter().filter(|r| {
        let an = norm(&sv(r, "artistName").unwrap_or_default());
        norm(&sv(r, "trackName").unwrap_or_default()) == nt && (na.is_empty() || (!an.is_empty() && (an.contains(&na) || na.contains(&an)))) && text(r).is_some()
    }).collect();
    let gap = |r: &Value| { let d = r.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0); if dur > 0.0 && d != 0.0 { (d - dur).abs() } else { 0.0 } };
    let mut synced: Vec<&&Value> = ok.iter().filter(|r| sv(r, "syncedLyrics").is_some() && gap(r) <= 4.0).collect();
    synced.sort_by(|a, b| gap(a).partial_cmp(&gap(b)).unwrap_or(std::cmp::Ordering::Equal));   // closest in length wins
    if let Some(s) = synced.first() { return Ok(sv(s, "syncedLyrics")); }
    if let Some(p) = ok.iter().find(|r| sv(r, "plainLyrics").is_some()) { return Ok(sv(p, "plainLyrics")); }   // a badly timed sync is worse than plain text
    Ok(if dur <= 0.0 { ok.first().and_then(|r| text(r)) } else { None })
}
async fn ovh(title: &str, artist: &str) -> Result<Option<String>, ()> {
    if artist.is_empty() { return Ok(None); }
    let enc = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20");
    let j = get_json(&format!("https://api.lyrics.ovh/v1/{}/{}", enc(artist), enc(title))).await?;
    static PRE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^Paroles de la chanson[^\n]*\n").unwrap());
    let t = j.as_ref().and_then(|j| j.get("lyrics")).and_then(|x| x.as_str()).map(|s| PRE.replace(s, "").trim().to_string()).unwrap_or_default();
    Ok(if t.chars().count() > 20 { Some(t) } else { None })
}
/// string = found, null = nobody has it, false = couldn't reach the sources
pub async fn online_lyrics(m: &Value) -> Value {
    let clip = |k: &str| m.get(k).and_then(|x| x.as_str()).map(|s| s.trim().chars().take(200).collect::<String>()).unwrap_or_default();
    let (title, album, mut artist) = (clip("title"), clip("album"), clip("artist"));
    let dur = m.get("duration").and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok()))).filter(|d| *d > 0.0 && *d < 7200.0).unwrap_or(0.0);
    if title.is_empty() { return Value::Null; }
    if VARIOUS.is_match(&artist) { artist.clear(); }
    let only = m.get("src").and_then(|x| x.as_str()).filter(|s| *s == "lrclib" || *s == "ovh").unwrap_or("").to_string();
    let mut parts = vec![title.clone(), artist.clone(), album.clone(), if dur > 0.0 { format!("{}", dur.round() as i64) } else { String::new() }];
    if !only.is_empty() { parts.push(only.clone()); }
    let dir = core().d.lyrics.clone();
    let file = dir.join(fnv(&parts.iter().map(|s| norm(s)).collect::<Vec<_>>().join("|")) + ".json");
    if let Ok(b) = tokio::fs::read(&file).await {
        if let Ok(c) = serde_json::from_slice::<Value>(&b) {
            if let Some(t) = sv(&c, "t") { return Value::String(t); }
            if now_ms() - c.get("ts").and_then(|x| x.as_i64()).unwrap_or(0) < 3 * 86_400_000 { return Value::Null; }
        }
    }
    let mut titles = vec![title.clone()]; let s2 = simplify(&title); if !s2.is_empty() && s2 != title { titles.push(s2); }
    let (mut found, mut tries, mut failed) = (None, 0, 0);
    'outer: for ti in &titles {
        for src in ["lrclib", "ovh"] {
            if !only.is_empty() && only != src { continue; }
            tries += 1;
            let r = if src == "lrclib" { lrclib(ti, &artist, &album, dur).await } else { ovh(ti, &artist).await };
            match r { Ok(Some(t)) => { found = Some(t); break 'outer; } Ok(None) => {} Err(_) => failed += 1 }
        }
    }
    if found.is_none() { if failed == tries { return Value::Bool(false); } if failed > 0 { return Value::Null; } }
    let _ = tokio::fs::create_dir_all(&dir).await;
    let _ = tokio::fs::write(&file, serde_json::to_vec(&json!({ "t": found, "ts": now_ms() })).unwrap()).await;
    found.map(Value::String).unwrap_or(Value::Null)
}

// ---------------- Jellyfin ----------------
// Albums from a Jellyfin server sit on the shelf next to your folders. The backend talks to the server itself (the page never sees the token).
fn hash_str(s: &str) -> String { let mut x: u32 = 2166136261; for c in s.chars() { x ^= c as u32; x = x.wrapping_mul(16777619); } scanner::base36(x) }
pub fn jf_norm(s: &str) -> String {
    let mut s = s.trim().to_string(); if s.is_empty() { return String::new(); }
    if !s.to_lowercase().starts_with("http://") && !s.to_lowercase().starts_with("https://") { s = format!("http://{s}"); }
    let Ok(u) = url::Url::parse(&s) else { return String::new() };
    let Some(h) = u.host_str() else { return String::new() };
    let host = match u.port() { Some(p) => format!("{h}:{p}"), None => h.to_string() };
    format!("{}://{}{}", u.scheme(), host, u.path()).trim_end_matches('/').to_string()
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};
    let inp = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    let ok = unsafe { if protect { CryptProtectData(&inp, null(), null(), null(), null(), 0, &mut out) } else { CryptUnprotectData(&inp, null_mut(), null(), null(), null(), 0, &mut out) } };
    if ok == 0 { return None; }
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    unsafe { LocalFree(out.pbData as _) };
    Some(v)
}
/// The token is kept encrypted with the system's secure storage when there is one (Windows DPAPI: enc 2).
pub fn jf_enc(t: &str) -> (String, i64) {
    use base64::Engine;
    #[cfg(windows)]
    if let Some(v) = dpapi(t.as_bytes(), true) { return (base64::engine::general_purpose::STANDARD.encode(v), 2); }
    (t.to_string(), 0)
}
pub fn jf_tok() -> String {
    use base64::Engine;
    let jc = core().jc.lock().unwrap();
    let t = jc.get("token").and_then(|x| x.as_str()).unwrap_or("").to_string(); if t.is_empty() { return t; }
    match jc.get("enc").and_then(|x| x.as_i64()).unwrap_or(0) {
        0 => t,
        #[cfg(windows)]
        2 => base64::engine::general_purpose::STANDARD.decode(t).ok().and_then(|b| dpapi(&b, false)).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default(),
        _ => String::new(),   // sealed by the old Electron app's safeStorage: the server will ask to sign in again
    }
}
fn jc_get(k: &str) -> String { core().jc.lock().unwrap().get(k).and_then(|x| x.as_str()).unwrap_or("").to_string() }
pub fn has_token() -> bool { !jc_get("token").is_empty() }
fn headers(rb: reqwest::RequestBuilder, tok: &str) -> reqwest::RequestBuilder {
    let mut auth = format!("MediaBrowser Client=\"Open CD\", Device=\"Desktop\", DeviceId=\"{}\", Version=\"{VERSION}\"", jc_get("deviceId"));
    if !tok.is_empty() { auth += &format!(", Token=\"{tok}\""); }
    let rb = rb.header("X-Emby-Authorization", auth).header("User-Agent", ua()).header("Accept", "application/json");
    if tok.is_empty() { rb } else { rb.header("X-Emby-Token", tok) }
}
pub fn jf_status() -> Value {
    let c = core(); let jc = c.jc.lock().unwrap(); let jl = c.jl.lock().unwrap();
    let s = |k: &str| jc.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    json!({ "connected": !s("token").is_empty(), "server": s("server"), "user": s("user"), "albums": jl.albums.len(),
            "tracks": jl.albums.iter().map(|a| a.tracks.len()).sum::<usize>(), "at": jl.at, "syncing": c.jf_busy.load(Ordering::SeqCst) })
}
pub fn jf_state() { emit("jf:state", jf_status()); }

pub async fn jf_image(a: &Album) -> Option<Vec<u8>> {
    if !has_token() { return None; }
    let (server, tok) = (jc_get("server"), jf_tok());
    let ids: Vec<String> = [a.jfi.clone(), a.tracks.first().map(|t| t.p.get(3..).unwrap_or("").to_string())].into_iter().flatten().filter(|x| HEX32.is_match(x)).collect();
    for id in ids {
        let r = headers(core().http.get(format!("{server}/Items/{id}/Images/Primary?maxWidth=1000&quality=90")), &tok).timeout(Duration::from_secs(15)).send().await;
        if let Ok(r) = r { if r.status().is_success() { if let Ok(b) = r.bytes().await { return Some(b.to_vec()); } } }
    }
    None
}
/// Stream a song from the server. Open-ended ranges are asked for in pieces, so a whole file is never held in memory.
pub async fn jf_audio(id: &str, range: Option<String>) -> (u16, Vec<(String, String)>, Vec<u8>) {
    if !HEX32.is_match(id) || !has_token() { return (404, vec![], vec![]); }
    const CHUNK: u64 = 2 * 1024 * 1024;
    let mut rg = range.unwrap_or_else(|| "bytes=0-".into());
    static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^bytes=(\d+)-$").unwrap());
    if let Some(c) = OPEN.captures(&rg) { let s: u64 = c[1].parse().unwrap_or(0); rg = format!("bytes={}-{}", s, s + CHUNK - 1); }
    let r = headers(core().http.get(format!("{}/Audio/{id}/stream?static=true", jc_get("server"))), &jf_tok()).header("Range", rg).send().await;
    let Ok(r) = r else { return (502, vec![], vec![]) };
    let st = r.status().as_u16();
    let mut h = vec![];
    for k in ["content-type", "content-range"] { if let Some(v) = r.headers().get(k).and_then(|v| v.to_str().ok()) { h.push((k.to_string(), v.to_string())); } }
    let body = r.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
    (st, h, body)
}
/// The server's own lyrics (synced when it has timings), turned into the same text a .lrc file would hold.
pub async fn jf_lyrics(id: &str) -> Value {
    let r = headers(core().http.get(format!("{}/Audio/{id}/Lyrics", jc_get("server"))), &jf_tok()).timeout(Duration::from_secs(8)).send().await;
    let Ok(r) = r else { return Value::Null };
    if !r.status().is_success() { return Value::Null; }
    let Ok(j) = r.json::<Value>().await else { return Value::Null };
    let ls: Vec<&Value> = j.get("Lyrics").and_then(|x| x.as_array()).map(|a| a.iter().filter(|l| l.get("Text").map(|t| t.is_string()).unwrap_or(false)).collect()).unwrap_or_default();
    if ls.is_empty() { return Value::Null; }
    let txt = |l: &Value| l["Text"].as_str().unwrap_or("").to_string();
    if ls.iter().any(|l| l.get("Start").map(|s| !s.is_null()).unwrap_or(false)) {
        return Value::String(ls.iter().map(|l| {
            let t = l.get("Start").and_then(|s| s.as_f64()).unwrap_or(0.0) / 1e7; let m = (t / 60.0).floor();
            format!("[{:02}:{:05.2}]{}", m as i64, t - m * 60.0, txt(l))
        }).collect::<Vec<_>>().join("\n"));
    }
    Value::String(ls.iter().map(|l| txt(l)).collect::<Vec<_>>().join("\n"))
}
fn thousands(n: u64) -> String { let s = n.to_string(); let mut o = String::new(); for (i, c) in s.chars().enumerate() { if i > 0 && (s.len() - i) % 3 == 0 { o.push(','); } o.push(c); } o }

pub async fn jf_sync() {
    let c = core();
    if !has_token() || c.jf_busy.swap(true, Ordering::SeqCst) { return; }
    jf_state(); emit("scan:state", json!({ "on": true }));
    if let Err(msg) = jf_sync_inner().await { emit("scan:progress", json!({ "text": msg })); }
    c.jf_busy.store(false, Ordering::SeqCst); emit("scan:state", json!({ "on": false })); jf_state();
}
async fn jf_sync_inner() -> Result<(), String> {
    let gone = "Could not reach Jellyfin right now. Your cached albums are still here.".to_string();
    let (base, tok, uid) = (jc_get("server"), jf_tok(), jc_get("userId"));
    struct G { title: String, artist: String, year: i64, jfi: String, tracks: Vec<(String, String, i64, i64)> }
    let mut by: indexmap::IndexMap<String, G> = indexmap::IndexMap::new();
    let (mut start, mut total): (u64, Option<u64>) = (0, None);
    while total.map_or(true, |t| start < t) {
        let text = match total { Some(t) => format!("Reading Jellyfin library {} of {}", thousands(start), thousands(t)), None => "Reading Jellyfin library\u{2026}".into() };
        emit("scan:progress", json!({ "text": text, "pct": match total { Some(t) if t > 0 => start as f64 / t as f64 * 100.0, _ => 0.0 } }));
        let url = format!("{base}/Items?userId={}&IncludeItemTypes=Audio&Recursive=true&SortBy=SortName&SortOrder=Ascending&EnableTotalRecordCount=true&StartIndex={start}&Limit=2000",
            url::form_urlencoded::byte_serialize(uid.as_bytes()).collect::<String>());
        let r = headers(core().http.get(url), &tok).timeout(Duration::from_secs(90)).send().await.map_err(|_| gone.clone())?;
        if r.status().as_u16() == 401 {
            core().jc.lock().unwrap()["token"] = json!(""); save_now(JC);
            return Err("The Jellyfin session ended. Sign in again in Settings.".into());
        }
        if !r.status().is_success() { return Err(gone); }
        let j: Value = r.json().await.map_err(|_| gone.clone())?;
        let items = j.get("Items").and_then(|x| x.as_array()).cloned().unwrap_or_default();
        total = Some(j.get("TotalRecordCount").and_then(|x| x.as_u64()).unwrap_or(0));
        if items.is_empty() { break; }
        for it in &items {
            let s = |k: &str| it.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let iid = s("Id").replace('-', "").to_lowercase(); if !HEX32.is_match(&iid) { continue; }
            let mut artist = s("AlbumArtist");
            if artist.is_empty() { artist = it.pointer("/AlbumArtists/0/Name").and_then(|x| x.as_str()).unwrap_or("").to_string(); }
            if artist.is_empty() { artist = it.pointer("/Artists/0").and_then(|x| x.as_str()).unwrap_or("").to_string(); }
            if artist.is_empty() { artist = "Unknown Artist".into(); }
            let mut album = s("Album"); if album.is_empty() { album = "Unknown Album".into(); }
            let aid = s("AlbumId").replace('-', "").to_lowercase();
            let key = if HEX32.is_match(&aid) { aid.clone() } else { format!("x{}", hash_str(&format!("{album}|{artist}"))) };
            let g = by.entry(format!("jf{key}")).or_insert_with(|| G { title: album.clone(), artist: artist.clone(), year: it.get("ProductionYear").and_then(|x| x.as_i64()).unwrap_or(0), jfi: if HEX32.is_match(&aid) { aid.clone() } else { iid.clone() }, tracks: vec![] });
            let name = { let n = s("Name"); if n.is_empty() { "Track".into() } else { n } };
            g.tracks.push((format!("jf:{iid}"), name, it.get("IndexNumber").and_then(|x| x.as_i64()).unwrap_or(0), it.get("ParentIndexNumber").and_then(|x| x.as_i64()).filter(|d| *d != 0).unwrap_or(1)));
        }
        start += items.len() as u64;
    }
    let mut albums = vec![];
    for (id, mut g) in by {
        g.tracks.sort_by(|x, y| x.3.cmp(&y.3).then(x.2.cmp(&y.2)).then_with(|| scanner::natural(&x.1, &y.1)));
        let multi = g.tracks.iter().any(|t| t.3 > 1); let mut i = 0;
        let tracks = g.tracks.into_iter().map(|t| Track { p: t.0, t: t.1, n: if multi { i += 1; i } else { t.2 } }).collect();
        albums.push(Album { id, title: g.title, artist: g.artist, year: g.year, tracks, local: Default::default(), jf: Some(1), jfi: Some(g.jfi) });
    }
    { let mut jl = core().jl.lock().unwrap(); jl.albums = albums; jl.at = now_ms(); }
    save_now(JL); crate::rebuild(); crate::refresh_cover_set();
    emit("lib:data", crate::payload());
    crate::thumbs_phase().await;
    Ok(())
}

pub async fn jf_connect(server: &str, user: &str, pw: &str) -> Value {
    let (server, user) = (jf_norm(server), user.trim().to_string());
    if server.is_empty() || user.is_empty() { return json!({ "err": "Enter the server address and your username." }); }
    let r = headers(core().http.post(format!("{server}/Users/AuthenticateByName")), "").header("Content-Type", "application/json")
        .body(json!({ "Username": user, "Pw": pw }).to_string()).timeout(Duration::from_secs(15)).send().await;
    let unreachable = json!({ "err": "Could not reach that server. Check the address and port (Jellyfin is usually on :8096)." });
    let Ok(r) = r else { return unreachable };
    let st = r.status().as_u16();
    if st == 401 || st == 400 { return json!({ "err": "Wrong username or password." }); }
    if !r.status().is_success() { return json!({ "err": format!("The server answered {st}. Is that address a Jellyfin server?") }); }
    let Ok(j) = r.json::<Value>().await else { return unreachable };
    let (Some(tok), Some(u)) = (j.get("AccessToken").and_then(|x| x.as_str()), j.get("User")) else { return json!({ "err": "That does not look like a Jellyfin server." }) };
    let (token, enc) = jf_enc(tok);
    {
        let mut jc = core().jc.lock().unwrap(); let dev = jc.get("deviceId").cloned().unwrap_or(json!(""));
        *jc = json!({ "deviceId": dev, "server": server, "user": u.get("Name").and_then(|x| x.as_str()).unwrap_or(&user), "userId": u.get("Id").cloned().unwrap_or(json!("")), "token": token, "enc": enc });
    }
    save_now(JC);
    tauri::async_runtime::spawn(jf_sync());
    json!({ "ok": true, "st": jf_status() })
}
pub async fn jf_disconnect() {
    if has_token() {
        let _ = headers(core().http.post(format!("{}/Sessions/Logout", jc_get("server"))), &jf_tok()).timeout(Duration::from_secs(5)).send().await;
    }
    { let mut jc = core().jc.lock().unwrap(); let dev = jc.get("deviceId").cloned().unwrap_or(json!("")); *jc = json!({ "deviceId": dev }); }
    save_now(JC);
    { let mut jl = core().jl.lock().unwrap(); jl.albums.clear(); jl.at = 0; }
    save_now(JL); jf_state();
}

#[allow(dead_code)]
pub type Unused = HashMap<(), ()>;
