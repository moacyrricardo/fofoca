//! Replay audio over plain HTTP on 127.0.0.1 (fix for spec 014).
//!
//! WebKitGTK hands `<audio>` to GStreamer, which can't stream from Tauri's custom `asset://`
//! scheme ("NotSupportedError"). GStreamer streams `http://` fine, so the app serves the meeting
//! audio itself: loopback only, a random per-run token in every path, and only the two audio
//! files of a real meeting folder (resolved through [`Store::audio_tracks`]). `Range` requests are
//! honoured so the player can seek without reading the whole file.
//!
//! The player routes the audio through Web Audio (so WebKitGTK doesn't publish each element as a
//! desktop MPRIS player), which needs CORS: audio responses carry `Access-Control-Allow-Origin`
//! for the app's own page origins ([`APP_ORIGINS`]) and nothing else.
//!
//! Spec 027 adds the meeting's screenshots: `/<token>/<meeting>/shot/<item id>/<sha256>` is the
//! item with that stable id in its `screenshots.json`, as long as its listed fingerprint is still
//! that sha256. Ids are never reused and a replaced file gets a new fingerprint, so an old URL
//! reaches neither another picture nor newer bytes the view that asked never showed; nothing that
//! isn't listed is served.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::store::Store;

/// Origins of the app's page: the built app (Tauri's custom scheme on Linux) and `cargo tauri dev`.
pub const APP_ORIGINS: [&str; 2] = ["tauri://localhost", "http://localhost:1420"];

pub struct MediaServer {
    port: u16,
    token: String,
}

impl MediaServer {
    /// Bind an ephemeral loopback port and serve in background threads for the app's lifetime.
    pub fn start(store: Store) -> Result<MediaServer> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).context("binding the replay audio server")?;
        let port = listener.local_addr()?.port();
        let token = random_token()?;
        let t = token.clone();
        std::thread::Builder::new().name("media-server".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                let (store, token) = (store.clone(), t.clone());
                let _ = std::thread::Builder::new().name("media-conn".into()).spawn(move || {
                    let _ = handle(stream, &store, &token);
                });
            }
        })?;
        Ok(MediaServer { port, token })
    }

    /// URL of a meeting's track (`"mic"` or `"call"`).
    pub fn url(&self, id: &str, track: &str) -> String {
        format!("http://127.0.0.1:{}/{}/{id}/{track}.wav", self.port, self.token)
    }

    /// URL of one version of a picture in a meeting's screenshots (spec 027 D14, D16): its stable
    /// id and the fingerprint it's listed with. A picture never fingerprinted gets a URL that
    /// serves nothing.
    pub fn shot_url(&self, id: &str, item: &crate::screenshots::Item) -> String {
        let version = item.fingerprint.as_ref().map_or("none", |f| f.sha256.as_str());
        format!("http://127.0.0.1:{}/{}/{id}/shot/{}/{version}", self.port, self.token, item.id)
    }

    /// The origin to allow in the CSP's `media-src` and `img-src`.
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

fn random_token() -> Result<String> {
    let mut b = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn handle(stream: TcpStream, store: &Store, token: &str) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (mut range, mut origin) = (None, None);
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            } else if k.trim().eq_ignore_ascii_case("origin") {
                origin = Some(v.trim().to_string());
            }
        }
    }
    let mut out = stream;
    if method != "GET" && method != "HEAD" {
        return status(&mut out, "405 Method Not Allowed");
    }
    // Spec 027 D16: a screenshot is served from bytes read once and verified, never re-read.
    if let Some(shot) = shot_route(token, path) {
        let Some((bytes, kind)) = shot.and_then(|(id, item, version)| verified_shot(store, id, item, version)) else {
            return status(&mut out, "404 Not Found");
        };
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", bytes.len());
        out.write_all(head.as_bytes())?;
        if method == "GET" {
            out.write_all(&bytes)?;
        }
        return out.flush();
    }
    let Some((file, content_type)) = resolve(store, token, path) else {
        return status(&mut out, "404 Not Found");
    };
    let mut f = File::open(file)?;
    let len = f.metadata()?.len();
    let (start, end, code) = match range.as_deref().map(|r| parse_range(r, len)) {
        None => (0, len.saturating_sub(1), "200 OK"),
        Some(Some((s, e))) => (s, e, "206 Partial Content"),
        Some(None) => {
            let head = format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return out.write_all(head.as_bytes());
        }
    };
    let body_len = if len == 0 { 0 } else { end - start + 1 };
    let mut head = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Length: {body_len}\r\nCache-Control: no-store\r\nConnection: close\r\n"
    );
    if code.starts_with("206") {
        head += &format!("Content-Range: bytes {start}-{end}/{len}\r\n");
    }
    if let Some(o) = origin.filter(|o| APP_ORIGINS.contains(&o.as_str())) {
        head += &format!("Access-Control-Allow-Origin: {o}\r\nVary: Origin\r\n");
    }
    head += "\r\n";
    out.write_all(head.as_bytes())?;
    if method == "GET" && body_len > 0 {
        f.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut f.take(body_len), &mut out)?;
    }
    out.flush()
}

fn status(out: &mut TcpStream, code: &str) -> std::io::Result<()> {
    out.write_all(format!("HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
}

/// `Some(..)` when `path` is a screenshot route (`/<token>/<meeting>/shot/<item id>/<sha256>`),
/// with the meeting, item and version when the token matches and the id is a number.
fn shot_route<'a>(token: &str, path: &'a str) -> Option<Option<(&'a str, u64, &'a str)>> {
    let seg: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    match seg[..] {
        [t, id, "shot", n, version] => Some((t == token && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then(|| n.parse().ok().map(|n| (id, n, version))).flatten()),
        [_, _, "shot", ..] => Some(None),
        _ => None,
    }
}

/// The picture's verified bytes and content type (D16), or `None`: unknown id, a version that
/// isn't the listed one any more, or a refused file.
fn verified_shot(store: &Store, id: &str, item: u64, version: &str) -> Option<(Vec<u8>, &'static str)> {
    let item = store.screenshot_item(id, item)?;
    if item.fingerprint.as_ref()?.sha256 != version {
        return None;
    }
    let kind = match crate::screenshots::file_of(&item).extension()?.to_string_lossy().to_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return None,
    };
    Some((crate::screenshots::read_verified(&item).ok()?, kind))
}

/// `/<token>/<meeting-id>/<mic|call>.wav` → the file and its content type, if the token matches
/// and the meeting has it.
fn resolve(store: &Store, token: &str, path: &str) -> Option<(PathBuf, &'static str)> {
    let seg: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
    if seg.first() != Some(&token) {
        return None;
    }
    match seg[1..] {
        [id, name] => {
            let tracks = store.audio_tracks(id).ok()?;
            let file = match name {
                "mic.wav" => tracks.mic,
                "call.wav" => tracks.call,
                _ => None,
            }?;
            Some((file, "audio/wav"))
        }
        _ => None,
    }
}

/// Parse a single `bytes=` range into an inclusive `(start, end)`; `None` if unsatisfiable.
fn parse_range(header: &str, len: u64) -> Option<(u64, u64)> {
    let spec = header.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    if len == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        (len.saturating_sub(n), len - 1)
    } else {
        let s: u64 = a.parse().ok()?;
        let e = if b.is_empty() { len - 1 } else { b.parse::<u64>().ok()?.min(len - 1) };
        (s, e)
    };
    (start <= end && start < len).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-", 100), Some((0, 99)));
        assert_eq!(parse_range("bytes=10-19", 100), Some((10, 19)));
        assert_eq!(parse_range("bytes=90-500", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("bytes=5-2", 100), None);
        assert_eq!(parse_range("items=0-1", 100), None);
    }

    #[test]
    fn serves_listed_screenshots_only() {
        use crate::screenshots::{tests::png, Item, Place, ShotList, Source, VERSION};
        let dir = std::env::temp_dir().join(format!("fofoca-media-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shots = dir.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(dir.join("meetings")).unwrap();
        let a = store.create(&crate::StartInfo::default()).unwrap();
        let b = store.create(&crate::StartInfo::default()).unwrap();
        let picture = png(&[], &[]);
        for name in ["listed.png", "listed.JPG", "unlisted.png", "notes.txt"] {
            std::fs::write(shots.join(name), &picture).unwrap();
        }
        let item = |name: &str, place| Item { id: 0, path: shots.join(name).display().to_string(), folder: shots.display().to_string(), fingerprint: crate::screenshots::fingerprint(&shots.join(name)).ok(), taken_at: "t".into(), source: Source::Name, at_s: 0.0, place, added_at: "a".into(), choice: None, suggestion: None, replaced_at: None, folder_id: None };
        let mut left_out = item("listed.JPG", Place::After);
        left_out.choice = Some(crate::screenshots::Choice::LeaveOut);
        let list = ShotList { version: VERSION, revision: 0, next_id: 0, folder: "x".into(), reviewed_at: None, items: vec![item("listed.png", Place::During), left_out, item("gone.png", Place::During), item("notes.txt", Place::During)] }.upgraded(); // ids 1..=4
        store.save_screenshots(&a.id, &list).unwrap();
        let server = MediaServer::start(store.clone()).unwrap();
        let url = |m: &str, n: u64| server.shot_url(m, &store.screenshot_item(&a.id, n).unwrap());
        let fetch = |url: &str| {
            let res = reqwest::blocking::get(url).unwrap();
            let kind = res.headers().get("content-type").map(|v| v.to_str().unwrap().to_string());
            (res.status().as_u16(), kind, res.bytes().unwrap().to_vec())
        };

        let (code, kind, body) = fetch(&url(&a.id, 1));
        assert_eq!((code, kind.as_deref(), body), (200, Some("image/png"), picture.clone()));
        assert_eq!(fetch(&url(&a.id, 2)).1.as_deref(), Some("image/jpeg"), "left-out items are served too");
        assert_eq!(fetch(&url(&a.id, 3)).0, 404, "listed but gone");
        assert_eq!(fetch(&url(&a.id, 4)).0, 404, "listed but not an image");
        let v1 = store.screenshot_item(&a.id, 1).unwrap().fingerprint.unwrap().sha256;
        let base = format!("{}/{}", server.origin(), server.token);
        assert_eq!(fetch(&format!("{base}/{}/shot/5/{v1}", a.id)).0, 404, "no such id");
        assert_eq!(fetch(&format!("{base}/{}/shot/0/{v1}", a.id)).0, 404, "id 0 is never given");
        assert_eq!(fetch(&url(&b.id, 1)).0, 404, "another meeting's id");
        assert_eq!(fetch(&format!("{base}/{}/shot/1", a.id)).0, 404, "no version");
        assert_eq!(fetch(&format!("{base}/{}/shot/1/{}", a.id, "0".repeat(64))).0, 404, "not the listed version");
        assert_eq!(fetch(&format!("{base}/{}/shot/x", a.id)).0, 404);
        assert_eq!(fetch(&format!("{base}/{}/shot/-1", a.id)).0, 404);
        assert_eq!(fetch(&format!("{base}/{}/shot/unlisted.png", a.id)).0, 404);
        assert_eq!(fetch(&format!("{base}/{}/shot/1/{v1}/extra", a.id)).0, 404);
        assert_eq!(fetch(&format!("{base}/{}/screenshots.json", a.id)).0, 404);
        assert_eq!(fetch(&url(&a.id, 1).replace(&server.token, "0000")).0, 404, "wrong token");
        // D16: other bytes at the listed path are not served
        let old = url(&a.id, 1);
        let replaced = png(&[("Comment", "replaced")], &[]);
        std::fs::write(shots.join("listed.png"), &replaced).unwrap();
        assert_eq!(fetch(&old).0, 404, "changed since it was matched");
        // the list takes the new bytes (a re-scan): same id, a new URL; the old one stays refused
        let mut l = store.screenshots(&a.id).unwrap();
        l.items[0].fingerprint = crate::screenshots::fingerprint(&shots.join("listed.png")).ok();
        store.save_screenshots(&a.id, &l).unwrap();
        let new = url(&a.id, 1);
        assert_ne!(new, old);
        assert_eq!(fetch(&old).0, 404, "a URL from an older view never shows the newer bytes");
        assert_eq!(fetch(&new).2, replaced);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn allow_origin(url: &str, origin: &str) -> Option<String> {
        let res = reqwest::blocking::Client::new().get(url).header("Origin", origin).send().unwrap();
        res.headers().get("access-control-allow-origin").map(|v| v.to_str().unwrap().to_string())
    }

    fn get(url: &str, range: Option<&str>) -> (u16, Option<String>, Vec<u8>) {
        let client = reqwest::blocking::Client::new();
        let mut req = client.get(url);
        if let Some(r) = range {
            req = req.header("Range", r);
        }
        let res = req.send().unwrap();
        let cr = res.headers().get("content-range").map(|v| v.to_str().unwrap().to_string());
        (res.status().as_u16(), cr, res.bytes().unwrap().to_vec())
    }

    #[test]
    fn serves_only_meeting_audio_with_ranges() {
        let dir = std::env::temp_dir().join(format!("fofoca-media-{}", std::process::id()));
        let store = Store::new(dir.clone()).unwrap();
        let meta = store.create(&crate::StartInfo::default()).unwrap();
        let body: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        std::fs::write(dir.join(&meta.id).join("system.wav"), &body).unwrap();
        let server = MediaServer::start(store).unwrap();

        let (code, _, all) = get(&server.url(&meta.id, "call"), None);
        assert_eq!((code, all.len()), (200, 1000));
        let (code, cr, part) = get(&server.url(&meta.id, "call"), Some("bytes=100-199"));
        assert_eq!((code, cr.as_deref(), &part[..]), (206, Some("bytes 100-199/1000"), &body[100..200]));
        assert_eq!(get(&server.url(&meta.id, "call"), Some("bytes=2000-")).0, 416);

        // CORS for Web Audio: the app's own origins only
        assert_eq!(allow_origin(&server.url(&meta.id, "call"), "tauri://localhost").as_deref(), Some("tauri://localhost"));
        assert_eq!(allow_origin(&server.url(&meta.id, "call"), "https://example.com"), None);

        // missing track, wrong token, other files, path tricks
        assert_eq!(get(&server.url(&meta.id, "mic"), None).0, 404);
        let bad_token = server.url(&meta.id, "call").replace(&server.token, "0000");
        assert_eq!(get(&bad_token, None).0, 404);
        let base = format!("{}/{}", server.origin(), server.token);
        assert_eq!(get(&format!("{base}/{}/meta.json", meta.id), None).0, 404);
        assert_eq!(get(&format!("{base}/..%2F..%2Fetc/call.wav"), None).0, 404);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
