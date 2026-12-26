//! Screenshots taken during a meeting (spec 027).
//!
//! Pictures in the screenshots folder are matched to a meeting by the time they were taken,
//! **referenced in place** (never copied, moved or deleted) and listed in the meeting's
//! `screenshots.json` together with the user's choices. Everything here is a pure function of the
//! file names, headers and dates, except [`refresh`], which reads the folder and writes the list.

use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Duration, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};

use crate::config::{collapse_home, expand, ScreenshotsConfig};
use crate::model::MeetingMeta;
use crate::store::Store;

/// Pictures taken up to this long before the start belong to the meeting ("just before").
pub const BEFORE_S: i64 = 60;
/// Pictures taken up to this long after the end belong to the meeting ("just after").
pub const AFTER_S: i64 = 180;
/// File types matched (lowercase extensions), directly in the folder.
pub const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];
/// Format version of `screenshots.json`: 2 adds stable ids and the revision (D14).
pub const VERSION: u32 = 2;

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
/// A `tEXt` chunk larger than this isn't a creation time; it is skipped unread.
const MAX_TEXT_CHUNK: usize = 64 * 1024;
/// Header chunks walked before giving up (a PNG has a handful before `IDAT`).
const MAX_CHUNKS: usize = 64;

/// Where the time a picture was taken came from (D1), in the order they are tried.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The file name (GNOME or KDE pattern), read in the system time zone.
    Name,
    /// The PNG `tEXt` `Creation Time`.
    Png,
    /// The file's birth time.
    Created,
    /// The file's modification time.
    Modified,
}

/// Where a picture sits in the meeting (D2).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// In the minute before the start; shown at 00:00.
    Before,
    During,
    /// In the three minutes after the end; shown at the end.
    After,
}

/// The user's decision on a picture.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Keep,
    LeaveOut,
}

/// Auto-triage's suggestion (D12, phase 2). Phase 1 never writes one; the field is read and kept
/// so a list written by phase 2 survives a phase-1 re-scan.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub keep: bool,
    pub reason: String,
    pub model: String,
    pub at: String,
}

/// One matched picture.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Item {
    /// Stable within the meeting and never reused (D14): URLs and commands address pictures by
    /// it, never by list position. 0 only before it's given one (a v1 file, a fresh scan).
    #[serde(default)]
    pub id: u64,
    /// The file, with `~` for the home folder.
    pub path: String,
    /// The folder it was matched in, with `~` (D16): served and exported only while the file
    /// resolves to a file directly inside it.
    #[serde(default)]
    pub folder: String,
    /// What the file held when it was matched (D16). `None` until a scan could read it: such an
    /// item isn't served or exported.
    #[serde(default)]
    pub fingerprint: Option<Fingerprint>,
    /// RFC 3339.
    pub taken_at: String,
    pub source: Source,
    /// Meeting time (s): 0 for "just before", the duration for "just after".
    pub at_s: f64,
    pub place: Place,
    /// RFC 3339 time the picture was first matched.
    pub added_at: String,
    #[serde(default)]
    pub choice: Option<Choice>,
    #[serde(default)]
    pub suggestion: Option<Suggestion>,
    /// RFC 3339 time a scan found other bytes at this path (D16). Until the user chooses again,
    /// the picture is shown only in the review grid: never inline, in replay or in an export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_at: Option<String>,
    /// The identity of the directory it was matched in (D15): its absence counts as a deletion
    /// only in that same directory, not in, say, the empty mount point of an unmounted volume.
    /// `None` for older lists until the file is first seen again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<FolderId>,
}

/// A directory's identity (D15): device and inode, as `stat` gives them.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderId {
    pub dev: u64,
    pub ino: u64,
}

/// The identity of the directory at `dir` now (following links), or `None` when it can't be read.
pub fn folder_id(dir: &Path) -> Option<FolderId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(dir).ok().filter(|m| m.is_dir()).map(|m| FolderId { dev: m.dev(), ino: m.ino() })
}

/// A file's identity for D16: a Keep covers these exact bytes.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub size: u64,
    pub mtime_ns: i128,
    /// Lowercase hex.
    pub sha256: String,
}

/// Pictures larger than this are neither fingerprinted nor served (D16).
pub const MAX_PICTURE_BYTES: u64 = 32 << 20;

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn mtime_ns(m: &std::fs::Metadata) -> i128 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos() as i128).unwrap_or(0)
}

/// Read a file whole (≤ [`MAX_PICTURE_BYTES`]) and fingerprint it, from the same open handle.
fn read_and_fingerprint(file: &mut std::fs::File) -> std::io::Result<(Vec<u8>, Fingerprint)> {
    let m = file.metadata()?;
    if !m.is_file() || m.len() > MAX_PICTURE_BYTES {
        return Err(std::io::Error::other("not a picture file"));
    }
    let mut bytes = Vec::with_capacity(m.len() as usize);
    file.take(MAX_PICTURE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PICTURE_BYTES {
        return Err(std::io::Error::other("too large"));
    }
    let fp = Fingerprint { size: bytes.len() as u64, mtime_ns: mtime_ns(&m), sha256: sha256_hex(&bytes) };
    Ok((bytes, fp))
}

/// The fingerprint of the file at `path` now.
pub fn fingerprint(path: &Path) -> std::io::Result<Fingerprint> {
    Ok(read_and_fingerprint(&mut std::fs::File::open(path)?)?.1)
}

/// Why a picture wasn't served or exported (D16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unverified {
    /// Never fingerprinted (a pre-release list, or unreadable when scanned).
    NoFingerprint,
    /// It resolves outside the folder it was matched in (a link, `..`).
    OutsideFolder,
    /// Not a regular file, too large, or unreadable.
    Unreadable,
    /// Its bytes aren't the ones that were reviewed.
    Changed,
}

/// The picture's bytes, if they're still exactly what was matched (D16): the path must resolve to
/// a regular file directly inside the item's folder, opened without following a final link,
/// and the bytes read **once** must hash to the recorded sha256. The caller sends or writes these
/// bytes, never re-reading the path, so the file can't be swapped between check and use.
pub fn read_verified(item: &Item) -> std::result::Result<Vec<u8>, Unverified> {
    use std::os::unix::fs::OpenOptionsExt;
    let fp = item.fingerprint.as_ref().ok_or(Unverified::NoFingerprint)?;
    let canon = std::fs::canonicalize(file_of(item)).map_err(|_| Unverified::Unreadable)?;
    let folder = std::fs::canonicalize(expand(Path::new(&item.folder))).map_err(|_| Unverified::Unreadable)?;
    if canon.parent() != Some(folder.as_path()) {
        return Err(Unverified::OutsideFolder);
    }
    let mut file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&canon).map_err(|_| Unverified::Unreadable)?;
    let (bytes, now) = read_and_fingerprint(&mut file).map_err(|_| Unverified::Unreadable)?;
    if now.sha256 != fp.sha256 {
        return Err(Unverified::Changed);
    }
    Ok(bytes)
}

/// `<meeting>/screenshots.json`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ShotList {
    pub version: u32,
    /// Incremented by every write (D14). Changes carry the revision they were made against and
    /// are refused when it's no longer current.
    #[serde(default)]
    pub revision: u64,
    /// The id the next added picture gets.
    #[serde(default)]
    pub next_id: u64,
    /// The folder last scanned, with `~`.
    pub folder: String,
    /// RFC 3339 time the review was last finished with Done.
    #[serde(default)]
    pub reviewed_at: Option<String>,
    pub items: Vec<Item>,
}

impl ShotList {
    pub fn new(folder: String) -> ShotList {
        ShotList { version: VERSION, revision: 0, next_id: 1, folder, reviewed_at: None, items: Vec::new() }
    }

    /// Bring a list read from disk to the current format in memory: a v1 list's items get ids in
    /// list order. That's deterministic, so a read and the next locked write agree on the ids.
    pub fn upgraded(mut self) -> ShotList {
        let mut next = self.next_id.max(1);
        for i in &self.items {
            next = next.max(i.id + 1);
        }
        for i in self.items.iter_mut().filter(|i| i.id == 0) {
            i.id = next;
            next += 1;
        }
        // lists from before D16: the items were matched in the list's folder
        for i in self.items.iter_mut().filter(|i| i.folder.is_empty()) {
            i.folder = self.folder.clone();
        }
        self.next_id = next;
        self.version = VERSION;
        self
    }

    /// Give every item without an id (new matches) the next one.
    pub fn assign_ids(&mut self) {
        for i in self.items.iter_mut().filter(|i| i.id == 0) {
            i.id = self.next_id;
            self.next_id += 1;
        }
    }

    pub fn item(&self, id: u64) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }
}

/// Why a change to the list was refused (D14). Nothing is written in either case.
#[derive(Debug, Clone, PartialEq)]
pub enum Refused {
    /// The list changed since the caller loaded it; it holds this revision now.
    Stale { current: u64 },
    /// No picture with this id in the meeting's list (gone, or never this meeting's).
    NoSuchPicture(u64),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // The prefixes are what the UI matches on.
            Refused::Stale { current } => write!(f, "stale: the screenshots changed meanwhile (now revision {current}); reload and try again"),
            Refused::NoSuchPicture(id) => write!(f, "no_such_picture: picture {id} isn't listed for this meeting any more"),
        }
    }
}

impl std::error::Error for Refused {}

/// Keep, leave out, or clear (`None`) one picture's choice, against `revision` (D8, D14).
pub fn set_choice(list: &mut ShotList, revision: u64, id: u64, choice: Option<Choice>) -> std::result::Result<(), Refused> {
    if list.revision != revision {
        return Err(Refused::Stale { current: list.revision });
    }
    let item = list.items.iter_mut().find(|i| i.id == id).ok_or(Refused::NoSuchPicture(id))?;
    item.choice = choice;
    if choice.is_some() {
        item.replaced_at = None;
    }
    Ok(())
}

/// One review draft edit (D7): the picture, the sha256 of the bytes the edit was made on (empty for
/// a row never fingerprinted), and the choice (`None` clears it).
pub type DraftEdit = (u64, String, Option<Choice>);

/// Done (D7 A2, D14): apply the whole review draft in one step. Drafted pictures take their
/// drafted choice (`None` clears it); then every picture without a choice takes the suggestion,
/// or Keep without one; `reviewed_at` is set. All or nothing: a stale revision, an unknown id, or
/// an edit made on other bytes than the picture holds now (a replacement since) refuses the whole
/// draft, so an old Keep can't land on new bytes.
pub fn apply_review(list: &mut ShotList, revision: u64, drafts: &[DraftEdit], now: &str) -> std::result::Result<(), Refused> {
    if list.revision != revision {
        return Err(Refused::Stale { current: list.revision });
    }
    if let Some((id, _, _)) = drafts.iter().find(|(id, _, _)| list.item(*id).is_none()) {
        return Err(Refused::NoSuchPicture(*id));
    }
    let listed_sha = |id: u64| list.item(id).and_then(|i| i.fingerprint.as_ref()).map_or("", |f| f.sha256.as_str());
    if drafts.iter().any(|(id, sha, _)| listed_sha(*id) != sha) {
        return Err(Refused::Stale { current: list.revision });
    }
    for (id, _, choice) in drafts {
        if let Some(i) = list.items.iter_mut().find(|i| i.id == *id) {
            i.choice = *choice;
        }
    }
    finish_review(list, now);
    Ok(())
}

/// A picture's place on the meeting timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub at_s: f64,
    pub place: Place,
}

// ------------------------------------------------------------------ when a picture was taken

/// When the picture was taken, from the first source that works (D1): the file name, the PNG
/// creation time, the birth time, the modification time. Name times are local, read in the
/// system zone at that date.
pub fn taken_at(path: &Path) -> Option<(DateTime<FixedOffset>, Source)> {
    taken_at_in(path, &Local)
}

/// [`taken_at`] with the zone file names are read in. A read error counts as "no time" here; the
/// matching code uses [`taken_at_checked`], which tells the two apart.
pub fn taken_at_in<Tz: TimeZone>(path: &Path, tz: &Tz) -> Option<(DateTime<FixedOffset>, Source)> {
    taken_at_checked(path, tz).ok().flatten()
}

/// [`taken_at_in`], but an I/O error reading the header or the file's metadata is an `Err`, not
/// "no time": a picture whose header can't be read right now must not be dated by its file dates
/// instead, which could hand it (and its choice) to another meeting (D15). `Ok(None)` only when
/// the file truly has no time to give.
pub fn taken_at_checked<Tz: TimeZone>(path: &Path, tz: &Tz) -> std::io::Result<Option<(DateTime<FixedOffset>, Source)>> {
    if let Some(t) = path.file_stem().and_then(|s| name_time(&s.to_string_lossy(), tz)) {
        return Ok(Some((t, Source::Name)));
    }
    if let Some(t) = png_creation_time_checked(path)? {
        return Ok(Some((t, Source::Png)));
    }
    let meta = std::fs::metadata(path)?;
    if let Ok(t) = meta.created() {
        return Ok(Some((DateTime::<Local>::from(t).fixed_offset(), Source::Created)));
    }
    Ok(meta.modified().ok().map(|t| (DateTime::<Local>::from(t).fixed_offset(), Source::Modified)))
}

/// The time in a GNOME (`Screenshot From 2026-12-10 14-09-45`) or KDE Spectacle
/// (`Screenshot_20261210_140945`) file name, read in `tz`. In a fall-back hour the earlier time
/// is taken; a time skipped by a spring-forward gap gives `None`. Anything after the time (a
/// ` (2)` suffix) is ignored.
pub fn name_time<Tz: TimeZone>(stem: &str, tz: &Tz) -> Option<DateTime<FixedOffset>> {
    let gnome = || {
        let rest = stem.get(..16).filter(|p| p.eq_ignore_ascii_case("screenshot from ")).and(stem.get(16..))?;
        NaiveDateTime::parse_from_str(rest.get(..19)?, "%Y-%m-%d %H-%M-%S").ok()
    };
    let kde = || NaiveDateTime::parse_from_str(stem.strip_prefix("Screenshot_")?.get(..15)?, "%Y%m%d_%H%M%S").ok();
    let naive = gnome().or_else(kde)?;
    tz.from_local_datetime(&naive).earliest().map(|t| t.fixed_offset())
}

/// The `Creation Time` of a PNG's `tEXt` chunks, reading only the header chunks before `IDAT`
/// (never the pixels). `None` for other files, when there is none, or when it isn't a known shape.
pub fn png_creation_time(path: &Path) -> Option<DateTime<FixedOffset>> {
    png_creation_time_checked(path).ok().flatten()
}

/// [`png_creation_time`], with I/O errors kept apart: opening or reading the file failing is an
/// `Err`. A file that ends early (not a PNG, or truncated) has no time: `Ok(None)`.
pub fn png_creation_time_checked(path: &Path) -> std::io::Result<Option<DateTime<FixedOffset>>> {
    fn eof_is_none<T>(r: std::io::Result<T>) -> std::io::Result<Option<T>> {
        match r {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e),
        }
    }
    let mut f = BufReader::new(std::fs::File::open(path)?);
    let mut signature = [0u8; 8];
    if eof_is_none(f.read_exact(&mut signature))?.is_none() || signature != PNG_SIGNATURE {
        return Ok(None);
    }
    for _ in 0..MAX_CHUNKS {
        let mut head = [0u8; 8];
        if eof_is_none(f.read_exact(&mut head))?.is_none() {
            return Ok(None);
        }
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let kind = &head[4..8];
        if kind == b"IDAT" || kind == b"IEND" {
            return Ok(None);
        }
        if kind == b"tEXt" && len <= MAX_TEXT_CHUNK {
            let mut data = vec![0u8; len];
            if eof_is_none(f.read_exact(&mut data))?.is_none() {
                return Ok(None);
            }
            f.seek_relative(4)?; // CRC
            let Some(nul) = data.iter().position(|b| *b == 0) else { continue };
            if &data[..nul] == b"Creation Time" {
                // tEXt is Latin-1
                let text: String = data[nul + 1..].iter().map(|&b| b as char).collect();
                return Ok(parse_creation_time(&text));
            }
        } else {
            f.seek_relative(len as i64 + 4)?;
        }
    }
    Ok(None)
}

/// A creation time with an offset: RFC 3339, RFC 2822, or GLib's `%c` in English or Portuguese
/// (`Thu 10 Dec 2026 02:03:22 PM -03`, `qui 10 dez 2026 14:03:22 -03`). The weekday is ignored.
/// A time without an offset is not a known shape: `None`.
pub fn parse_creation_time(s: &str) -> Option<DateTime<FixedOffset>> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t);
    }
    if let Ok(t) = DateTime::parse_from_rfc2822(s) {
        return Some(t);
    }
    let (mut day, mut month, mut year, mut time, mut pm, mut offset) = (None, None, None, None, None, None);
    for tok in s.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()) {
        let lower = tok.to_lowercase();
        if let Some(o) = offset_of(tok) {
            offset = Some(o);
        } else if tok.contains(':') {
            time = Some(NaiveTime::parse_from_str(tok, "%H:%M:%S").ok()?);
        } else if tok.bytes().all(|b| b.is_ascii_digit()) {
            match tok.len() {
                4 => year = tok.parse::<i32>().ok(),
                1 | 2 => day = tok.parse::<u32>().ok(),
                _ => return None,
            }
        } else if lower == "am" || lower == "pm" {
            pm = Some(lower == "pm");
        } else if let Some(m) = month_of(&lower) {
            month = Some(m);
        }
        // anything else (the weekday, a zone abbreviation) is ignored
    }
    let mut time = time?;
    if let Some(pm) = pm {
        let h = time.hour();
        if !(1..=12).contains(&h) {
            return None;
        }
        time = time.with_hour(h % 12 + if pm { 12 } else { 0 })?;
    }
    let date = NaiveDate::from_ymd_opt(year?, month?, day?)?;
    offset?.from_local_datetime(&date.and_time(time)).single()
}

/// `-03`, `+0530`, `-03:00`.
fn offset_of(tok: &str) -> Option<FixedOffset> {
    let sign = match tok.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = tok[1..].chars().filter(|c| *c != ':').collect();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i32, i32) = match digits.len() {
        2 => (digits.parse().ok()?, 0),
        4 => (digits[..2].parse().ok()?, digits[2..].parse().ok()?),
        _ => return None,
    };
    FixedOffset::east_opt(sign * (h * 3600 + m * 60))
}

/// Month abbreviations in English and Portuguese.
fn month_of(lower: &str) -> Option<u32> {
    let key: String = lower.trim_end_matches('.').chars().take(3).collect();
    const EN: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    const PT: [&str; 12] = ["jan", "fev", "mar", "abr", "mai", "jun", "jul", "ago", "set", "out", "nov", "dez"];
    EN.iter().position(|m| *m == key).or_else(|| PT.iter().position(|m| *m == key)).map(|i| i as u32 + 1)
}

// ------------------------------------------------------------------ meeting time

fn parse(s: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(s).ok()
}

fn seconds(d: Duration) -> f64 {
    d.num_milliseconds() as f64 / 1000.0
}

/// When the meeting ended on the wall clock (D4): `ended_at`, or for older meetings the start
/// plus the duration plus the pauses that ended. `None` for a legacy meeting that ended inside an
/// open pause: its stop time is unknowable.
pub fn ended_at(meta: &MeetingMeta) -> Option<DateTime<FixedOffset>> {
    window(meta).filter(|w| w.after_margin).map(|w| w.end)
}

/// A meeting's matching window (D2, D4).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Window {
    pub start: DateTime<FixedOffset>,
    /// The end of the core window; for a legacy meeting that ended in an open pause, the start of
    /// that pause (nothing at or after it is matched).
    pub end: DateTime<FixedOffset>,
    /// Whether the 3-min after-margin applies (not for the legacy open-pause case).
    pub after_margin: bool,
}

pub(crate) fn window(meta: &MeetingMeta) -> Option<Window> {
    let start = parse(&meta.started_at)?;
    if let Some(end) = meta.ended_at.as_deref().and_then(parse) {
        return Some(Window { start, end, after_margin: true });
    }
    // Legacy (no `ended_at`), conservative: an open pause means the stop time is unknown, so
    // matching stops where that pause began.
    if let Some(open) = meta.pauses.iter().filter(|p| p.to.is_none()).filter_map(|p| parse(&p.from)).min() {
        return Some(Window { start, end: open.max(start), after_margin: false });
    }
    let paused = meta
        .pauses
        .iter()
        .filter_map(|p| Some(parse(p.to.as_deref()?)? - parse(&p.from)?))
        .fold(Duration::zero(), |a, b| a + b);
    Some(Window { start, end: start + Duration::milliseconds((meta.duration_s * 1000.0) as i64) + paused, after_margin: true })
}

/// A recording's meeting-time timeline from its `timing.json` (spec 021): the wall-clock time of
/// meeting time 0, and the meeting time of the last anchor (the timeline's end, pauses included).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timeline {
    pub t0: DateTime<FixedOffset>,
    pub end_s: f64,
}

impl Timeline {
    pub fn of(t: &crate::timing::TimingFile) -> Option<Timeline> {
        Some(Timeline { t0: parse(&t.t0)?, end_s: t.end_s()? })
    }

    /// The meeting's timeline, `None` without a (readable) `timing.json`.
    pub fn load(store: &Store, id: &str) -> Option<Timeline> {
        Timeline::of(&store.timing(id).ok()??)
    }
}

/// [`meeting_time_on`] without a timeline: a legacy meeting.
pub fn meeting_time(meta: &MeetingMeta, t: DateTime<FixedOffset>) -> Option<Placement> {
    meeting_time_on(meta, None, t)
}

/// Where wall-clock time `t` falls in the meeting (D2–D4): `None` outside the window (1 min
/// before the start to 3 min after the end) and during a pause. This is the only place
/// screenshot times are computed.
/// - With the meeting's `timeline` (spec 021), meeting time is the wall time minus `t0`, pauses
///   **not** subtracted (meeting time includes them), clamped to the full timeline.
/// - Without one (legacy meetings), the wall time since the start minus the pauses that ended
///   before `t`, clamped to the duration.
pub fn meeting_time_on(meta: &MeetingMeta, timeline: Option<&Timeline>, t: DateTime<FixedOffset>) -> Option<Placement> {
    let w = window(meta)?;
    let duration = timeline.map_or(meta.duration_s, |tl| tl.end_s).max(0.0);
    if t < w.start - Duration::seconds(BEFORE_S) {
        return None;
    }
    if t < w.start {
        return Some(Placement { at_s: 0.0, place: Place::Before });
    }
    if !w.after_margin && t >= w.end {
        return None;
    }
    if t > w.end {
        return (t <= w.end + Duration::seconds(AFTER_S)).then_some(Placement { at_s: duration, place: Place::After });
    }
    let mut paused = Duration::zero();
    for p in &meta.pauses {
        let Some(from) = parse(&p.from) else { continue };
        let to = p.to.as_deref().and_then(parse).unwrap_or(w.end);
        if t >= from && t < to {
            return None;
        }
        if to <= t {
            paused += to - from;
        }
    }
    let at_s = match timeline {
        Some(tl) => seconds(t - tl.t0),
        None => seconds(t - w.start - paused),
    };
    Some(Placement { at_s: at_s.clamp(0.0, duration), place: Place::During })
}

/// Meetings whose screenshots are matched: finished recordings, not imports (D2).
pub fn matchable(meta: &MeetingMeta) -> bool {
    meta.finished && meta.imported_from.is_none()
}

/// A meeting that can own pictures (D13): a finished, non-imported one, or the one recording now
/// (its `recording.lock` held, D17), whose end isn't known yet.
#[derive(Clone, Copy, Debug)]
pub struct Candidate<'a> {
    pub meta: &'a MeetingMeta,
    pub recording: bool,
}

/// The candidate set for a scan: every matchable meeting, the ones recording now (`recording`:
/// ids whose lock is held), and the scanned meeting itself.
pub fn candidates_of<'a>(meta: &'a MeetingMeta, others: &'a [MeetingMeta], recording: &[String]) -> Vec<Candidate<'a>> {
    let mut out: Vec<Candidate<'a>> = others
        .iter()
        .filter(|o| o.id != meta.id)
        .filter_map(|o| {
            if matchable(o) {
                Some(Candidate { meta: o, recording: false })
            } else if !o.finished && o.imported_from.is_none() && recording.contains(&o.id) {
                Some(Candidate { meta: o, recording: true })
            } else {
                None
            }
        })
        .collect();
    out.push(Candidate { meta, recording: !meta.finished && recording.contains(&meta.id) });
    out
}

/// A candidate's claim on wall time `t` (D13).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Claim {
    /// Inside its window. `blocked`: inside one of its pauses, so nobody gets the picture.
    Core { blocked: bool },
    /// In a margin, this many seconds from the window.
    Margin(f64),
}

/// Inside one of the meeting's pauses: closed ones are `[from, to)`, an open one runs from `from` on.
fn in_pause(meta: &MeetingMeta, t: DateTime<FixedOffset>) -> bool {
    meta.pauses.iter().any(|p| {
        let Some(from) = parse(&p.from) else { return false };
        t >= from && p.to.as_deref().and_then(parse).is_none_or(|to| t < to)
    })
}

fn claim(c: &Candidate, t: DateTime<FixedOffset>) -> Option<Claim> {
    let before = Duration::seconds(BEFORE_S);
    if c.recording {
        let start = parse(&c.meta.started_at)?;
        return if t >= start {
            Some(Claim::Core { blocked: in_pause(c.meta, t) })
        } else if t >= start - before {
            Some(Claim::Margin(seconds(start - t)))
        } else {
            None
        };
    }
    let w = window(c.meta)?;
    if t >= w.start - before && t < w.start {
        return Some(Claim::Margin(seconds(w.start - t)));
    }
    if t >= w.start && (t <= w.end && (w.after_margin || t < w.end)) {
        return Some(Claim::Core { blocked: in_pause(c.meta, t) });
    }
    if w.after_margin && t > w.end && t <= w.end + Duration::seconds(AFTER_S) {
        return Some(Claim::Margin(seconds(t - w.end)));
    }
    None
}

/// Which meeting owns a picture taken at `t` (D13): the only place meetings are compared. Core
/// beats margin, then the nearer margin, then the earlier start, then the smaller id: a total
/// order, so exactly one meeting, or nobody, owns each picture whatever order meetings are
/// scanned in. A winning claim inside a pause gives nobody the picture.
pub fn owner<'a>(t: DateTime<FixedOffset>, candidates: &[Candidate<'a>]) -> Option<&'a MeetingMeta> {
    let key = |c: &Candidate, cl: Claim| {
        let (rank, dist) = match cl {
            Claim::Core { .. } => (0u8, 0.0),
            Claim::Margin(d) => (1, d),
        };
        (rank, dist, parse(&c.meta.started_at), c.meta.id.clone())
    };
    let best = candidates
        .iter()
        .filter_map(|c| claim(c, t).map(|cl| (key(c, cl), cl, c.meta)))
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))?;
    match best.1 {
        Claim::Core { blocked: true } => None,
        _ => Some(best.2),
    }
}

// ------------------------------------------------------------------ the folder

/// A file the scan looks at: a visible `.png`, `.jpg`/`.jpeg` or `.webp` file.
pub fn is_candidate(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    !name.starts_with('.') && EXTENSIONS.contains(&ext.as_str()) && path.is_file()
}

/// The folder's picture files, or `None` when it couldn't be read completely (D15): an
/// unreadable folder, an entry that errored, a file whose metadata can't be read. A dangling link
/// or a file that vanished meanwhile is simply not a picture.
fn candidates(dir: &Path) -> Option<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    let canon_dir = std::fs::canonicalize(dir).ok()?;
    for entry in std::fs::read_dir(dir).ok()? {
        let path = entry.ok()?.path();
        let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if name.starts_with('.') || !EXTENSIONS.contains(&ext.as_str()) {
            continue;
        }
        // D16: a link that leads out of the folder isn't one of its pictures
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
            && std::fs::canonicalize(&path).ok().and_then(|c| c.parent().map(Path::to_path_buf)) != Some(canon_dir.clone())
        {
            continue;
        }
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() => out.push(path),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(out)
}

/// What a re-check of an item's own path found (D15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileState {
    Present,
    /// Confirmed gone: not found, and its folder can be listed.
    Gone,
    /// Can't tell (unmounted, no permission, an error): the item is kept as it is.
    Unknown,
}

/// The state of an item's file (D15). It's confirmed gone only when its path is *not found*, its
/// directory can be listed, **and** that directory is the one it was matched in (`folder_id`):
/// an unmounted volume leaves an empty, listable mount point, which is another directory, so
/// absence there isn't deletion. Without a recorded `folder_id` (an older list) absence is never
/// taken as deletion.
pub fn file_state(item: &Item) -> FileState {
    let path = file_of(item);
    match std::fs::metadata(&path) {
        Ok(_) => FileState::Present,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let Some(parent) = path.parent() else { return FileState::Unknown };
            let listable = std::fs::read_dir(parent).is_ok();
            let same = item.folder_id.is_some() && folder_id(parent) == item.folder_id;
            if listable && same { FileState::Gone } else { FileState::Unknown }
        }
        Err(_) => FileState::Unknown,
    }
}

/// How the last scan went (D15), for the UI's status.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case", tag = "state", content = "reason")]
pub enum ScanStatus {
    Complete,
    /// Nothing was changed; the reason says why.
    Incomplete(String),
    /// The setting is off, or the meeting isn't matched (an import, still recording).
    Off,
}

/// The pictures in `dir` (not recursive) that belong to `meta`, oldest first, or `None` when the
/// folder couldn't be read completely (D15). `others` are the other meetings, for back-to-back
/// calls; `now` becomes each item's `added_at`.
pub fn scan(dir: &Path, meta: &MeetingMeta, others: &[MeetingMeta], recording: &[String], now: &str) -> Option<Vec<Item>> {
    scan_in(dir, meta, others, recording, now, &Local)
}

/// [`scan`] with the zone file names are read in.
pub fn scan_in<Tz: TimeZone>(dir: &Path, meta: &MeetingMeta, others: &[MeetingMeta], recording: &[String], now: &str, tz: &Tz) -> Option<Vec<Item>> {
    scan_in_with(dir, meta, others, recording, now, tz, &std::collections::HashMap::new(), None)
}

/// [`scan_in`], reusing `known` fingerprints (by `~` path) when size and mtime are unchanged, so
/// a re-scan doesn't re-hash every picture. A file whose time or bytes can't be read right now is
/// **skipped**, not dated by other means: it isn't added, and if it's already listed the merge
/// keeps its row and choice as they are (D15). The folder itself failing makes the scan incomplete.
/// `timeline` is the meeting's own (spec 021), for placement.
#[allow(clippy::too_many_arguments)]
pub fn scan_in_with<Tz: TimeZone>(dir: &Path, meta: &MeetingMeta, others: &[MeetingMeta], recording: &[String], now: &str, tz: &Tz, known: &std::collections::HashMap<String, Fingerprint>, timeline: Option<&Timeline>) -> Option<Vec<Item>> {
    let cands = candidates_of(meta, others, recording);
    let canon = std::fs::canonicalize(dir).ok()?;
    let folder = collapse_home(&canon);
    let fid = folder_id(&canon);
    let mut found: Vec<(DateTime<FixedOffset>, Item)> = Vec::new();
    for path in candidates(dir)? {
        let Ok(Some((t, source))) = taken_at_checked(&path, tz) else { continue };
        // D13: kept only when this meeting owns it
        if owner(t, &cands).map(|o| o.id.as_str()) != Some(meta.id.as_str()) {
            continue;
        }
        let Some(p) = meeting_time_on(meta, timeline, t) else { continue };
        let tilde = collapse_home(&path);
        let Ok(m) = std::fs::metadata(&path) else { continue };
        let fp = match known.get(&tilde) {
            Some(k) if k.size == m.len() && k.mtime_ns == mtime_ns(&m) => k.clone(),
            _ => match fingerprint(&path) {
                Ok(fp) => fp,
                Err(_) => continue,
            },
        };
        let item = Item { id: 0, path: tilde, folder: folder.clone(), fingerprint: Some(fp), taken_at: t.to_rfc3339(), source, at_s: p.at_s, place: p.place, added_at: now.into(), choice: None, suggestion: None, replaced_at: None, folder_id: fid };
        found.push((t, item));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    Some(found.into_iter().map(|(_, i)| i).collect())
}

/// What a re-check of an existing item found (D15, D16).
#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    /// The file is there; its fingerprint now, `None` when it couldn't be read whole.
    Present(Option<Fingerprint>),
    /// Confirmed gone ([`FileState::Gone`]).
    Gone,
    /// Can't tell: keep the item as it is.
    Unknown,
}

/// Merge a **complete** scan into the existing list (D5, D15, D16):
/// - items whose file is confirmed gone are dropped (`check` → `Gone`);
/// - an item whose bytes changed (another sha256) takes the new fingerprint, **loses its choice**
///   and gets `added_at = now`: it's back in review, held back until chosen again. A changed mtime
///   with the same bytes only updates the fingerprint. An item never fingerprinted (a list from
///   before D16) keeps a Leave out; otherwise it's held back the same way;
/// - items this meeting no longer owns (`owned`, D13: a later meeting's core or a nearer margin
///   took them) are dropped **with their choice**; the owner picks them up at its own scan. Items
///   from a previous folder stay while this meeting owns them;
/// - items scanned again keep their choice, suggestion and `added_at` and take the new placement;
/// - new ones are appended.
///
/// Returns the list, oldest first, and how many were added.
pub fn merge(existing: Vec<Item>, scanned: Vec<Item>, check: impl Fn(&Item) -> Check, owned: impl Fn(&Item) -> bool, now: &str) -> (Vec<Item>, usize) {
    let mut out: Vec<Item> = Vec::new();
    for mut i in existing {
        if !owned(&i) {
            continue;
        }
        let fp_now = match scanned.iter().find(|s| s.path == i.path) {
            Some(s) => s.fingerprint.clone(),
            None => match check(&i) {
                Check::Gone => continue,
                Check::Unknown => None,
                Check::Present(fp) => fp,
            },
        };
        if let Some(fp) = fp_now {
            match &i.fingerprint {
                Some(old) if old.sha256 == fp.sha256 => {}
                // never fingerprinted (a list from before D16): which bytes the choice was made on
                // is unknown. A Leave out stays; anything else is held back until chosen again.
                None if i.choice == Some(Choice::LeaveOut) => {}
                _ => {
                    i.choice = None;
                    i.added_at = now.into();
                    i.replaced_at = Some(now.into());
                }
            }
            i.fingerprint = Some(fp);
        }
        out.push(i);
    }
    let mut added = 0;
    for s in scanned {
        match out.iter_mut().find(|o| o.path == s.path) {
            Some(o) => {
                o.taken_at = s.taken_at;
                o.source = s.source;
                o.at_s = s.at_s;
                o.place = s.place;
            }
            None => {
                out.push(s);
                added += 1;
            }
        }
    }
    out.sort_by(|a, b| match (parse(&a.taken_at), parse(&b.taken_at)) {
        (Some(x), Some(y)) => x.cmp(&y),
        _ => a.taken_at.cmp(&b.taken_at),
    });
    (out, added)
}

/// Pictures waiting for a review (D7, A1): those without a choice that were added after the last
/// review (all of them before the first).
pub fn review_pending(list: &ShotList) -> usize {
    let after_review = |i: &Item| match list.reviewed_at.as_deref() {
        None => true,
        Some(r) => match (parse(&i.added_at), parse(r)) {
            (Some(a), Some(r)) => a > r,
            _ => i.added_at.as_str() > r,
        },
    };
    list.items.iter().filter(|i| i.choice.is_none() && after_review(i)).count()
}

/// Done (D7, A2): each picture without a choice takes the suggestion, or is kept without one.
pub fn finish_review(list: &mut ShotList, now: &str) {
    for i in list.items.iter_mut() {
        i.replaced_at = None; // Done covers every picture in the grid, replaced ones included
        if i.choice.is_some() {
            continue;
        }
        i.choice = Some(match &i.suggestion {
            Some(s) if !s.keep => Choice::LeaveOut,
            _ => Choice::Keep,
        });
    }
    list.reviewed_at = Some(now.into());
}

/// Pictures shown with the meeting, and the only ones an export may copy: everything not left out
/// (unreviewed ones count as kept, A2), except a picture whose file was replaced after it was
/// first seen until it's chosen again, and a row never fingerprinted (D16: no choice covers its
/// bytes yet). The transcript, the replay panel, the ticks and export all use this predicate.
pub fn kept(list: &ShotList) -> impl Iterator<Item = &Item> {
    list.items.iter().filter(|i| i.choice != Some(Choice::LeaveOut) && !held_back(i) && i.fingerprint.is_some())
}

/// A replaced file not chosen again yet (D16): only the review grid shows it.
pub fn held_back(i: &Item) -> bool {
    i.choice.is_none() && i.replaced_at.is_some()
}

/// The file an item points at.
pub fn file_of(item: &Item) -> std::path::PathBuf {
    expand(Path::new(&item.path))
}

/// Re-scan a meeting and merge into its `screenshots.json` (D5). Returns the list.
pub fn refresh(store: &Store, cfg: &ScreenshotsConfig, id: &str, now: DateTime<FixedOffset>) -> Result<Option<ShotList>> {
    Ok(refresh_status(store, cfg, id, now)?.0)
}

/// [`refresh`], also saying how the scan went. Nothing is scanned when the setting is off or for
/// meetings that aren't matched (imports, unfinished). An **incomplete** scan (D15) changes
/// nothing at all: a missing or unreadable folder, an entry that errored, or any meeting whose
/// `meta.json` can't be read (ownership needs the complete set). No file is written when nothing
/// ever matched.
pub fn refresh_status(store: &Store, cfg: &ScreenshotsConfig, id: &str, now: DateTime<FixedOffset>) -> Result<(Option<ShotList>, ScanStatus)> {
    refresh_live(store, &|| cfg.clone(), id, now)
}

/// [`refresh_status`] with the setting read from `settings` twice: once up front, and again under
/// the meeting's lock right before the folder is listed (D5). A scan that waited for the lock
/// while matching was turned off reads nothing.
pub fn refresh_live(store: &Store, settings: &dyn Fn() -> ScreenshotsConfig, id: &str, now: DateTime<FixedOffset>) -> Result<(Option<ShotList>, ScanStatus)> {
    let cfg = settings();
    let meta = store.meta(id)?;
    if !cfg.enabled || !matchable(&meta) {
        return Ok((store.screenshots(id), ScanStatus::Off));
    }
    if !cfg.dir.is_dir() {
        return Ok((store.screenshots(id), ScanStatus::Incomplete("Folder not found".into())));
    }
    let now = now.to_rfc3339();
    let mut status = ScanStatus::Complete;
    // The whole scan runs under the meeting's lock (D14): no other writer can slip a change in
    // between what this scan read and what it writes.
    let out = store.update_screenshots(id, |existing| {
        // D5: the setting as it is now, after the wait for the lock, not as it was before it
        let (list, st) = rescan_locked(store, &settings(), &meta, existing, &now);
        status = st;
        list
    })?;
    Ok((out, status))
}

/// The body of a re-scan, run **inside** the meeting's lock by its caller: the setting `cfg` read
/// there, the folder listed, ownership decided on the candidate set read there, and the merge.
/// Anything short of a complete scan returns `existing` unchanged with the reason (D15).
fn rescan_locked(store: &Store, cfg: &ScreenshotsConfig, meta: &MeetingMeta, existing: Option<ShotList>, now: &str) -> (Option<ShotList>, ScanStatus) {
    let (meta, now) = (meta.clone(), now.to_string());
    let mut status = ScanStatus::Complete;
    let out = (|| {
        if !cfg.enabled {
            status = ScanStatus::Off;
            return existing;
        }
        if !cfg.dir.is_dir() {
            status = ScanStatus::Incomplete("Folder not found".into());
            return existing;
        }
        let folder = collapse_home(&cfg.dir);
        let Ok(others) = store.list_strict() else {
            status = ScanStatus::Incomplete("A meeting couldn't be read".into());
            return existing;
        };
        let recording: Vec<String> = others.iter().filter(|o| store.recording_now(o)).map(|o| o.id.clone()).collect();
        let known: std::collections::HashMap<String, Fingerprint> = existing.iter().flat_map(|l| l.items.iter()).filter_map(|i| Some((i.path.clone(), i.fingerprint.clone()?))).collect();
        let timeline = Timeline::load(store, &meta.id);
        let Some(scanned) = scan_in_with(&cfg.dir, &meta, &others, &recording, &now, &Local, &known, timeline.as_ref()) else {
            status = ScanStatus::Incomplete("Folder can't be read".into());
            return existing;
        };
        if existing.is_none() && scanned.is_empty() {
            return None;
        }
        let mut list = existing.unwrap_or_else(|| ShotList::new(folder.clone()));
        let cands = candidates_of(&meta, &others, &recording);
        // D13 by the time the file holds now when it was rewritten since it was fingerprinted
        // (size or mtime differ): a replacement under the same name can carry another time, and
        // then belongs to whichever meeting that time falls in. An untouched file keeps its saved
        // time, and so does one whose header can't be read right now: it's never dated by its
        // file dates instead (an I/O error isn't "no time").
        let owned = |i: &Item| {
            let path = file_of(i);
            let rewritten = std::fs::metadata(&path).ok().is_some_and(|m| i.fingerprint.as_ref().is_none_or(|f| f.size != m.len() || f.mtime_ns != mtime_ns(&m)));
            let now_t = if rewritten { taken_at_checked(&path, &Local).ok().flatten().map(|(t, _)| t) } else { None };
            now_t.or_else(|| parse(&i.taken_at)).is_none_or(|t| owner(t, &cands).is_some_and(|o| o.id == meta.id))
        };
        let check = |i: &Item| match file_state(i) {
            FileState::Gone => Check::Gone,
            FileState::Unknown => Check::Unknown,
            FileState::Present => {
                let path = file_of(i);
                let reuse = std::fs::metadata(&path).ok().and_then(|m| i.fingerprint.clone().filter(|f| f.size == m.len() && f.mtime_ns == mtime_ns(&m)));
                Check::Present(reuse.or_else(|| fingerprint(&path).ok()))
            }
        };
        let (items, _added) = merge(std::mem::take(&mut list.items), scanned, check, owned, &now);
        list.items = items;
        // D15: an older item learns its directory's identity once its file is seen there
        for i in list.items.iter_mut().filter(|i| i.folder_id.is_none()) {
            let path = file_of(i);
            if std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                i.folder_id = path.parent().and_then(folder_id);
            }
        }
        list.assign_ids();
        list.folder = folder;
        Some(list)
    })();
    (out, status)
}

/// The saved pictures an export may copy (D13 "Export eligibility"), decided under the meeting's
/// lock right before the export writes anything:
/// - with matching on (`settings`, read under the lock), a re-scan runs first and must be
///   **complete**; with it off, no folder is read;
/// - either way the arbiter runs again on each kept picture's saved time, against every meeting's
///   record and the recording probe: only pictures it gives to **this** meeting now are eligible.
///
/// [`Eligible::Unconfirmed`] when ownership can't be established (an incomplete scan, or a meeting
/// record that can't be read): the export then skips only the screenshots part and says why (the
/// user's decision on D13). An `Err` is a real failure (the lock is busy, a write failed). The
/// bytes are verified later, at the copy (D16).
pub fn export_eligible(store: &Store, settings: &dyn Fn() -> ScreenshotsConfig, id: &str, now: DateTime<FixedOffset>) -> Result<Eligible> {
    let meta = store.meta(id)?;
    let now = now.to_rfc3339();
    // read twice, like refresh_live: up front, and again under the lock, which decides (D5)
    let early = settings();
    let mut verdict: std::result::Result<Vec<Item>, String> = Ok(Vec::new());
    store.update_screenshots(id, |existing| {
        let cfg = if early.enabled { settings() } else { early.clone() };
        let list = if cfg.enabled && matchable(&meta) {
            let (list, status) = rescan_locked(store, &cfg, &meta, existing, &now);
            if let ScanStatus::Incomplete(why) = status {
                verdict = Err(format!("can't confirm which screenshots belong to this meeting: {why}"));
                return list;
            }
            list
        } else {
            existing
        };
        let Some(l) = list.as_ref() else { return list };
        let Ok(others) = store.list_strict() else {
            verdict = Err("can't confirm which screenshots belong to this meeting: a meeting couldn't be read".into());
            return list;
        };
        let recording: Vec<String> = others.iter().filter(|o| store.recording_now(o)).map(|o| o.id.clone()).collect();
        let cands = candidates_of(&meta, &others, &recording);
        verdict = Ok(kept(l).filter(|i| parse(&i.taken_at).is_some_and(|t| owner(t, &cands).is_some_and(|o| o.id == meta.id))).cloned().collect());
        list
    })?;
    Ok(match verdict {
        Ok(items) => Eligible::Items(items),
        Err(why) => Eligible::Unconfirmed(why),
    })
}

/// What an export may do with the screenshots part (D13 "Export eligibility").
#[derive(Debug, Clone, PartialEq)]
pub enum Eligible {
    /// These pictures are this meeting's now; copy them (after verifying their bytes, D16).
    Items(Vec<Item>),
    /// Ownership can't be established: copy no screenshot, and say why.
    Unconfirmed(String),
}

/// Where the screenshot setting is read from at the moment of each automatic folder read (D5):
/// the app's live config, or the config file for the CLI, never a copy taken earlier.
pub type SettingsSource = std::sync::Arc<dyn Fn() -> ScreenshotsConfig + Send + Sync>;

/// The stop scan (D5): the setting is read now, so turning matching off during a call means no
/// folder read at Stop.
pub fn scan_at_stop(store: &Store, settings: &dyn Fn() -> ScreenshotsConfig, id: &str, now: DateTime<FixedOffset>) -> Result<Option<ShotList>> {
    Ok(refresh_live(store, settings, id, now)?.0)
}

/// What Settings shows about the folder (D10).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct FolderStatus {
    pub exists: bool,
    pub count: usize,
    /// RFC 3339 time the newest picture was taken.
    pub newest: Option<String>,
}

/// The Settings status line's facts, or `None` with the setting off: then the folder isn't read
/// at all (D5).
pub fn settings_status(cfg: &ScreenshotsConfig) -> Option<FolderStatus> {
    cfg.enabled.then(|| folder_status(&cfg.dir))
}

pub fn folder_status(dir: &Path) -> FolderStatus {
    if !dir.is_dir() {
        return FolderStatus { exists: false, count: 0, newest: None };
    }
    let files = candidates(dir).unwrap_or_default();
    let newest = files.iter().filter_map(|p| taken_at(p).map(|(t, _)| t)).max().map(|t| t.to_rfc3339());
    FolderStatus { exists: true, count: files.len(), newest }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::Pause;
    use std::path::PathBuf;

    /// A minimal PNG: IHDR, the given tEXt chunks, then IDAT and IEND (CRCs are not checked).
    pub(crate) fn png(texts: &[(&str, &str)], text_after_idat: &[(&str, &str)]) -> Vec<u8> {
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            out.extend(kind);
            out.extend(data);
            out.extend([0u8; 4]);
        }
        let text = |k: &str, v: &str| [k.as_bytes(), &[0], v.as_bytes()].concat();
        let mut out = PNG_SIGNATURE.to_vec();
        chunk(&mut out, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        for (k, v) in texts {
            chunk(&mut out, b"tEXt", &text(k, v));
        }
        chunk(&mut out, b"IDAT", &[0x78, 0x9c, 0x63, 0, 0, 0, 1, 0, 1]);
        for (k, v) in text_after_idat {
            chunk(&mut out, b"tEXt", &text(k, v));
        }
        chunk(&mut out, b"IEND", &[]);
        out
    }

    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fofoca-shots-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn t(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    /// Started 14:00:00-03:00, 32 min of meeting time, paused at 18:20 for 4 min: ends 14:36.
    pub(crate) fn meta(id: &str, started: &str, duration_s: f64, pauses: Vec<Pause>) -> MeetingMeta {
        MeetingMeta {
            id: id.into(),
            title: "Revisão".into(),
            started_at: started.into(),
            duration_s,
            ended_at: None,
            transcript_source: None,
            finished: true,
            attendees: vec![],
            labels: vec![],
            calendar_uid: None,
            pauses,
            steps_done: vec![],
            processed: true,
            keep_audio: None,
            audio_deleted_at: None,
            imported_from: None,
            separate_mic: false,
            import_source: None,
            queued: vec![],
            queued_at: None,
            rerun: false,
            graph: 0,
            skipped: vec![],
        }
    }

    fn paused_meeting() -> MeetingMeta {
        let pause = Pause { at_s: 1100.0, from: "2026-12-10T14:18:20-03:00".into(), to: Some("2026-12-10T14:22:20-03:00".into()) };
        meta("m", "2026-12-10T14:00:00-03:00", 1920.0, vec![pause])
    }

    #[test]
    fn name_patterns_gnome_and_kde() {
        let tz = FixedOffset::west_opt(3 * 3600).unwrap();
        let want = Some(t("2026-12-10T14:09:45-03:00"));
        assert_eq!(name_time("Screenshot From 2026-12-10 14-09-45", &tz), want);
        assert_eq!(name_time("Screenshot from 2026-12-10 14-09-45", &tz), want, "older GNOME");
        assert_eq!(name_time("Screenshot From 2026-12-10 14-09-45 (2)", &tz), want, "a copy suffix");
        assert_eq!(name_time("Screenshot_20261210_140945", &tz), want, "KDE Spectacle");
        assert_eq!(name_time("Screenshot_20261210_140945-1", &tz), want);
        for bad in ["Screenshot From 2026-12-10", "Screenshot From 2026-13-10 14-09-45", "slide", "Captura de tela de 2026-12-10 14-09-45", ""] {
            assert_eq!(name_time(bad, &tz), None, "{bad:?}");
        }
    }

    #[test]
    fn creation_time_shapes() {
        let want = Some(t("2026-12-10T14:03:22-03:00"));
        assert_eq!(parse_creation_time("Thu 10 Dec 2026 02:03:22 PM -03"), want, "GLib %c, en");
        assert_eq!(parse_creation_time("qui 10 dez 2026 14:03:22 -03"), want, "GLib %c, pt");
        assert_eq!(parse_creation_time("Thu Dec 10 14:03:22 2026 -0300"), want);
        assert_eq!(parse_creation_time("2026-12-10T14:03:22-03:00"), want);
        assert_eq!(parse_creation_time("Thu, 10 Dec 2026 14:03:22 -0300"), want);
        assert_eq!(parse_creation_time("Thu 10 Dec 2026 12:03:22 AM +05:30"), Some(t("2026-12-10T00:03:22+05:30")));
        for bad in ["Thu Dec 10 14:03:22 2026", "yesterday", "Thu 10 Dec 2026 14:03:22 PM -03", "", "10 Foo 2026 14:03:22 -03"] {
            assert_eq!(parse_creation_time(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn png_header_reader() {
        let dir = temp_dir("png");
        let write = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let ok = write("a.png", &png(&[("Software", "gnome-screenshot"), ("Creation Time", "Thu 10 Dec 2026 02:03:22 PM -03")], &[]));
        assert_eq!(png_creation_time(&ok), Some(t("2026-12-10T14:03:22-03:00")));
        let late = write("b.png", &png(&[], &[("Creation Time", "Thu 10 Dec 2026 02:03:22 PM -03")]));
        assert_eq!(png_creation_time(&late), None, "text after IDAT is not read");
        let odd = write("c.png", &png(&[("Creation Time", "sometime")], &[]));
        assert_eq!(png_creation_time(&odd), None, "unknown shape is skipped");
        let other = write("d.png", &png(&[("Comment", "Thu 10 Dec 2026 02:03:22 PM -03")], &[]));
        assert_eq!(png_creation_time(&other), None);
        let jpg = write("e.jpg", b"\xff\xd8\xff\xe0 not a png");
        assert_eq!(png_creation_time(&jpg), None);
        let short = write("f.png", &PNG_SIGNATURE[..5]);
        assert_eq!(png_creation_time(&short), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fallback_order_name_then_png_then_file_dates() {
        let dir = temp_dir("order");
        let tz = FixedOffset::west_opt(3 * 3600).unwrap();
        let text = [("Creation Time", "Thu 10 Dec 2026 02:03:22 PM -03")];
        let named = dir.join("Screenshot From 2026-12-10 14-09-45.png");
        std::fs::write(&named, png(&text, &[])).unwrap();
        assert_eq!(taken_at_in(&named, &tz), Some((t("2026-12-10T14:09:45-03:00"), Source::Name)), "the name wins");
        let unnamed = dir.join("slide.png");
        std::fs::write(&unnamed, png(&text, &[])).unwrap();
        assert_eq!(taken_at_in(&unnamed, &tz), Some((t("2026-12-10T14:03:22-03:00"), Source::Png)));
        let plain = dir.join("chart.webp");
        std::fs::write(&plain, b"RIFF....WEBP").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options().write(true).open(&plain).unwrap().set_modified(old).unwrap();
        let (when, source) = taken_at_in(&plain, &tz).unwrap();
        if std::fs::metadata(&plain).unwrap().created().is_ok() {
            assert_eq!(source, Source::Created, "birth time before mtime");
            assert!((Local::now().fixed_offset() - when).num_seconds().abs() < 120);
        } else {
            assert_eq!((source, when.timestamp()), (Source::Modified, 1_700_000_000));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dst_gap_and_fall_back() {
        let ny = chrono_tz::America::New_York;
        // 2026-03-08 02:30 doesn't exist in New York
        assert_eq!(name_time("Screenshot From 2026-03-08 02-30-00", &ny), None);
        assert_eq!(name_time("Screenshot From 2026-03-08 03-30-00", &ny), Some(t("2026-03-08T03:30:00-04:00")));
        // 2026-11-01 01:30 happens twice: the earlier (EDT) is taken
        assert_eq!(name_time("Screenshot From 2026-11-01 01-30-00", &ny), Some(t("2026-11-01T01:30:00-04:00")));
        assert_eq!(name_time("Screenshot From 2026-11-01 02-30-00", &ny), Some(t("2026-11-01T02:30:00-05:00")));
        // a name in the gap falls through to the PNG's own time
        let dir = temp_dir("dst");
        let p = dir.join("Screenshot From 2026-03-08 02-30-00.png");
        std::fs::write(&p, png(&[("Creation Time", "Sun 08 Mar 2026 03:30:04 AM -04")], &[])).unwrap();
        assert_eq!(taken_at_in(&p, &ny), Some((t("2026-03-08T03:30:04-04:00"), Source::Png)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_meeting_stopped_in_an_open_pause_matches_nothing_after_it() {
        // No `ended_at` (pre-027) and the last pause never closed: the stop time is unknowable.
        let open = Pause { at_s: 1500.0, from: "2026-12-10T14:25:00-03:00".into(), to: None };
        let m = meta("legacy", "2026-12-10T14:00:00-03:00", 1500.0, vec![open]);
        let at = |s: &str| meeting_time(&m, t(s));
        assert_eq!(ended_at(&m), None);
        assert_eq!(at("2026-12-10T14:10:00-03:00"), Some(Placement { at_s: 600.0, place: Place::During }));
        assert_eq!(at("2026-12-10T14:25:00-03:00"), None, "the pause start");
        assert_eq!(at("2026-12-10T14:26:00-03:00"), None, "inside the open pause");
        assert_eq!(at("2026-12-10T14:40:00-03:00"), None, "no after-margin");
        assert_eq!(at("2026-12-10T13:59:30-03:00"), Some(Placement { at_s: 0.0, place: Place::Before }));
        // the same meeting stopped properly (spec 027 D4): the pause closed at Stop, then a margin
        let mut new = m.clone();
        crate::session::close_meeting(&mut new, 1500.0, "2026-12-10T14:31:00-03:00", true);
        assert_eq!(meeting_time(&new, t("2026-12-10T14:26:00-03:00")), None);
        assert_eq!(meeting_time(&new, t("2026-12-10T14:33:00-03:00")).map(|p| p.place), Some(Place::After));
    }

    #[test]
    fn meeting_time_skips_pauses_and_tags_margins() {
        let m = paused_meeting();
        assert_eq!(ended_at(&m), Some(t("2026-12-10T14:36:00-03:00")), "derived: start + duration + pause");
        let at = |s: &str| meeting_time(&m, t(s));
        let during = |at_s: f64| Some(Placement { at_s, place: Place::During });
        assert_eq!(at("2026-12-10T13:58:59-03:00"), None, "more than a minute before");
        assert_eq!(at("2026-12-10T13:59:20-03:00"), Some(Placement { at_s: 0.0, place: Place::Before }));
        assert_eq!(at("2026-12-10T14:00:00-03:00"), during(0.0));
        assert_eq!(at("2026-12-10T14:09:45-03:00"), during(585.0));
        assert_eq!(at("2026-12-10T14:18:19-03:00"), during(1099.0));
        assert_eq!(at("2026-12-10T14:18:20-03:00"), None, "paused");
        assert_eq!(at("2026-12-10T14:20:00-03:00"), None, "paused");
        assert_eq!(at("2026-12-10T14:22:20-03:00"), during(1100.0), "the pause is cut out");
        assert_eq!(at("2026-12-10T14:25:00-03:00"), during(1260.0));
        assert_eq!(at("2026-12-10T14:36:00-03:00"), during(1920.0));
        assert_eq!(at("2026-12-10T14:37:50-03:00"), Some(Placement { at_s: 1920.0, place: Place::After }));
        assert_eq!(at("2026-12-10T14:39:01-03:00"), None, "more than three minutes after");
        // instants are compared, not strings: the same time in UTC
        assert_eq!(at("2026-12-10T17:09:45Z"), during(585.0));
        // a recorded ended_at wins over the derived one
        let mut m2 = m.clone();
        m2.ended_at = Some("2026-12-10T14:40:00-03:00".into());
        assert_eq!(meeting_time(&m2, t("2026-12-10T14:42:00-03:00")).unwrap().place, Place::After);
        assert_eq!(meeting_time(&m2, t("2026-12-10T14:38:00-03:00")).unwrap(), Placement { at_s: 1920.0, place: Place::During }, "clamped to the duration");
        // a pause that never resumed lasts until the end
        let mut m3 = m.clone();
        m3.pauses[0].to = None;
        m3.ended_at = Some("2026-12-10T14:36:00-03:00".into());
        assert_eq!(meeting_time(&m3, t("2026-12-10T14:30:00-03:00")), None);
    }

    #[test]
    fn with_timing_a_picture_after_a_pause_keeps_the_pause_in_its_time() {
        // paused 60–90 s; meeting time includes the pause (spec 021)
        let pause = Pause { at_s: 60.0, from: "2026-12-10T14:01:00-03:00".into(), to: Some("2026-12-10T14:01:30-03:00".into()) };
        let mut m = meta("m", "2026-12-10T14:00:00-03:00", 170.0, vec![pause]);
        m.ended_at = Some("2026-12-10T14:03:20-03:00".into());
        let tl = Timeline { t0: t("2026-12-10T14:00:00-03:00"), end_s: 200.0 };
        let on = |s: &str| meeting_time_on(&m, Some(&tl), t(s));
        assert_eq!(on("2026-12-10T14:02:05-03:00"), Some(Placement { at_s: 125.0, place: Place::During }), "not 95");
        assert_eq!(on("2026-12-10T14:01:10-03:00"), None, "inside the pause");
        assert_eq!(on("2026-12-10T14:03:15-03:00").unwrap().at_s, 195.0, "bounds are the full timeline, past duration_s");
        assert_eq!(on("2026-12-10T14:04:00-03:00"), Some(Placement { at_s: 200.0, place: Place::After }));
        assert_eq!(on("2026-12-10T13:59:30-03:00"), Some(Placement { at_s: 0.0, place: Place::Before }));
        // the same meeting without timing.json: today's rule
        assert_eq!(meeting_time(&m, t("2026-12-10T14:02:05-03:00")), Some(Placement { at_s: 95.0, place: Place::During }));
        // the timeline comes from timing.json's t0 and last anchor
        let file = crate::timing::TimingFile {
            version: 1,
            sample_rate: 16_000,
            t0: "2026-12-10T14:00:00.000-03:00".into(),
            tracks: crate::timing::Tracks { mic: Some(crate::timing::TrackAnchors { anchors: vec![(0.0, 0), (200.0, 2_720_000)] }), call: None },
        };
        assert_eq!(Timeline::of(&file), Some(tl));
    }

    #[test]
    fn with_timing_the_scan_and_the_export_place_a_picture_next_to_its_line() {
        let tz = FixedOffset::west_opt(3 * 3600).unwrap();
        let dir = temp_dir("timeline");
        write_named(&dir, "2026-12-10 14-02-05", "png");
        write_named(&dir, "2026-12-10 14-01-10", "png"); // inside the pause
        let pause = Pause { at_s: 60.0, from: "2026-12-10T14:01:00-03:00".into(), to: Some("2026-12-10T14:01:30-03:00".into()) };
        let mut m = meta("m", "2026-12-10T14:00:00-03:00", 170.0, vec![pause]);
        m.ended_at = Some("2026-12-10T14:03:20-03:00".into());
        let tl = Timeline { t0: t("2026-12-10T14:00:00-03:00"), end_s: 200.0 };
        let items = scan_in_with(&dir, &m, &[], &[], "now", &tz, &Default::default(), Some(&tl)).unwrap();
        assert_eq!(items.iter().map(|i| i.at_s).collect::<Vec<_>>(), [125.0], "placed at 125, the in-pause one excluded");
        let legacy = scan_in(&dir, &m, &[], &[], "now", &tz).unwrap();
        assert_eq!(legacy.iter().map(|i| i.at_s).collect::<Vec<_>>(), [95.0]);
        // the export puts it right before the line at 125 s (lines are in meeting time)
        let line = |start: f64| crate::model::Segment { start, end: start + 2.0, text: format!("line {start}"), track: crate::model::Track::Call, words: vec![], speaker: None };
        let meeting = crate::model::Meeting { meta: m, segments: vec![line(100.0), line(125.0), line(150.0)], summaries: vec![], speakers: Default::default(), notes: None };
        let shots = [crate::export::ShotFile { at_s: items[0].at_s, place: items[0].place, name: "02-05.png".into() }];
        let md = crate::export::transcript_md_with_shots(&meeting, "en", &shots);
        let (img, l100, l125) = (md.find("02-05.png").unwrap(), md.find("line 100").unwrap(), md.find("line 125").unwrap());
        assert!(l100 < img && img < l125, "{md}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn write_named(dir: &Path, at: &str, ext: &str) -> PathBuf {
        let p = dir.join(format!("Screenshot From {at}.{ext}"));
        std::fs::write(&p, b"x").unwrap();
        p
    }

    #[test]
    fn scan_matches_files_in_the_window_only() {
        let dir = temp_dir("scan");
        let tz = FixedOffset::west_opt(3 * 3600).unwrap();
        let m = paused_meeting();
        write_named(&dir, "2026-12-10 13-59-20", "png"); // before
        write_named(&dir, "2026-12-10 14-09-45", "png");
        write_named(&dir, "2026-12-10 14-10-02", "JPG");
        write_named(&dir, "2026-12-10 14-20-00", "png"); // paused
        write_named(&dir, "2026-12-10 14-37-50", "webp"); // after
        write_named(&dir, "2026-12-10 15-00-00", "png"); // outside
        write_named(&dir, "2026-12-10 14-11-00", "gif"); // not an image type we read
        std::fs::write(dir.join(".Screenshot From 2026-12-10 14-12-00.png"), b"x").unwrap(); // hidden
        std::fs::create_dir_all(dir.join("old")).unwrap();
        write_named(&dir.join("old"), "2026-12-10 14-13-00", "png"); // not recursive
        let items = scan_in(&dir, &m, &[], &[], "2026-12-10T14:40:00-03:00", &tz).unwrap();
        let got: Vec<(f64, Place, Source)> = items.iter().map(|i| (i.at_s, i.place, i.source)).collect();
        assert_eq!(got, vec![(0.0, Place::Before, Source::Name), (585.0, Place::During, Source::Name), (602.0, Place::During, Source::Name), (1920.0, Place::After, Source::Name)]);
        assert!(items.iter().all(|i| i.choice.is_none() && i.suggestion.is_none() && i.added_at == "2026-12-10T14:40:00-03:00"));
        assert!(items[1].path.ends_with("Screenshot From 2026-12-10 14-09-45.png"));
        assert_eq!(items[1].taken_at, "2026-12-10T14:09:45-03:00");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn back_to_back_meetings_core_wins_then_the_nearer_margin() {
        let dir = temp_dir("b2b");
        let tz = FixedOffset::west_opt(3 * 3600).unwrap();
        let a = meta("a", "2026-12-10T10:00:00-03:00", 1800.0, vec![]); // ends 10:30
        let b = meta("b", "2026-12-10T10:31:00-03:00", 1740.0, vec![]); // ends 11:00
        write_named(&dir, "2026-12-10 10-30-20", "png"); // A +20 s, B −40 s → A
        write_named(&dir, "2026-12-10 10-30-50", "png"); // A +50 s, B −10 s → B
        write_named(&dir, "2026-12-10 10-31-30", "png"); // A's margin, B's core → B
        write_named(&dir, "2026-12-10 10-29-00", "png"); // A's core, B's margin → A
        write_named(&dir, "2026-12-10 10-30-30", "png"); // 30 s from both → the earlier meeting, A
        let all = [a.clone(), b.clone()];
        let times = |m: &MeetingMeta| scan_in(&dir, m, &all, &[], "now", &tz).unwrap().into_iter().map(|i| i.taken_at).collect::<Vec<_>>();
        assert_eq!(times(&a), vec!["2026-12-10T10:29:00-03:00", "2026-12-10T10:30:20-03:00", "2026-12-10T10:30:30-03:00"]);
        assert_eq!(times(&b), vec!["2026-12-10T10:30:50-03:00", "2026-12-10T10:31:30-03:00"]);
        // an import next door doesn't claim anything
        let mut imported = b.clone();
        imported.imported_from = Some("call.m4a".into());
        assert_eq!(scan_in(&dir, &a, &[a.clone(), imported], &[], "now", &tz).unwrap().len(), 5);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_meeting_still_recording_claims_from_its_start() {
        let dir = temp_dir("live");
        let tz = FixedOffset::west_opt(3 * 3600).unwrap();
        let a = meta("a", "2026-12-10T10:00:00-03:00", 1800.0, vec![]); // ends 10:30
        let mut b = meta("b", "2026-12-10T10:31:30-03:00", 0.0, vec![]); // recording
        b.finished = false;
        write_named(&dir, "2026-12-10 10-30-20", "png"); // A +20 s, B −70 s → A
        write_named(&dir, "2026-12-10 10-31-00", "png"); // A +60 s, B −30 s → B
        write_named(&dir, "2026-12-10 10-32-00", "png"); // A's margin, B's core → B
        let times = |m: &MeetingMeta, others: &[MeetingMeta], recording: &[String]| {
            scan_in(&dir, m, others, recording, "now", &tz).unwrap().into_iter().map(|i| i.taken_at).collect::<Vec<_>>()
        };
        let live = ["b".to_string()];
        // A scanned while B is still recording (its lock held): B's pictures stay out of A
        assert_eq!(times(&a, &[a.clone(), b.clone()], &live), vec!["2026-12-10T10:30:20-03:00"]);
        // the control order: A scanned after B finished gives the same result, and B gets its two
        let mut done = b.clone();
        done.finished = true;
        done.duration_s = 1740.0;
        let all = [a.clone(), done.clone()];
        assert_eq!(times(&a, &all, &[]), vec!["2026-12-10T10:30:20-03:00"]);
        assert_eq!(times(&done, &all, &[]), vec!["2026-12-10T10:31:00-03:00", "2026-12-10T10:32:00-03:00"]);
        // B unfinished but nobody holds its lock (it crashed, even a minute ago): it claims
        // nothing, so a later call's margin pictures aren't suppressed
        assert_eq!(times(&a, &[a.clone(), b.clone()], &[]).len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn owner_core_beats_margin_then_nearer_then_earlier_then_id() {
        let mut a = meta("a", "2026-12-10T10:00:00-03:00", 1800.0, vec![]); // 10:00–10:30
        a.ended_at = Some("2026-12-10T10:30:00-03:00".into());
        let mut b = meta("b", "2026-12-10T10:31:00-03:00", 1740.0, vec![]); // 10:31–11:00
        b.ended_at = Some("2026-12-10T11:00:00-03:00".into());
        let both = [Candidate { meta: &a, recording: false }, Candidate { meta: &b, recording: false }];
        let who = |s: &str, c: &[Candidate]| owner(t(s), c).map(|m| m.id.clone());
        assert_eq!(who("2026-12-10T10:31:30-03:00", &both).as_deref(), Some("b"), "B's core beats A's margin");
        assert_eq!(who("2026-12-10T10:30:20-03:00", &both).as_deref(), Some("a"), "A +20 s vs B −40 s");
        assert_eq!(who("2026-12-10T10:30:50-03:00", &both).as_deref(), Some("b"), "A +50 s vs B −10 s");
        assert_eq!(who("2026-12-10T10:30:30-03:00", &both).as_deref(), Some("a"), "a tie goes to the earlier start");
        assert_eq!(who("2026-12-10T09:58:00-03:00", &both), None, "outside every window");
        // same start: the smaller id
        let mut a2 = a.clone();
        a2.id = "a2".into();
        let twins = [Candidate { meta: &a2, recording: false }, Candidate { meta: &a, recording: false }];
        assert_eq!(who("2026-12-10T10:10:00-03:00", &twins).as_deref(), Some("a"));
        // a pause in A's core gives the picture to nobody, even with B's margin next to it
        let mut paused = a.clone();
        paused.pauses = vec![Pause { at_s: 1700.0, from: "2026-12-10T10:28:20-03:00".into(), to: Some("2026-12-10T10:30:00-03:00".into()) }];
        paused.ended_at = Some("2026-12-10T10:30:30-03:00".into());
        let p = [Candidate { meta: &paused, recording: false }, Candidate { meta: &b, recording: false }];
        assert_eq!(who("2026-12-10T10:29:00-03:00", &p), None);
        // the meeting recording now: its core runs from its start on; its open pause blocks
        let mut live = meta("live", "2026-12-10T10:31:00-03:00", 0.0, vec![Pause { at_s: 300.0, from: "2026-12-10T10:40:00-03:00".into(), to: None }]);
        live.finished = false;
        let l = [Candidate { meta: &a, recording: false }, Candidate { meta: &live, recording: true }];
        assert_eq!(who("2026-12-10T10:31:30-03:00", &l).as_deref(), Some("live"));
        assert_eq!(who("2026-12-10T10:30:50-03:00", &l).as_deref(), Some("live"), "its before-margin, nearer than A's after-margin");
        assert_eq!(who("2026-12-10T10:45:00-03:00", &l), None, "in its open pause");
    }

    /// A scenario on a fresh store: A (finished) and the next call B, with pictures around A's end.
    /// `order` drives when B exists, records and finishes, and when each is scanned. Returns A's
    /// and B's final lists as (taken_at, choice).
    type Owned = Vec<(String, Option<Choice>)>;

    fn back_to_back(name: &str, order: u8) -> (Owned, Owned) {
        let root = temp_dir(name);
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let at = |secs: i64| start + Duration::seconds(secs);
        let mut a = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        a.finished = true;
        a.duration_s = 600.0;
        a.ended_at = Some(at(600).to_rfc3339());
        store.save_meta(&a).unwrap();
        for secs in [300, 620, 660, 700, 800] {
            // A's core, A +20 s, A +60 s (B −30 s), B's core, B's core
            std::fs::write(shots.join(format!("Screenshot From {}.png", at(secs).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"))), b"x").unwrap();
        }
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        let b_info = crate::StartInfo { started_at: Some(at(690).to_rfc3339()), ..Default::default() };
        let finish = |id: &str| store.update_meta(id, |m| crate::session::close_meeting(m, 300.0, &at(990).to_rfc3339(), true)).unwrap();
        let b_id = match order {
            // A opened (and reviewed: every picture Keep) before B exists; then B; then A again
            0 => {
                refresh(&store, &cfg, &a.id, now).unwrap();
                let l = store.screenshots(&a.id).unwrap();
                store.update_screenshots(&a.id, |x| x.map(|mut x| { apply_review(&mut x, l.revision, &[], "r").unwrap(); x })).unwrap();
                let b = store.create(&b_info).unwrap();
                finish(&b.id);
                refresh(&store, &cfg, &b.id, now).unwrap();
                refresh(&store, &cfg, &a.id, now).unwrap();
                b.id
            }
            // B scanned first, then A
            1 => {
                let b = store.create(&b_info).unwrap();
                finish(&b.id);
                refresh(&store, &cfg, &b.id, now).unwrap();
                refresh(&store, &cfg, &a.id, now).unwrap();
                b.id
            }
            // A opened while B records; B stops (lock released after the stop write); both scanned
            _ => {
                let (b, lock) = store.create_recording(&b_info).unwrap();
                refresh(&store, &cfg, &a.id, now).unwrap();
                finish(&b.id);
                drop(lock);
                refresh(&store, &cfg, &b.id, now).unwrap();
                refresh(&store, &cfg, &a.id, now).unwrap();
                b.id
            }
        };
        // times relative to A's start, so scenarios run at different moments compare equal
        let list = |id: &str| store.screenshots(id).map(|l| l.items.into_iter().map(|i| (format!("+{}s", (parse(&i.taken_at).unwrap() - start).num_seconds()), i.choice)).collect()).unwrap_or_default();
        let out = (list(&a.id), list(&b_id));
        std::fs::remove_dir_all(root).unwrap();
        out
    }

    #[test]
    fn every_opening_order_ends_with_the_same_owners() {
        let times = |v: &[(String, Option<Choice>)]| v.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
        let (a0, b0) = back_to_back("order0", 0);
        let (a1, b1) = back_to_back("order1", 1);
        let (a2, b2) = back_to_back("order2", 2);
        assert_eq!((a0.len(), b0.len()), (2, 3), "A: its core and +20 s; B: −30 s and its two core pictures");
        assert_eq!((times(&a0), times(&b0)), (times(&a1), times(&b1)), "A first vs B first");
        assert_eq!((times(&a0), times(&b0)), (times(&a2), times(&b2)), "A while B records");
        // order 0: A had reviewed (Keep) the pictures B now owns; they left A with their choice
        // and are unreviewed in B
        assert!(a0.iter().all(|x| x.1 == Some(Choice::Keep)));
        assert!(b0.iter().all(|x| x.1.is_none()));
    }

    fn item(path: &str, taken: &str, added: &str, choice: Option<Choice>) -> Item {
        Item { id: 0, path: path.into(), folder: String::new(), fingerprint: None, taken_at: taken.into(), source: Source::Name, at_s: 1.0, place: Place::During, added_at: added.into(), choice, suggestion: None, replaced_at: None, folder_id: None }
    }

    #[test]
    fn merge_keeps_choices_drops_gone_files_and_appends_new_ones() {
        let existing = vec![
            item("~/s/a.png", "2026-12-10T14:01:00-03:00", "2026-12-10T14:40:00-03:00", Some(Choice::LeaveOut)),
            item("~/s/gone.png", "2026-12-10T14:02:00-03:00", "2026-12-10T14:40:00-03:00", Some(Choice::Keep)),
            item("~/old/kept-from-the-old-folder.png", "2026-12-10T14:03:00-03:00", "2026-12-10T14:40:00-03:00", None),
            item("~/s/claimed-by-the-next-call.png", "2026-12-10T14:04:00-03:00", "2026-12-10T14:40:00-03:00", None),
        ];
        let mut rescanned_a = item("~/s/a.png", "2026-12-10T14:01:00-03:00", "later", None);
        rescanned_a.at_s = 60.0;
        let scanned = vec![rescanned_a, item("~/s/new.png", "2026-12-10T14:00:30-03:00", "2026-12-10T15:00:00-03:00", None)];
        let (out, added) = merge(existing, scanned, |i| if i.path.contains("gone") { Check::Gone } else { Check::Present(None) }, |i| !i.path.contains("claimed"), "2026-12-10T15:30:00-03:00");
        assert_eq!(added, 1);
        let paths: Vec<&str> = out.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(paths, vec!["~/s/new.png", "~/s/a.png", "~/old/kept-from-the-old-folder.png"], "sorted by time; a file from the old folder stays while owned; one another meeting owns now is dropped");
        assert_eq!((out[1].choice, out[1].at_s, out[1].added_at.as_str()), (Some(Choice::LeaveOut), 60.0, "2026-12-10T14:40:00-03:00"), "choice and added_at kept, placement updated");
        assert_eq!(out[0].added_at, "2026-12-10T15:00:00-03:00");
    }

    #[test]
    fn review_pending_and_finish_review_with_and_without_suggestions() {
        let mut list = ShotList { version: VERSION, revision: 0, next_id: 0, folder: "~/s".into(), reviewed_at: None, items: vec![
            item("a", "2026-12-10T14:01:00-03:00", "2026-12-10T14:40:00-03:00", None),
            item("b", "2026-12-10T14:02:00-03:00", "2026-12-10T14:40:00-03:00", Some(Choice::LeaveOut)),
            item("c", "2026-12-10T14:03:00-03:00", "2026-12-10T14:40:00-03:00", None),
            item("d", "2026-12-10T14:04:00-03:00", "2026-12-10T14:40:00-03:00", None),
        ] };
        // fingerprinted rows: a row never fingerprinted isn't kept at all (D16)
        for i in list.items.iter_mut() {
            i.fingerprint = Some(Fingerprint { size: 1, mtime_ns: 1, sha256: i.path.clone() });
        }
        let sugg = |keep| Some(Suggestion { keep, reason: "invented".into(), model: "m".into(), at: "x".into() });
        list.items[2].suggestion = sugg(false);
        list.items[3].suggestion = sugg(true);
        assert_eq!(review_pending(&list), 3);
        assert_eq!(kept(&list).count(), 3, "before Done nothing is hidden but the user's own leave-out");
        finish_review(&mut list, "2026-12-10T15:00:00-03:00");
        let choices: Vec<_> = list.items.iter().map(|i| i.choice).collect();
        assert_eq!(choices, vec![Some(Choice::Keep), Some(Choice::LeaveOut), Some(Choice::LeaveOut), Some(Choice::Keep)]);
        assert_eq!(list.reviewed_at.as_deref(), Some("2026-12-10T15:00:00-03:00"));
        assert_eq!(review_pending(&list), 0);
        // a re-scan adds a picture after the review: the banner comes back for it alone
        list.items.push(Item { fingerprint: Some(Fingerprint { size: 1, mtime_ns: 1, sha256: "e".into() }), ..item("e", "2026-12-10T14:05:00-03:00", "2026-12-10T15:10:00-03:00", None) });
        assert_eq!(review_pending(&list), 1);
        // an older one whose choice was cleared during "Review again" isn't new
        list.items[0].choice = None;
        assert_eq!(review_pending(&list), 1);
        assert_eq!(kept(&list).map(|i| i.path.as_str()).collect::<Vec<_>>(), vec!["a", "d", "e"]);
    }

    #[test]
    fn json_round_trips_with_null_choice_and_suggestion() {
        let list = ShotList { version: VERSION, revision: 0, next_id: 0, folder: "~/Pictures/Screenshots".into(), reviewed_at: None, items: vec![item("~/Pictures/Screenshots/x.png", "2026-12-10T14:09:45-03:00", "2026-12-10T14:32:10-03:00", None)] };
        let json = serde_json::to_value(&list).unwrap();
        assert_eq!(json["items"][0]["choice"], serde_json::Value::Null);
        assert_eq!(json["items"][0]["suggestion"], serde_json::Value::Null);
        assert_eq!(json["items"][0]["source"], "name");
        assert_eq!(json["items"][0]["place"], "during");
        assert_eq!(serde_json::from_value::<ShotList>(json).unwrap(), list);
        let left: Item = serde_json::from_str(r#"{"path":"p","taken_at":"t","source":"png","at_s":1,"place":"after","added_at":"a","choice":"leave_out"}"#).unwrap();
        assert_eq!((left.choice, left.suggestion, left.place, left.source), (Some(Choice::LeaveOut), None, Place::After, Source::Png));
    }

    #[test]
    fn refresh_writes_the_list_merges_and_respects_the_setting() {
        let root = temp_dir("refresh");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(2)).with_nanosecond(0).unwrap();
        let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        m.finished = true;
        m.duration_s = 600.0;
        m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&m).unwrap();
        let name = |secs: i64| format!("Screenshot From {}.png", (start + Duration::seconds(secs)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"));
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();

        // nothing matched: no file is written
        assert_eq!(refresh(&store, &cfg, &m.id, now).unwrap(), None);
        assert!(!store.dir(&m.id).join("screenshots.json").exists());

        std::fs::write(shots.join(name(30)), b"x").unwrap();
        std::fs::write(shots.join(name(90)), b"x").unwrap();
        let list = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!((list.items.len(), list.version), (2, VERSION));
        assert_eq!(store.screenshots(&m.id).unwrap(), list);

        // opening again with nothing new doesn't rewrite the file
        let file = store.dir(&m.id).join("screenshots.json");
        std::fs::write(&file, serde_json::to_vec(&list).unwrap()).unwrap(); // compact: a rewrite would pretty-print it
        assert_eq!(refresh(&store, &cfg, &m.id, now).unwrap().unwrap(), list);
        assert_eq!(std::fs::read(&file).unwrap(), serde_json::to_vec(&list).unwrap(), "not rewritten");

        // a choice survives a re-scan; a deleted file is dropped; a later one is added
        store.update_screenshots(&m.id, |l| l.map(|mut l| { l.items[0].choice = Some(Choice::LeaveOut); l })).unwrap();
        std::fs::remove_file(shots.join(name(90))).unwrap();
        std::fs::write(shots.join(name(700)), b"x").unwrap();
        let list = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        let got: Vec<_> = list.items.iter().map(|i| (i.at_s, i.place, i.choice)).collect();
        assert_eq!(got, vec![(30.0, Place::During, Some(Choice::LeaveOut)), (600.0, Place::After, None)]);

        // setting off, or folder gone: the list is left as it is
        std::fs::write(shots.join(name(60)), b"x").unwrap();
        assert_eq!(refresh(&store, &ScreenshotsConfig { enabled: false, ..cfg.clone() }, &m.id, now).unwrap().unwrap().items.len(), 2);
        assert_eq!(refresh(&store, &ScreenshotsConfig { dir: root.join("nope"), ..cfg.clone() }, &m.id, now).unwrap().unwrap().items.len(), 2);

        // imports are never matched
        let imp = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), imported_from: Some("call.m4a".into()), ..Default::default() }).unwrap();
        store.update_meta(&imp.id, |x| { x.finished = true; x.duration_s = 600.0; }).unwrap();
        assert_eq!(refresh(&store, &cfg, &imp.id, now).unwrap(), None);

        // the settings status line
        let st = folder_status(&shots);
        assert_eq!((st.exists, st.count), (true, 3));
        assert_eq!(st.newest, Some((start + Duration::seconds(700)).with_timezone(&Local).fixed_offset().to_rfc3339()));
        assert_eq!(folder_status(&root.join("nope")), FolderStatus { exists: false, count: 0, newest: None });
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_crashed_recording_claims_nothing_once_its_lock_is_gone() {
        let root = temp_dir("crashed");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut a = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        a.finished = true;
        a.duration_s = 600.0;
        a.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&a).unwrap();
        let at = |secs: i64| start + Duration::seconds(secs);
        std::fs::write(shots.join(format!("Screenshot From {}.png", at(660).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"))), b"x").unwrap(); // A +60 s
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        // B starts 20 s after A ended and is recording: the picture is in B's core
        let (b, lock) = store.create_recording(&crate::StartInfo { started_at: Some(at(620).to_rfc3339()), ..Default::default() }).unwrap();
        assert!(store.recording_now(&b));
        assert_eq!(refresh(&store, &cfg, &a.id, now).unwrap(), None, "B is recording: not A's");
        // B's process dies: the lock goes with it, B stays unfinished, and claims nothing
        drop(lock);
        assert!(!store.recording_now(&b) && !store.meta(&b.id).unwrap().finished);
        assert_eq!(refresh(&store, &cfg, &a.id, now).unwrap().unwrap().items.len(), 1, "A's after-margin picture is A's again");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A meeting with `n` listed pictures (no files needed: these tests change choices only).
    fn listed(name: &str, n: usize) -> (PathBuf, Store, String) {
        let root = temp_dir(name);
        let store = Store::new(root.join("meetings")).unwrap();
        let m = store.create(&crate::StartInfo::default()).unwrap();
        let mut list = ShotList::new("~/s".into());
        for k in 0..n {
            list.items.push(item(&format!("~/s/{k}.png"), "2026-12-10T14:01:00-03:00", "2026-12-10T14:40:00-03:00", None));
        }
        list.assign_ids();
        store.save_screenshots(&m.id, &list).unwrap();
        (root, store, m.id)
    }

    /// One locked choice change, retried on `Stale` like the UI does (reload, try again). Returns
    /// how many attempts were refused.
    fn choose_retrying(store: &Store, id: &str, item: u64, choice: Option<Choice>) -> usize {
        let mut refused = 0;
        loop {
            let seen = store.screenshots(id).unwrap().revision;
            let mut stale = false;
            let done = store.update_screenshots(id, |l| {
                let mut l = l?;
                let unchanged = l.clone();
                match set_choice(&mut l, seen, item, choice) {
                    Ok(()) => Some(l),
                    Err(Refused::Stale { .. }) => {
                        stale = true;
                        Some(unchanged)
                    }
                    Err(e) => panic!("{e}"),
                }
            });
            // A lock still busy after the bounded wait writes nothing, like a stale revision: the
            // UI says "try again". Under heavy load (slow fsyncs, several writers queued) that can
            // happen; retrying it keeps the claim these tests check: no update is lost or doubled.
            match done {
                Ok(_) => {}
                Err(e) if e.to_string().contains("is busy") => stale = true,
                Err(e) => panic!("{e:#}"),
            }
            if !stale {
                return refused;
            }
            refused += 1;
        }
    }

    #[test]
    fn ids_are_stable_never_reused_and_v1_lists_upgrade() {
        let root = temp_dir("ids");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        m.finished = true;
        m.duration_s = 600.0;
        m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&m).unwrap();
        let name = |secs: i64| shots.join(format!("Screenshot From {}.png", (start + Duration::seconds(secs)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S")));
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        std::fs::write(name(30), b"x").unwrap();
        std::fs::write(name(90), b"x").unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items.iter().map(|i| i.id).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(l.revision, 1);
        // the first picture leaves: the second keeps id 2 (no shifting onto a neighbour)
        std::fs::remove_file(name(30)).unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items.iter().map(|i| i.id).collect::<Vec<_>>(), vec![2]);
        assert_eq!(l.revision, 2);
        // it comes back: a new id, never the old one
        std::fs::write(name(30), b"x").unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items.iter().map(|i| (i.id, i.at_s)).collect::<Vec<_>>(), vec![(3, 30.0), (2, 90.0)]);
        assert!(store.screenshot_item(&m.id, 1).is_none(), "an old id addresses nothing");
        // a v1 file from a pre-release build: ids in list order on read, persisted on the next write
        let v1 = r#"{"version":1,"folder":"~/s","reviewed_at":null,"items":[
            {"path":"~/s/a.png","taken_at":"2026-12-10T14:01:00-03:00","source":"name","at_s":60,"place":"during","added_at":"x","choice":null},
            {"path":"~/s/b.png","taken_at":"2026-12-10T14:02:00-03:00","source":"name","at_s":120,"place":"during","added_at":"x","choice":"keep"}]}"#;
        std::fs::write(store.dir(&m.id).join("screenshots.json"), v1).unwrap();
        let read = store.screenshots(&m.id).unwrap();
        assert_eq!((read.version, read.next_id, read.items.iter().map(|i| i.id).collect::<Vec<_>>()), (VERSION, 3, vec![1, 2]));
        choose_retrying(&store, &m.id, 1, Some(Choice::LeaveOut));
        let on_disk: serde_json::Value = serde_json::from_slice(&std::fs::read(store.dir(&m.id).join("screenshots.json")).unwrap()).unwrap();
        assert_eq!((on_disk["version"].as_u64(), on_disk["items"][0]["id"].as_u64(), on_disk["items"][0]["choice"].as_str()), (Some(2), Some(1), Some("leave_out")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_replacement_with_another_time_moves_to_that_meeting() {
        let root = temp_dir("replaced-time");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(4)).with_nanosecond(0).unwrap();
        let meeting = |at: DateTime<FixedOffset>| {
            let mut m = store.create(&crate::StartInfo { started_at: Some(at.to_rfc3339()), ..Default::default() }).unwrap();
            m.finished = true;
            m.duration_s = 600.0;
            m.ended_at = Some((at + Duration::seconds(600)).to_rfc3339());
            store.save_meta(&m).unwrap();
            m
        };
        let (a, b) = (meeting(start), meeting(start + Duration::hours(2)));
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        // one ordinary name, no time in it: the PNG's creation time decides
        let file = shots.join("shot.png");
        std::fs::write(&file, png(&[("Creation Time", &(start + Duration::seconds(60)).to_rfc3339())], &[])).unwrap();
        assert_eq!(refresh(&store, &cfg, &a.id, now).unwrap().unwrap().items.len(), 1);
        assert_eq!(refresh(&store, &cfg, &b.id, now).unwrap(), None);
        // replaced by a picture taken during B
        std::fs::write(&file, png(&[("Creation Time", &(start + Duration::hours(2) + Duration::seconds(60)).to_rfc3339())], &[])).unwrap();
        // same size: the rewrite shows in the mtime, which a fast test could otherwise repeat
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        let bl = refresh(&store, &cfg, &b.id, now).unwrap().unwrap();
        assert_eq!(bl.items.len(), 1, "B owns the new picture");
        assert!(read_verified(&bl.items[0]).is_ok());
        let al = refresh(&store, &cfg, &a.id, now).unwrap().unwrap();
        assert!(al.items.is_empty(), "A no longer lists it, not even held back for review");
        assert_eq!(review_pending(&al), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_old_list_keeps_its_exclusions_when_first_fingerprinted() {
        let root = temp_dir("v1-upgrade");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        m.finished = true;
        m.duration_s = 600.0;
        m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&m).unwrap();
        let at = |s: i64| start + Duration::seconds(s);
        let name = |s: i64| format!("Screenshot From {}.png", at(s).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"));
        for s in [60, 120, 180] {
            std::fs::write(shots.join(name(s)), format!("picture {s}")).unwrap();
        }
        let folder = collapse_home(&std::fs::canonicalize(&shots).unwrap());
        let item = |s: i64, choice: &str| format!(r#"{{"path":"{folder}/{}","taken_at":"{}","source":"name","at_s":{s},"place":"during","added_at":"x","choice":{choice}}}"#, name(s), at(s).to_rfc3339());
        let v1 = format!(r#"{{"version":1,"folder":"{folder}","reviewed_at":"y","items":[{},{},{}]}}"#, item(60, r#""leave_out""#), item(120, r#""keep""#), item(180, "null"));
        std::fs::write(store.dir(&m.id).join("screenshots.json"), v1).unwrap();
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let l = refresh(&store, &cfg, &m.id, Local::now().fixed_offset()).unwrap().unwrap();
        assert!(l.items.iter().all(|i| i.fingerprint.is_some()));
        assert_eq!(l.items[0].choice, Some(Choice::LeaveOut), "the exclusion survives the first fingerprint");
        assert!(l.items[1..].iter().all(held_back), "the rest wait for a choice on bytes now known");
        assert_eq!(super::kept(&l).count(), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #52 S9: a picture dated only by its PNG header, left out, whose file becomes unreadable for a
    /// while with an mtime outside the call. The header read failing must not date it by the mtime
    /// (handing it, and its Leave out, to nobody): the row and the choice stay, and come back as
    /// they were once the file is readable again. The same for a v1 (unfingerprinted) Leave out.
    #[test]
    fn an_unreadable_header_keeps_the_row_and_its_leave_out() {
        // SAFETY: a plain getter.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: as root, chmod 000 doesn't stop reads");
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        for legacy in [false, true] {
            let root = temp_dir(if legacy { "s9-v1" } else { "s9" });
            let shots = root.join("Screenshots");
            std::fs::create_dir_all(&shots).unwrap();
            let store = Store::new(root.join("meetings")).unwrap();
            let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
            let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
            m.finished = true;
            m.duration_s = 600.0;
            m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
            store.save_meta(&m).unwrap();
            let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
            let now = Local::now().fixed_offset();
            // the name says nothing; only the header dates it, 2 min into the call
            let pic = shots.join("slide.png");
            let created = (start + Duration::seconds(120)).to_rfc3339();
            std::fs::write(&pic, png(&[("Creation Time", &created)], &[])).unwrap();
            if legacy {
                let folder = collapse_home(&std::fs::canonicalize(&shots).unwrap());
                let v1 = format!(
                    r#"{{"version":1,"folder":"{folder}","reviewed_at":null,"items":[{{"path":"{folder}/slide.png","taken_at":"{}","source":"png","at_s":120,"place":"during","added_at":"x","choice":"leave_out"}}]}}"#,
                    (start + Duration::seconds(120)).to_rfc3339()
                );
                std::fs::write(store.dir(&m.id).join("screenshots.json"), v1).unwrap();
            } else {
                let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
                assert_eq!(l.items.len(), 1);
                let (rev, id) = (l.revision, l.items[0].id);
                store.update_screenshots(&m.id, |x| x.map(|mut x| { set_choice(&mut x, rev, id, Some(Choice::LeaveOut)).unwrap(); x })).unwrap();
            }
            let before = store.screenshots(&m.id).unwrap();
            // the mtime moves far outside the call, and the contents can't be read for a while
            let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
            std::fs::File::options().write(true).open(&pic).unwrap().set_modified(old).unwrap();
            std::fs::set_permissions(&pic, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert!(taken_at_checked(&pic, &Local).is_err(), "a header that can't be read is an error, not 'no time'");
            let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
            assert_eq!(l.items.len(), 1, "legacy={legacy}: the row stays");
            assert_eq!((l.items[0].id, l.items[0].choice), (before.items[0].id, Some(Choice::LeaveOut)), "legacy={legacy}: same picture, still left out");
            // readable again: the same row, still left out, not a new unreviewed picture
            std::fs::set_permissions(&pic, std::fs::Permissions::from_mode(0o644)).unwrap();
            let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
            assert_eq!(l.items.len(), 1, "legacy={legacy}: not added again");
            let i = &l.items[0];
            assert_eq!((i.id, i.choice), (before.items[0].id, Some(Choice::LeaveOut)), "legacy={legacy}: the exclusion survived");
            assert!(i.fingerprint.is_some(), "legacy={legacy}: fingerprinted now that it can be read");
            assert_eq!(super::kept(&l).count(), 0, "legacy={legacy}: not shown or exported");
            assert_eq!(review_pending(&l), 0);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// #51 S5: absence counts as deletion only in the directory the picture was matched in. An
    /// unmounted volume leaves an empty mount point that can be listed: another directory, so the
    /// row and its choice stay. A deletion in the same directory still removes it.
    #[test]
    fn absence_is_deletion_only_in_the_same_directory() {
        let root = temp_dir("folder-id");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        m.finished = true;
        m.duration_s = 600.0;
        m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&m).unwrap();
        let name = |s: i64| format!("Screenshot From {}.png", (start + Duration::seconds(s)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"));
        for s in [60, 120] {
            std::fs::write(shots.join(name(s)), format!("picture {s}")).unwrap();
        }
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items.len(), 2);
        assert!(l.items.iter().all(|i| i.folder_id.is_some() && i.folder_id == folder_id(&shots)), "recorded at add");
        let (rev, first) = (l.revision, l.items[0].id);
        store.update_screenshots(&m.id, |x| x.map(|mut x| { set_choice(&mut x, rev, first, Some(Choice::LeaveOut)).unwrap(); x })).unwrap();

        // the volume goes away: an empty directory stands at the same path (the old one is moved
        // aside first, so the new one can't reuse its inode)
        let aside = root.join("unmounted");
        std::fs::rename(&shots, &aside).unwrap();
        std::fs::create_dir_all(&shots).unwrap();
        assert_ne!(folder_id(&shots), folder_id(&aside));
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items.len(), 2, "an empty mount point isn't a deletion");
        assert_eq!(l.items[0].choice, Some(Choice::LeaveOut), "the choice stays");
        // the volume comes back: the same rows
        std::fs::remove_dir(&shots).unwrap();
        std::fs::rename(&aside, &shots).unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!((l.items.len(), l.items[0].choice), (2, Some(Choice::LeaveOut)));

        // a real deletion in that same directory removes the row
        std::fs::remove_file(shots.join(name(120))).unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items.len(), 1);

        // an older row without a recorded directory: its absence is never taken as deletion...
        store.update_screenshots(&m.id, |x| x.map(|mut x| { x.items[0].folder_id = None; x })).unwrap();
        let bytes = std::fs::read(shots.join(name(60))).unwrap();
        std::fs::remove_file(shots.join(name(60))).unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!((l.items.len(), l.items[0].folder_id, l.items[0].choice), (1, None, Some(Choice::LeaveOut)));
        // ...and it learns the directory once its file is seen there again
        std::fs::write(shots.join(name(60)), bytes).unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!((l.items[0].folder_id, l.items[0].choice), (folder_id(&shots), Some(Choice::LeaveOut)));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #51 S6: the one kept predicate leaves out left-out, held-back and never-fingerprinted rows.
    #[test]
    fn kept_needs_a_choice_that_covers_known_bytes() {
        let fp = Fingerprint { size: 1, mtime_ns: 1, sha256: "ab".into() };
        let with = |choice, fp: Option<Fingerprint>, replaced: Option<&str>| Item { fingerprint: fp, choice, replaced_at: replaced.map(str::to_string), ..item("~/s/x.png", "2026-12-10T14:01:00-03:00", "a", None) };
        let mut l = ShotList::new("~/s".into());
        l.items = vec![
            with(Some(Choice::Keep), Some(fp.clone()), None),      // kept
            with(None, Some(fp.clone()), None),                    // unreviewed: kept (A2)
            with(Some(Choice::LeaveOut), Some(fp.clone()), None),  // left out
            with(None, Some(fp.clone()), Some("r")),               // replaced, not chosen again
            with(Some(Choice::Keep), None, None),                  // a v1 Keep never fingerprinted
        ];
        l.assign_ids();
        assert_eq!(super::kept(&l).map(|i| i.id).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn png_header_errors_are_not_missing_times() {
        let dir = temp_dir("png-checked");
        assert!(png_creation_time_checked(&dir.join("absent.png")).is_err(), "can't open: an error");
        std::fs::write(dir.join("short.png"), &PNG_SIGNATURE[..5]).unwrap();
        assert_eq!(png_creation_time_checked(&dir.join("short.png")).unwrap(), None, "truncated: no time");
        std::fs::write(dir.join("photo.jpg"), b"\xff\xd8\xff\xe0 not a png").unwrap();
        assert_eq!(png_creation_time_checked(&dir.join("photo.jpg")).unwrap(), None);
        std::fs::write(dir.join("plain.png"), png(&[], &[])).unwrap();
        assert_eq!(png_creation_time_checked(&dir.join("plain.png")).unwrap(), None, "no Creation Time: no time");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_revisions_and_unknown_ids_are_refused_with_nothing_written() {
        let (root, store, id) = listed("refused", 3);
        let file = store.dir(&id).join("screenshots.json");
        let l = store.screenshots(&id).unwrap();
        let mut copy = l.clone();
        assert_eq!(set_choice(&mut copy, l.revision + 1, 1, Some(Choice::Keep)), Err(Refused::Stale { current: l.revision }));
        assert_eq!(set_choice(&mut copy, l.revision, 9, Some(Choice::Keep)), Err(Refused::NoSuchPicture(9)));
        assert_eq!(copy, l, "a refusal changes nothing");
        // Done is all or nothing: one unknown id refuses the whole draft
        let draft: [DraftEdit; 2] = [(1, String::new(), Some(Choice::LeaveOut)), (9, String::new(), Some(Choice::Keep))];
        assert_eq!(apply_review(&mut copy, l.revision, &draft, "now"), Err(Refused::NoSuchPicture(9)));
        assert_eq!(copy, l);
        assert_eq!(apply_review(&mut copy, l.revision + 5, &draft[..1], "now"), Err(Refused::Stale { current: l.revision }));
        // through the store: a stale change leaves the file byte for byte
        let before = std::fs::read_to_string(&file).unwrap();
        store.update_screenshots(&id, |x| x.map(|mut x| { let u = x.clone(); if set_choice(&mut x, 99, 1, Some(Choice::Keep)).is_err() { u } else { x } })).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap() == before, "not rewritten");
        // Done applies the draft, then fills the untouched ones, in one write
        let mut ok = store.screenshots(&id).unwrap();
        let rev = ok.revision;
        apply_review(&mut ok, rev, &[(2, String::new(), Some(Choice::LeaveOut))], "2026-12-10T15:00:00-03:00").unwrap();
        assert_eq!(ok.items.iter().map(|i| i.choice).collect::<Vec<_>>(), vec![Some(Choice::Keep), Some(Choice::LeaveOut), Some(Choice::Keep)]);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #51 S7: a draft edit is tied to the bytes it was made on. A picture replaced since (same id,
    /// new sha256) refuses the whole Done as stale, with nothing written; the edit for an unchanged
    /// sibling goes through once resent alone.
    #[test]
    fn a_draft_edit_on_replaced_bytes_refuses_done() {
        let (root, store, id) = listed("draft-sha", 2);
        let fp = |sha: &str| Some(Fingerprint { size: 1, mtime_ns: 1, sha256: sha.into() });
        store.update_screenshots(&id, |x| x.map(|mut x| { x.items[0].fingerprint = fp("old"); x.items[1].fingerprint = fp("same"); x })).unwrap();
        // the page made its edits on "old" and "same"; a re-scan then found new bytes in picture 1
        store.update_screenshots(&id, |x| x.map(|mut x| { x.items[0].fingerprint = fp("new"); x })).unwrap();
        let l = store.screenshots(&id).unwrap();
        let file = store.dir(&id).join("screenshots.json");
        let before = std::fs::read_to_string(&file).unwrap();
        let edits: [DraftEdit; 2] = [(1, "old".into(), Some(Choice::Keep)), (2, "same".into(), Some(Choice::LeaveOut))];
        let mut copy = l.clone();
        assert_eq!(apply_review(&mut copy, l.revision, &edits, "now"), Err(Refused::Stale { current: l.revision }), "the old Keep can't land on new bytes");
        assert_eq!(copy, l, "nothing applied");
        store.update_screenshots(&id, |x| x.map(|mut x| { let u = x.clone(); if apply_review(&mut x, l.revision, &edits, "now").is_err() { u } else { x } })).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "nothing written");
        // the reloaded draft keeps only the unchanged sibling's edit: that goes through
        let mut ok = l.clone();
        apply_review(&mut ok, l.revision, &edits[1..], "2026-12-10T15:00:00-03:00").unwrap();
        assert_eq!(ok.items.iter().map(|i| i.choice).collect::<Vec<_>>(), vec![Some(Choice::Keep), Some(Choice::LeaveOut)]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn two_writer_threads_lose_no_update() {
        let (root, store, id) = listed("threads", 4);
        let start_rev = store.screenshots(&id).unwrap().revision;
        const ROUNDS: usize = 25;
        let handles: Vec<_> = (1..=4u64)
            .map(|item| {
                // each thread has its own Store handle: separate opens, as two windows would
                let (store, id) = (Store::new(store.root()).unwrap(), id.clone());
                std::thread::spawn(move || {
                    let mut refused = 0;
                    for k in 0..ROUNDS {
                        let choice = if k.is_multiple_of(2) { Choice::LeaveOut } else { Choice::Keep };
                        refused += choose_retrying(&store, &id, item, Some(choice));
                    }
                    refused
                })
            })
            .collect();
        let refused: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        let l = store.screenshots(&id).unwrap();
        assert_eq!(l.revision, start_rev + 4 * ROUNDS as u64, "every write counted once: none overwrote another ({refused} stale retries)");
        let last = if (ROUNDS - 1).is_multiple_of(2) { Choice::LeaveOut } else { Choice::Keep };
        assert!(l.items.iter().all(|i| i.choice == Some(last)), "each thread's last choice survived");
        let leftovers: Vec<_> = std::fs::read_dir(store.dir(&id)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".tmp")).collect();
        assert!(leftovers.is_empty(), "unique temp files, all renamed: {leftovers:?}");
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The second process of `a_second_process_and_this_one_lose_no_update` (run by it, with
    /// FOFOCA_SHOTS_CHILD set; does nothing otherwise).
    #[test]
    #[ignore]
    fn child_writer() {
        let Ok(spec) = std::env::var("FOFOCA_SHOTS_CHILD") else { return };
        let parts: Vec<&str> = spec.split('|').collect();
        let store = Store::new(parts[0]).unwrap();
        let rounds: usize = parts[2].parse().unwrap();
        for k in 0..rounds {
            let choice = if k.is_multiple_of(2) { Choice::Keep } else { Choice::LeaveOut };
            choose_retrying(&store, parts[1], 2, Some(choice));
        }
    }

    #[test]
    fn a_second_process_and_this_one_lose_no_update() {
        let (root, store, id) = listed("process", 2);
        let start_rev = store.screenshots(&id).unwrap().revision;
        const ROUNDS: usize = 30;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "screenshots::tests::child_writer", "--test-threads=1", "--quiet"])
            .env("FOFOCA_SHOTS_CHILD", format!("{}|{id}|{ROUNDS}", store.root().display()))
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        for k in 0..ROUNDS {
            let choice = if k.is_multiple_of(2) { Choice::LeaveOut } else { Choice::Keep };
            choose_retrying(&store, &id, 1, Some(choice));
        }
        assert!(child.wait().unwrap().success(), "the second process ran its writes");
        let l = store.screenshots(&id).unwrap();
        assert_eq!(l.revision, start_rev + 2 * ROUNDS as u64, "both processes' writes counted: the lock is shared across processes");
        assert_eq!((l.items[0].choice, l.items[1].choice), (Some(Choice::Keep), Some(Choice::LeaveOut)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_incomplete_scan_changes_nothing_and_deletion_must_be_confirmed() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("incomplete");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        m.finished = true;
        m.duration_s = 600.0;
        m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&m).unwrap();
        let name = |dir: &Path, secs: i64| dir.join(format!("Screenshot From {}.png", (start + Duration::seconds(secs)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S")));
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        for secs in [30, 60, 90] {
            std::fs::write(name(&shots, secs), b"x").unwrap();
        }
        refresh(&store, &cfg, &m.id, now).unwrap();
        store.update_screenshots(&m.id, |l| l.map(|mut l| { l.items[0].choice = Some(Choice::LeaveOut); l })).unwrap();
        let saved = store.screenshots(&m.id).unwrap();
        let unchanged = |what: &str, cfg: &ScreenshotsConfig| {
            let (list, status) = refresh_status(&store, cfg, &m.id, now).unwrap();
            assert_eq!(list.as_ref(), Some(&saved), "{what}: nothing changed");
            assert!(matches!(status, ScanStatus::Incomplete(_)), "{what}: {status:?}");
        };
        // a missing folder (unmounted): nothing dropped, choices kept
        unchanged("missing folder", &ScreenshotsConfig { enabled: true, dir: root.join("unmounted") });
        // an unreadable folder, even with a file really gone meanwhile
        std::fs::remove_file(name(&shots, 90)).unwrap();
        let running_as_root = unsafe { libc::geteuid() } == 0;
        if !running_as_root {
            std::fs::set_permissions(&shots, std::fs::Permissions::from_mode(0o000)).unwrap();
            unchanged("unreadable folder", &cfg);
            std::fs::set_permissions(&shots, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // another meeting's meta.json can't be read: ownership is unknown, so nothing changes
        let other = store.create(&crate::StartInfo::default()).unwrap();
        std::fs::write(store.dir(&other.id).join("meta.json"), b"{ not json").unwrap();
        unchanged("unreadable meeting", &cfg);
        std::fs::remove_dir_all(store.dir(&other.id)).unwrap();
        // a complete scan: the confirmed deletion goes, the others (and the choice) stay
        let (list, status) = refresh_status(&store, &cfg, &m.id, now).unwrap();
        assert_eq!(status, ScanStatus::Complete);
        assert_eq!(list.unwrap().items.iter().map(|i| (i.at_s, i.choice)).collect::<Vec<_>>(), vec![(30.0, Some(Choice::LeaveOut)), (60.0, None)]);
        // the folder setting changes to an empty one: nothing is removed by that alone, and the
        // old items are re-checked by their own path
        let empty = root.join("Empty");
        std::fs::create_dir_all(&empty).unwrap();
        let moved = ScreenshotsConfig { enabled: true, dir: empty };
        assert_eq!(refresh(&store, &moved, &m.id, now).unwrap().unwrap().items.len(), 2);
        if !running_as_root {
            // the old folder becomes unreadable and a file in it is gone: can't tell, so kept
            let it = store.screenshots(&m.id).unwrap().items.into_iter().find(|i| file_of(i).file_name() == name(&shots, 60).file_name()).unwrap();
            std::fs::remove_file(name(&shots, 60)).unwrap();
            std::fs::set_permissions(&shots, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(file_state(&it), FileState::Unknown);
            assert_eq!(refresh(&store, &moved, &m.id, now).unwrap().unwrap().items.len(), 2);
            std::fs::set_permissions(&shots, std::fs::Permissions::from_mode(0o755)).unwrap();
            // readable again: now confirmed gone
            assert_eq!(file_state(&it), FileState::Gone);
            assert_eq!(refresh(&store, &moved, &m.id, now).unwrap().unwrap().items.len(), 1);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_keep_covers_the_reviewed_bytes_only() {
        let root = temp_dir("fingerprint");
        let shots = root.join("Screenshots");
        let elsewhere = root.join("Elsewhere");
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        m.finished = true;
        m.duration_s = 600.0;
        m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&m).unwrap();
        let name = |secs: i64| format!("Screenshot From {}.png", (start + Duration::seconds(secs)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"));
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        std::fs::write(shots.join(name(30)), png(&[("Comment", "invented slide")], &[])).unwrap();
        // a link in the folder that leads out of it is not one of its pictures
        std::fs::write(elsewhere.join(name(60)), png(&[], &[])).unwrap();
        std::os::unix::fs::symlink(elsewhere.join(name(60)), shots.join(name(60))).unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items.len(), 1, "the escaping link is skipped");
        let fp = l.items[0].fingerprint.clone().unwrap();
        assert_eq!(fp.sha256.len(), 64);
        let rev = l.revision;
        store.update_screenshots(&m.id, |x| x.map(|mut x| { apply_review(&mut x, rev, &[], "2026-12-10T15:00:00-03:00").unwrap(); x })).unwrap();
        let kept = store.screenshots(&m.id).unwrap().items[0].clone();
        assert_eq!(kept.choice, Some(Choice::Keep));
        assert!(read_verified(&kept).is_ok(), "the reviewed bytes verify");
        // touched but the same bytes: still the reviewed picture, the Keep stands
        let same = std::fs::read(shots.join(name(30))).unwrap();
        std::fs::write(shots.join(name(30)), &same).unwrap();
        let l = refresh(&store, &cfg, &m.id, now).unwrap().unwrap();
        assert_eq!(l.items[0].choice, Some(Choice::Keep));
        // replaced with other bytes at the same path: not served or exported, and back in review
        std::fs::write(shots.join(name(30)), png(&[("Comment", "a different picture")], &[])).unwrap();
        assert_eq!(read_verified(&kept), Err(Unverified::Changed));
        let later = (now + Duration::minutes(5)).to_rfc3339();
        let l = refresh(&store, &cfg, &m.id, now + Duration::minutes(5)).unwrap().unwrap();
        let i = &l.items[0];
        assert_eq!((i.choice, i.added_at.as_str(), i.id), (None, later.as_str(), kept.id), "same id, choice cleared, new again");
        assert_ne!(i.fingerprint.as_ref().unwrap().sha256, fp.sha256);
        assert_eq!(review_pending(&l), 1, "the banner comes back for it");
        assert!(read_verified(i).is_ok(), "the new bytes are what's listed now");
        // held back until chosen again: only the review grid shows it; never inline, replay or export
        assert!(held_back(i) && super::kept(&l).next().is_none(), "the replaced picture isn't shown as kept");
        let mut chosen = l.clone();
        let r = chosen.revision;
        set_choice(&mut chosen, r, i.id, Some(Choice::Keep)).unwrap();
        assert!(!held_back(&chosen.items[0]) && super::kept(&chosen).count() == 1, "a new Keep covers the new bytes");
        let mut done = l.clone();
        let r = done.revision;
        apply_review(&mut done, r, &[], "2026-12-10T16:00:00-03:00").unwrap();
        assert_eq!((done.items[0].choice, done.items[0].replaced_at.as_deref()), (Some(Choice::Keep), None), "Done covers it too");
        // an item whose path now resolves outside its folder is refused
        std::fs::remove_file(shots.join(name(30))).unwrap();
        std::fs::write(elsewhere.join("x.png"), std::fs::read(elsewhere.join(name(60))).unwrap()).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("x.png"), shots.join(name(30))).unwrap();
        assert_eq!(read_verified(i), Err(Unverified::OutsideFolder));
        // never fingerprinted: refused
        let mut bare = i.clone();
        bare.fingerprint = None;
        assert_eq!(read_verified(&bare), Err(Unverified::NoFingerprint));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_setting_is_read_at_each_automatic_folder_read() {
        let root = temp_dir("live-setting");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut m = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        m.finished = true;
        m.duration_s = 600.0;
        m.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&m).unwrap();
        std::fs::write(shots.join(format!("Screenshot From {}.png", (start + Duration::seconds(30)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"))), b"x").unwrap();
        let now = Local::now().fixed_offset();
        // on when the recording started, turned off during the call: the stop scan reads "off"
        let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (flag, dir) = (on.clone(), shots.clone());
        let source: SettingsSource = std::sync::Arc::new(move || ScreenshotsConfig { enabled: flag.load(std::sync::atomic::Ordering::SeqCst), dir: dir.clone() });
        on.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(scan_at_stop(&store, source.as_ref(), &m.id, now).unwrap(), None);
        assert!(!store.dir(&m.id).join("screenshots.json").exists(), "no scan with the setting off at Stop");
        // opening the meeting with the setting off reads no folder either
        assert_eq!(refresh(&store, &source(), &m.id, now).unwrap(), None);
        assert!(!store.dir(&m.id).join("screenshots.json").exists());
        // nor does the Settings status line
        assert_eq!(settings_status(&source()), None);
        // turned back on: the next read sees it
        on.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(scan_at_stop(&store, source.as_ref(), &m.id, now).unwrap().unwrap().items.len(), 1);
        assert_eq!(settings_status(&source()).map(|s| s.count), Some(1));
        // on when the scan started, turned off while it waited for the list lock: no folder read
        std::fs::write(shots.join(format!("Screenshot From {}.png", (start + Duration::seconds(90)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"))), b"y").unwrap();
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (count, dir) = (reads.clone(), shots.clone());
        let flips: SettingsSource = std::sync::Arc::new(move || ScreenshotsConfig { enabled: count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0, dir: dir.clone() });
        let (list, status) = refresh_live(&store, flips.as_ref(), &m.id, now).unwrap();
        assert_eq!((list.unwrap().items.len(), status), (1, ScanStatus::Off), "read again under the lock: the new picture isn't added");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rescan_drops_unchosen_pictures_a_recording_meeting_claimed() {
        let root = temp_dir("rescan-live");
        let shots = root.join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        let store = Store::new(root.join("meetings")).unwrap();
        let start = (Local::now().fixed_offset() - Duration::hours(1)).with_nanosecond(0).unwrap();
        let mut a = store.create(&crate::StartInfo { started_at: Some(start.to_rfc3339()), ..Default::default() }).unwrap();
        a.finished = true;
        a.duration_s = 600.0;
        a.ended_at = Some((start + Duration::seconds(600)).to_rfc3339());
        store.save_meta(&a).unwrap();
        let name = |secs: i64| format!("Screenshot From {}.png", (start + Duration::seconds(secs)).with_timezone(&Local).format("%Y-%m-%d %H-%M-%S"));
        for secs in [620, 660, 700] {
            std::fs::write(shots.join(name(secs)), b"x").unwrap(); // A's after-margin: +20 s, +60 s, +100 s
        }
        let cfg = ScreenshotsConfig { enabled: true, dir: shots.clone() };
        let now = Local::now().fixed_offset();
        let ats = |l: &ShotList| l.items.iter().map(|i| (i.taken_at.clone(), i.choice)).collect::<Vec<_>>();
        let at = |secs: i64| (start + Duration::seconds(secs)).with_timezone(&Local).fixed_offset().to_rfc3339();

        // A is opened before the next call starts: all three are A's for now; one gets a choice
        assert_eq!(refresh(&store, &cfg, &a.id, now).unwrap().unwrap().items.len(), 3);
        store.update_screenshots(&a.id, |l| l.map(|mut l| { l.items[2].choice = Some(Choice::LeaveOut); l })).unwrap();

        // B starts at A's end + 90 s and is still recording when A is opened again
        let (b, recording) = store.create_recording(&crate::StartInfo { started_at: Some(at(690)), ..Default::default() }).unwrap();
        assert!(store.recording_now(&b));
        let list = refresh(&store, &cfg, &a.id, now).unwrap().unwrap();
        assert_eq!(ats(&list), vec![(at(620), None)], "+60 s (nearer B) and +100 s (B's core) left A, the chosen one with its choice (D13)");

        // B stops: its scan takes the two it claims; A's next scan doesn't take +60 s back
        store.update_meta(&b.id, |m| { m.finished = true; m.duration_s = 300.0; m.ended_at = Some(at(990)); }).unwrap();
        drop(recording);
        assert!(!store.recording_now(&store.meta(&b.id).unwrap()));
        let bl = refresh(&store, &cfg, &b.id, now).unwrap().unwrap();
        assert_eq!(bl.items.iter().map(|i| i.taken_at.clone()).collect::<Vec<_>>(), vec![at(660), at(700)]);
        assert_eq!(ats(&refresh(&store, &cfg, &a.id, now).unwrap().unwrap()), vec![(at(620), None)]);
        assert!(bl.items.iter().all(|i| i.choice.is_none()), "B gets them unreviewed");

        // a different folder: A's items from the old one are kept, not dropped as "no longer matched"
        let other = root.join("Other");
        std::fs::create_dir_all(&other).unwrap();
        let moved = ScreenshotsConfig { enabled: true, dir: other };
        assert_eq!(refresh(&store, &moved, &a.id, now).unwrap().unwrap().items.len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }
}
