//! Export a meeting to a folder (spec 023): `<dest>/<YYYY-MM-DD Title>/` with the transcript
//! (Markdown and/or SRT), the notes, the tasks, the audio and the kept screenshots (spec 027),
//! plus an optional zip next to it.
//!
//! The renderers are pure functions of a loaded [`Meeting`] and the transcription language
//! (decision 1): the files are written in the language the meeting was transcribed in.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use chrono::{Datelike, Timelike};
use serde::{Deserialize, Serialize};

use crate::config::{collapse_home, Config};
use crate::grounding::Action;
use crate::model::{Meeting, MeetingMeta, Pause, Segment, SummaryKind, Word};
use crate::screenshots::{self, Place};
use crate::store::Store;
use crate::speakers::display_name;
use crate::whisper::approx_words;

/// A cue longer than this many characters (two subtitle lines) is split (decision 7).
const CUE_CHARS: usize = 84;
/// A cue longer than this many seconds is split (decision 7).
const CUE_SECONDS: f64 = 7.0;
/// One subtitle line.
const LINE_CHARS: usize = 42;
/// Longest title part of a folder name, in bytes.
const TITLE_BYTES: usize = 200;

// ------------------------------------------------------------------ names

/// `YYYY-MM-DD Title`: the date in the meeting's own offset, the title made safe for a file name.
pub fn folder_name(meta: &MeetingMeta) -> String {
    let date = chrono::DateTime::parse_from_rfc3339(&meta.started_at)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| meta.started_at.chars().take(10).collect());
    let title = safe_name(&meta.title, TITLE_BYTES);
    format!("{date} {}", if title.is_empty() { "Meeting" } else { &title })
}

/// A file-name-safe version of `s`: `/ \ : * ? " < > |` become `-`, control characters become
/// spaces, leading/trailing dots and spaces go, accents stay. Capped at `max_bytes` on a character
/// boundary. May be empty.
pub fn safe_name(s: &str, max_bytes: usize) -> String {
    let replaced: String = s
        .chars()
        .map(|c| if r#"/\:*?"<>|"#.contains(c) { '-' } else if c.is_control() { ' ' } else { c })
        .collect();
    let trim = |t: &str| t.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    let trimmed = trim(&replaced);
    let mut end = 0;
    for (i, c) in trimmed.char_indices() {
        if i + c.len_utf8() > max_bytes {
            break;
        }
        end = i + c.len_utf8();
    }
    trim(&trimmed[..end])
}

// ------------------------------------------------------------------ shared pieces

/// `mm:ss` under an hour, `h:mm:ss` from there on (decision 6).
pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s < 3600 {
        format!("{:02}:{:02}", s / 60, s % 60)
    } else {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    }
}

/// A YAML double-quoted string (JSON strings are valid YAML).
fn quoted(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// YAML front matter (decision 5) and the `# Title` heading every `.md` file starts with.
pub fn front_matter(meta: &MeetingMeta, model: Option<&str>) -> String {
    let list = |v: &[String]| format!("[{}]", v.iter().map(|s| quoted(s)).collect::<Vec<_>>().join(", "));
    let date = chrono::DateTime::parse_from_rfc3339(&meta.started_at)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
        .unwrap_or_else(|_| meta.started_at.clone());
    let mut out = format!(
        "---\ntitle: {}\ndate: {date}\nduration: {}\nattendees: {}\nlabels: {}\n",
        quoted(&meta.title),
        quoted(&clock(meta.duration_s)),
        list(&meta.attendees),
        list(&meta.labels),
    );
    if let Some(model) = model {
        out.push_str(&format!("model: {}\n", quoted(model)));
    }
    out.push_str(&format!("---\n\n# {}\n\n", meta.title.trim()));
    out
}

fn refs(times: &[f64]) -> String {
    times.iter().map(|t| format!(" [{}]", clock(*t))).collect()
}

/// `text — owner · due [time]`, the owner and due date only when known.
fn action_line(a: &Action) -> String {
    let who = [a.owner.as_deref(), a.due.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    format!("{}{}{}", a.text, if who.is_empty() { String::new() } else { format!(" — {who}") }, refs(&a.refs))
}

// ------------------------------------------------------------------ transcript.md

fn pause_line(p: &Pause, pt: bool) -> String {
    let parse = |s: &str| chrono::DateTime::parse_from_rfc3339(s).ok();
    let secs = match (parse(&p.from), p.to.as_deref().and_then(parse)) {
        (Some(a), Some(b)) => Some((b - a).num_seconds().max(0)),
        _ => None,
    };
    match (secs, pt) {
        (Some(s), true) => format!("— pausa de {} min —\n\n", ((s as f64) / 60.0).round().max(1.0)),
        (Some(s), false) => format!("— paused {} min —\n\n", ((s as f64) / 60.0).round().max(1.0)),
        (None, true) => "— pausa —\n\n".into(),
        (None, false) => "— paused —\n\n".into(),
    }
}

/// One `**[time] Speaker:** text` line per segment, with a line for each recording pause.
pub fn transcript_md(m: &Meeting, language: &str) -> String {
    transcript_md_with_shots(m, language, &[])
}

/// A kept screenshot as exported (spec 027): its place on the timeline and its file name in
/// `screenshots/`.
#[derive(Clone, Debug, PartialEq)]
pub struct ShotFile {
    pub at_s: f64,
    pub place: Place,
    pub name: String,
}

fn shot_line(s: &ShotFile) -> String {
    let path = format!("screenshots/{}", s.name);
    // a name with a space (the `(2)` suffix) needs the <…> form of a Markdown link
    if path.contains(' ') { format!("![](<{path}>)\n\n") } else { format!("![]({path})\n\n") }
}

/// [`transcript_md`] with an image link for each screenshot at its inline position: before the
/// first line at or after its time, "just before" ones at the top and "just after" ones at the end.
/// `shots` come in time order, as in `screenshots.json`.
pub fn transcript_md_with_shots(m: &Meeting, language: &str, shots: &[ShotFile]) -> String {
    let pt = language == "pt";
    let mut out = front_matter(&m.meta, None);
    let mut used = vec![false; shots.len()];
    for (i, s) in shots.iter().enumerate().filter(|(_, s)| s.place == Place::Before) {
        out.push_str(&shot_line(s));
        used[i] = true;
    }
    let mut prev = f64::NEG_INFINITY;
    for seg in &m.segments {
        for p in m.meta.pauses.iter().filter(|p| p.at_s > prev && p.at_s <= seg.start) {
            out.push_str(&pause_line(p, pt));
        }
        for (i, s) in shots.iter().enumerate() {
            if !used[i] && s.place == Place::During && s.at_s <= seg.start {
                out.push_str(&shot_line(s));
                used[i] = true;
            }
        }
        out.push_str(&format!("**[{}] {}:** {}\n\n", clock(seg.start), display_name(seg, &m.speakers, language), seg.text.trim()));
        prev = seg.start;
    }
    for p in m.meta.pauses.iter().filter(|p| p.at_s > prev) {
        out.push_str(&pause_line(p, pt));
    }
    // past the last line, then "just after"
    for after in [false, true] {
        for (i, s) in shots.iter().enumerate() {
            if !used[i] && (s.place == Place::After) == after {
                out.push_str(&shot_line(s));
            }
        }
    }
    format!("{}\n", out.trim_end())
}

/// File names for exported screenshots (D11): `mm-ss.<ext>` by meeting time (`h-mm-ss` past an
/// hour), `before.<ext>` / `after.<ext>` for the margins, with ` (2)`, ` (3)`… on a collision.
pub fn shot_names(shots: &[(f64, Place, &str)]) -> Vec<String> {
    let mut taken = std::collections::HashSet::new();
    shots
        .iter()
        .map(|(at_s, place, ext)| {
            let base = match place {
                Place::Before => "before".to_string(),
                Place::After => "after".to_string(),
                Place::During => clock(*at_s).replace(':', "-"),
            };
            let ext = ext.to_lowercase();
            let mut name = format!("{base}.{ext}");
            let mut n = 1;
            while !taken.insert(name.clone()) {
                n += 1;
                name = format!("{base} ({n}).{ext}");
            }
            name
        })
        .collect()
}

// ------------------------------------------------------------------ transcript.srt

/// `HH:MM:SS,mmm`.
pub fn srt_time(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn words_text(words: &[&Word]) -> String {
    words.iter().map(|w| w.text.as_str()).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A segment as one or more `(start, end, text)` cues, split at its word timings when it is longer
/// than two subtitle lines or `CUE_SECONDS`. A segment without word timings is only split by
/// length (its words get times spread by character count): splitting it by duration would put
/// words at made-up times.
fn cues(seg: &Segment) -> Vec<(f64, f64, String)> {
    let text = seg.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let timed = !seg.words.is_empty();
    if text.chars().count() <= CUE_CHARS && (!timed || seg.end - seg.start <= CUE_SECONDS) {
        return vec![(seg.start, seg.end, text)];
    }
    let words = if seg.words.is_empty() { approx_words(seg.start, seg.end, &text) } else { seg.words.clone() };
    let mut out = Vec::new();
    let mut cur: Vec<&Word> = Vec::new();
    for w in &words {
        if let Some(first) = cur.first() {
            let mut next = cur.clone();
            next.push(w);
            if words_text(&next).chars().count() > CUE_CHARS || (timed && w.end - first.start > CUE_SECONDS) {
                out.push((first.start, cur[cur.len() - 1].end, words_text(&cur)));
                cur.clear();
            }
        }
        cur.push(w);
    }
    if let Some(first) = cur.first() {
        out.push((first.start, cur[cur.len() - 1].end, words_text(&cur)));
    }
    if out.is_empty() {
        out.push((seg.start, seg.end, text));
    }
    out
}

/// Break a cue into two lines at the space nearest the middle when it is longer than one line.
fn two_lines(text: &str) -> String {
    if text.chars().count() <= LINE_CHARS {
        return text.to_string();
    }
    let mid = text.len() / 2;
    match text.char_indices().filter(|(_, c)| *c == ' ').min_by_key(|(i, _)| i.abs_diff(mid)) {
        Some((i, _)) => format!("{}\n{}", &text[..i], &text[i + 1..]),
        None => text.to_string(),
    }
}

/// Numbered SRT cues, each starting with `Speaker: `. Overlapping You/Call cues are kept as they
/// are (decision 7).
pub fn transcript_srt(m: &Meeting, language: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    for seg in &m.segments {
        let who = display_name(seg, &m.speakers, language);
        for (start, end, text) in cues(seg) {
            n += 1;
            out.push_str(&format!("{n}\n{} --> {}\n{}\n\n", srt_time(start), srt_time(end.max(start)), two_lines(&format!("{who}: {text}"))));
        }
    }
    out
}

// ------------------------------------------------------------------ notes.md and tasks.md

/// Where notes.md comes from (decision 2).
#[derive(serde::Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotesSource {
    /// The checked notes (`notes.json`).
    Checked,
    /// The latest final summary's text.
    Summary,
}

pub fn notes_source(m: &Meeting) -> Option<NotesSource> {
    if m.notes.is_some() {
        Some(NotesSource::Checked)
    } else if m.summaries.iter().any(|s| s.kind == SummaryKind::Final) {
        Some(NotesSource::Summary)
    } else {
        None
    }
}

/// The checked notes with their times, ending with the items that couldn't be verified; or the
/// latest final summary when there are no checked notes. `None` when there is neither. Partial
/// summaries are never exported.
pub fn notes_md(m: &Meeting, language: &str) -> Option<String> {
    let pt = language == "pt";
    let Some(n) = &m.notes else {
        let s = m.summaries.iter().rfind(|s| s.kind == SummaryKind::Final)?;
        return Some(format!("{}{}\n", front_matter(&m.meta, Some(&s.model)), s.text.trim()));
    };
    let mut out = front_matter(&m.meta, Some(&n.model));
    let mut section = |title: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            out.push_str(&format!("## {title}\n\n{}\n\n", lines.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")));
        }
    };
    section(if pt { "Resumo" } else { "Summary" }, n.summary.iter().map(|i| format!("{}{}", i.text, refs(&i.refs))).collect());
    section(if pt { "Decisões" } else { "Decisions" }, n.decisions.iter().map(|i| format!("{}{}", i.text, refs(&i.refs))).collect());
    section(if pt { "Próximos passos" } else { "Next steps" }, n.action_items.iter().map(action_line).collect());
    section(
        if pt { "Não verificado" } else { "Couldn't verify" },
        n.flagged.iter().map(|f| format!("{} — {}{}", f.text, f.reason, refs(&f.refs))).collect(),
    );
    Some(format!("{}\n", out.trim_end()))
}

/// Next steps as an unchecked checklist, without transcript quotes (decision 4). `None` when the
/// meeting has no tasks.
pub fn tasks_md(m: &Meeting) -> Option<String> {
    let items = &m.notes.as_ref()?.action_items;
    if items.is_empty() {
        return None;
    }
    let lines: Vec<String> = items.iter().map(|a| format!("- [ ] {}", action_line(a))).collect();
    Some(format!("{}{}\n", front_matter(&m.meta, None), lines.join("\n")))
}

// ------------------------------------------------------------------ the export run

/// Which transcript files to write.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptFormat {
    Markdown,
    Srt,
    Both,
}

/// What to export and where. `dest` is the folder the meeting's folder is created in.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ExportOptions {
    pub transcript: Option<TranscriptFormat>,
    pub notes: bool,
    pub tasks: bool,
    pub audio: bool,
    /// The kept screenshots (spec 027); older callers leave it out.
    #[serde(default)]
    pub screenshots: bool,
    pub zip: bool,
    pub dest: PathBuf,
}

/// The part of the meeting a file comes from.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FilePart {
    TranscriptMd,
    TranscriptSrt,
    Notes,
    Tasks,
    Audio,
    Screenshot,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct PlannedFile {
    pub part: FilePart,
    /// Relative to the meeting's folder, `/`-separated (`audio/mic.wav`).
    pub path: String,
    pub bytes: u64,
}

/// What this meeting can export, whatever was picked: the dialog greys out the rest with the reason.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Parts {
    pub transcript_lines: usize,
    /// `None`: no checked notes and no final summary ("No summary for this meeting").
    pub notes: Option<NotesSource>,
    pub tasks: usize,
    /// Audio tracks on disk (0 when deleted, spec 011, or never kept).
    pub audio_tracks: usize,
    pub audio_deleted_at: Option<String>,
    pub imported: bool,
    /// Kept screenshots whose file still exists (spec 027); 0 disables the part.
    pub screenshots_kept: usize,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ExportPlan {
    pub dest: PathBuf,
    /// `dest` with `~` for the home folder.
    pub dest_display: String,
    /// The meeting's folder name, with the `(2)` suffix when that name is taken.
    pub folder_name: String,
    pub folder: PathBuf,
    pub zip: Option<PathBuf>,
    /// The files the options pick, with their sizes.
    pub files: Vec<PlannedFile>,
    pub parts: Parts,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExportStep {
    Writing,
    Copying,
    Zipping,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ExportProgress {
    pub step: ExportStep,
    /// The file being written (relative), or the zip's name.
    pub file: String,
    /// Bytes written so far and in all (the zip counts its files again).
    pub done: u64,
    pub total: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ExportDone {
    pub folder: PathBuf,
    pub zip: Option<PathBuf>,
    pub files: usize,
    pub bytes: u64,
    /// Kept screenshots not exported because their bytes changed since review, or they no longer
    /// resolve inside their folder (spec 027 D16).
    pub skipped_screenshots: usize,
    /// Why no screenshot was exported at all: ownership couldn't be established (spec 027 D13).
    /// The other parts were written.
    pub screenshots_unconfirmed: Option<String>,
}

/// The export was cancelled (decision 15); everything it wrote is gone.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("export cancelled")
    }
}

impl std::error::Error for Cancelled {}

pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some()
}

enum Source {
    Text(String),
    File(PathBuf),
    /// A screenshot's verified bytes (spec 027 D16): written as read, never re-read from disk.
    Bytes(Vec<u8>),
}

struct Entry {
    file: PlannedFile,
    source: Source,
}

/// What the meeting can export, and the entries the options pick, rendered from one snapshot.
/// With `verify` (a real export, not the dialog's plan), each kept screenshot is read once and
/// checked against its fingerprint (spec 027 D16); refused ones are left out, links included, and
/// counted in the third value. `eligible`, for a real export, is the list the export decided on
/// under the meeting's lock (D13); without it (the dialog's plan) the saved kept list is shown.
fn entries(store: &Store, m: &Meeting, language: &str, opts: &ExportOptions, verify: bool, eligible: Option<Vec<screenshots::Item>>) -> Result<(Vec<Entry>, Parts, usize)> {
    let tracks = store.audio_tracks(&m.meta.id)?;
    let imported = m.meta.imported_from.is_some();
    let mut audio: Vec<(String, PathBuf)> = Vec::new();
    if m.meta.audio_deleted_at.is_none() {
        // Imports keep their single track under the original file name (decision 14).
        let stem = m.meta.imported_from.as_deref().and_then(|f| Path::new(f).file_stem()).map(|s| safe_name(&s.to_string_lossy(), TITLE_BYTES)).filter(|s| !s.is_empty());
        if let Some(p) = tracks.mic {
            audio.push(("audio/mic.wav".into(), p));
        }
        if let Some(p) = tracks.call {
            audio.push((format!("audio/{}.wav", if imported { stem.as_deref().unwrap_or("call") } else { "call" }), p));
        }
    }
    // Spec 027: the kept screenshots, named by their meeting time. Only fingerprinted ones can be
    // exported; a real export also verifies their bytes now (D16).
    let mut skipped = 0;
    let listed = match eligible {
        Some(items) => items,
        None => store.screenshots(&m.meta.id).map(|l| screenshots::kept(&l).cloned().collect::<Vec<_>>()).unwrap_or_default(),
    };
    let kept: Vec<(screenshots::Item, PathBuf, Option<Vec<u8>>)> = listed
        .into_iter()
        .filter(|i| i.fingerprint.is_some())
        .filter_map(|i| {
            let f = screenshots::file_of(&i);
            if !(verify && opts.screenshots) {
                return Some((i, f, None));
            }
            match screenshots::read_verified(&i) {
                Ok(bytes) => Some((i, f, Some(bytes))),
                Err(_) => {
                    skipped += 1;
                    None
                }
            }
        })
        .collect();
    let exts: Vec<String> = kept.iter().map(|(_, f, _)| f.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default()).collect();
    let names = shot_names(&kept.iter().zip(&exts).map(|((i, _, _), e)| (i.at_s, i.place, e.as_str())).collect::<Vec<_>>());
    let shot_files: Vec<ShotFile> = kept.iter().zip(&names).map(|((i, _, _), name)| ShotFile { at_s: i.at_s, place: i.place, name: name.clone() }).collect();
    let notes = notes_md(m, language);
    let tasks = tasks_md(m);
    let parts = Parts {
        transcript_lines: m.segments.len(),
        notes: notes_source(m),
        tasks: m.notes.as_ref().map_or(0, |n| n.action_items.len()),
        audio_tracks: audio.len(),
        audio_deleted_at: m.meta.audio_deleted_at.clone(),
        imported,
        screenshots_kept: kept.len(),
    };
    let text = |part, path: &str, s: String| Entry { file: PlannedFile { part, path: path.into(), bytes: s.len() as u64 }, source: Source::Text(s) };
    let mut out = Vec::new();
    if matches!(opts.transcript, Some(TranscriptFormat::Markdown | TranscriptFormat::Both)) {
        // image links only when the pictures go along
        let links = if opts.screenshots { shot_files.as_slice() } else { &[] };
        out.push(text(FilePart::TranscriptMd, "transcript.md", transcript_md_with_shots(m, language, links)));
    }
    if matches!(opts.transcript, Some(TranscriptFormat::Srt | TranscriptFormat::Both)) {
        out.push(text(FilePart::TranscriptSrt, "transcript.srt", transcript_srt(m, language)));
    }
    if opts.notes {
        if let Some(s) = notes {
            out.push(text(FilePart::Notes, "notes.md", s));
        }
    }
    if opts.tasks {
        if let Some(s) = tasks {
            out.push(text(FilePart::Tasks, "tasks.md", s));
        }
    }
    if opts.audio {
        let has_audio = !audio.is_empty();
        for (path, src) in audio {
            let bytes = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
            out.push(Entry { file: PlannedFile { part: FilePart::Audio, path, bytes }, source: Source::File(src) });
        }
        // Spec 021: the time map goes with the audio. The WAVs are untouched, so where samples
        // were lost a WAV position differs from the transcript's meeting time; the README says so.
        let timing = store.dir(&m.meta.id).join(crate::timing::FILE);
        if has_audio && timing.is_file() {
            let bytes = std::fs::metadata(&timing).map(|m| m.len()).unwrap_or(0);
            out.push(Entry { file: PlannedFile { part: FilePart::Audio, path: "audio/timing.json".into(), bytes }, source: Source::File(timing) });
            out.push(text(FilePart::Audio, "audio/README.txt", AUDIO_README.into()));
        }
    }
    if opts.screenshots {
        for ((item, _, verified), name) in kept.into_iter().zip(names) {
            let path = format!("screenshots/{name}");
            out.push(match verified {
                Some(b) => Entry { file: PlannedFile { part: FilePart::Screenshot, path, bytes: b.len() as u64 }, source: Source::Bytes(b) },
                // the plan only: the recorded size
                None => Entry { file: PlannedFile { part: FilePart::Screenshot, path, bytes: item.fingerprint.map_or(0, |f| f.size) }, source: Source::Text(String::new()) },
            });
        }
    }
    Ok((out, parts, skipped))
}

/// Next to exported audio that has a `timing.json` (spec 021).
const AUDIO_README: &str = "The transcript's times are meeting time. timing.json maps each WAV's positions to meeting time: where a track lost samples or the recording was paused, a position in the WAV differs from the transcript's time.\n";

fn name_taken(dest: &Path, name: &str) -> bool {
    dest.join(name).exists() || dest.join(format!("{name}.zip")).exists()
}

/// `base`, or `base (2)`, `(3)`… when a folder or zip of that name already exists in `dest`
/// (decision 10).
pub fn unique_name(dest: &Path, base: &str) -> String {
    let mut name = base.to_string();
    let mut n = 1;
    while name_taken(dest, &name) {
        n += 1;
        name = format!("{base} ({n})");
    }
    name
}

/// What an export with these options would write, without writing anything.
pub fn plan(store: &Store, cfg: &Config, id: &str, opts: &ExportOptions) -> Result<ExportPlan> {
    let m = store.load(id)?;
    let (entries, parts, _) = entries(store, &m, &cfg.language, opts, false, None)?;
    let folder_name = unique_name(&opts.dest, &folder_name(&m.meta));
    Ok(ExportPlan {
        dest: opts.dest.clone(),
        dest_display: collapse_home(&opts.dest),
        folder: opts.dest.join(&folder_name),
        zip: opts.zip.then(|| opts.dest.join(format!("{folder_name}.zip"))),
        folder_name,
        files: entries.into_iter().map(|e| e.file).collect(),
        parts,
    })
}

/// Removes what an unfinished export wrote, unless disarmed.
struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(p);
            } else if p.exists() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

const CHUNK: usize = 1 << 20;

/// Copy in 1 MB chunks, checking `cancel` between them.
fn copy(from: &mut impl Read, to: &mut impl Write, cancel: &AtomicBool, mut on_chunk: impl FnMut(u64)) -> Result<u64> {
    let mut buf = vec![0u8; CHUNK];
    let mut total = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok(total);
        }
        to.write_all(&buf[..n])?;
        total += n as u64;
        on_chunk(n as u64);
    }
}

/// Export a meeting: render from one snapshot, open the audio files before writing anything, write
/// into a hidden temp folder in `dest`, zip from it when asked, then rename both into place. On
/// error or cancel, the temp folder and the partial zip are removed.
///
/// `settings` is where the screenshot setting is read **at the moment of the re-scan** (spec 027
/// D5): the app's live config, or the config file for the CLI, never `cfg`'s copy. A re-scan that
/// waits for the meeting's lock reads it again under the lock, so matching turned off meanwhile
/// means no folder is read.
pub fn run(store: &Store, cfg: &Config, settings: &dyn Fn() -> crate::config::ScreenshotsConfig, id: &str, opts: &ExportOptions, progress: &dyn Fn(ExportProgress), cancel: &AtomicBool) -> Result<ExportDone> {
    // Spec 027 D13 "Export eligibility": decided under the meeting's lock before anything is
    // written. With matching on (read then) a complete re-scan runs first; either way only kept
    // pictures the arbiter gives to this meeting now are eligible, and when ownership can't be
    // established only the screenshots part is skipped (no files, no links), with the reason.
    let (eligible, unconfirmed) = match opts.screenshots.then(|| screenshots::export_eligible(store, settings, id, chrono::Local::now().fixed_offset())).transpose()? {
        None => (None, None),
        Some(screenshots::Eligible::Items(items)) => (Some(items), None),
        Some(screenshots::Eligible::Unconfirmed(why)) => (Some(Vec::new()), Some(why)),
    };
    let m = store.load(id)?;
    let (entries, parts, skipped_screenshots) = entries(store, &m, &cfg.language, opts, true, eligible)?;
    if let Some(why) = &unconfirmed {
        anyhow::ensure!(!entries.is_empty(), "screenshots not exported: {why}");
    }
    let shots_ok = unconfirmed.is_some();
    anyhow::ensure!(!opts.screenshots || shots_ok || parts.screenshots_kept > 0 || skipped_screenshots == 0, "the kept screenshots changed since review — open the meeting to review them again");
    anyhow::ensure!(!opts.notes || parts.notes.is_some(), "this meeting has no summary or checked notes");
    anyhow::ensure!(!opts.tasks || parts.tasks > 0, "this meeting has no tasks");
    anyhow::ensure!(!opts.audio || parts.audio_tracks > 0, "this meeting's audio isn't kept");
    anyhow::ensure!(!opts.screenshots || shots_ok || parts.screenshots_kept > 0, "this meeting has no screenshots kept");
    anyhow::ensure!(!entries.is_empty(), "nothing to export: pick at least one part");
    // Opened first: deleting the audio (spec 011) during the export can't break the copy.
    // (A screenshot deleted meanwhile fails the export here, before anything is written.)
    let mut handles = Vec::new();
    for e in &entries {
        handles.push(match &e.source {
            Source::File(p) => Some(File::open(p).with_context(|| format!("opening {}", p.display()))?),
            Source::Text(_) | Source::Bytes(_) => None,
        });
    }
    std::fs::create_dir_all(&opts.dest).with_context(|| format!("creating {}", opts.dest.display()))?;
    let base = folder_name(&m.meta);
    let name = unique_name(&opts.dest, &base);
    let tmp = opts.dest.join(format!(".{name}.fofoca-export-{}", std::process::id()));
    let part = opts.dest.join(format!("{name}.zip.part"));
    let mut cleanup = Cleanup(vec![tmp.clone(), part.clone()]);
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir_all(&tmp)?;

    let files: u64 = entries.iter().map(|e| e.file.bytes).sum();
    let total = if opts.zip { files * 2 } else { files };
    let done = std::cell::Cell::new(0u64);
    let report = |step, file: &str| progress(ExportProgress { step, file: file.into(), done: done.get(), total });
    for (e, handle) in entries.iter().zip(handles.iter_mut()) {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let path = tmp.join(&e.file.path);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        match (&e.source, handle) {
            (Source::Text(s), _) => {
                report(ExportStep::Writing, &e.file.path);
                std::fs::write(&path, s).with_context(|| format!("writing {}", path.display()))?;
                done.set(done.get() + e.file.bytes);
            }
            (Source::File(_), Some(f)) => {
                report(ExportStep::Copying, &e.file.path);
                let mut out = BufWriter::new(File::create(&path).with_context(|| format!("writing {}", path.display()))?);
                let mut since = 0;
                copy(f, &mut out, cancel, |n| {
                    done.set(done.get() + n);
                    since += n;
                    if since >= 4 * CHUNK as u64 {
                        since = 0;
                        report(ExportStep::Copying, &e.file.path);
                    }
                })?;
                out.flush()?;
            }
            (Source::Bytes(b), _) => {
                report(ExportStep::Copying, &e.file.path);
                std::fs::write(&path, b).with_context(|| format!("writing {}", path.display()))?;
                done.set(done.get() + e.file.bytes);
            }
            (Source::File(_), None) => unreachable!("file handles are opened above"),
        }
    }

    if opts.zip {
        let zip_name = format!("{name}.zip");
        report(ExportStep::Zipping, &zip_name);
        let mut zip = zip::ZipWriter::new(BufWriter::new(File::create(&part)?));
        let now = chrono::Local::now().naive_local();
        let stamp = zip::DateTime::from_date_and_time(now.year() as u16, now.month() as u8, now.day() as u8, now.hour() as u8, now.minute() as u8, now.second() as u8).unwrap_or_default();
        let mut since = 0;
        for e in &entries {
            // WAV doesn't deflate much and pictures are compressed already
            let method = if matches!(e.file.part, FilePart::Audio | FilePart::Screenshot) { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
            let options = zip::write::SimpleFileOptions::default().compression_method(method).last_modified_time(stamp).large_file(e.file.bytes >= u32::MAX as u64);
            zip.start_file(format!("{name}/{}", e.file.path), options)?;
            copy(&mut File::open(tmp.join(&e.file.path))?, &mut zip, cancel, |n| {
                done.set(done.get() + n);
                since += n;
                if since >= 4 * CHUNK as u64 {
                    since = 0;
                    report(ExportStep::Zipping, &zip_name);
                }
            })?;
        }
        zip.finish()?.flush()?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }

    // Something may have taken the name meanwhile: pick again, the zip follows.
    let name = if name_taken(&opts.dest, &name) { unique_name(&opts.dest, &base) } else { name };
    let folder = opts.dest.join(&name);
    std::fs::rename(&tmp, &folder).with_context(|| format!("moving the export to {}", folder.display()))?;
    let zip = if opts.zip {
        let z = opts.dest.join(format!("{name}.zip"));
        std::fs::rename(&part, &z)?;
        Some(z)
    } else {
        None
    };
    cleanup.0.clear();
    Ok(ExportDone { folder, zip, files: entries.len(), bytes: files, skipped_screenshots, screenshots_unconfirmed: unconfirmed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grounding::{Flagged, Item, Notes};
    use crate::model::{SpeakerInfo, Summary, Track};
    use std::collections::BTreeMap;

    fn meta(title: &str) -> MeetingMeta {
        MeetingMeta {
            id: "2026-11-20-141500".into(),
            title: title.into(),
            started_at: "2026-11-20T14:15:00-03:00".into(),
            duration_s: 664.0,
            transcript_source: None,
            ended_at: None,
            finished: true,
            attendees: vec!["Ana Souza".into(), "Bruno Reis".into()],
            labels: vec!["trabalho".into()],
            calendar_uid: None,
            pauses: vec![],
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

    fn seg(start: f64, end: f64, text: &str, track: Track, speaker: Option<&str>) -> Segment {
        Segment { start, end, text: text.into(), track, words: vec![], speaker: speaker.map(str::to_string) }
    }

    fn meeting(segments: Vec<Segment>) -> Meeting {
        let mut speakers = BTreeMap::new();
        speakers.insert("s1".to_string(), SpeakerInfo { name: Some("Ana".into()) });
        speakers.insert("s2".to_string(), SpeakerInfo::default());
        Meeting { meta: meta("Planejamento do lançamento"), segments, summaries: vec![], speakers, notes: None }
    }

    fn notes() -> Notes {
        Notes {
            summary: vec![Item { text: "O teste começa na segunda".into(), refs: vec![62.0] }],
            decisions: vec![Item { text: "Lançamento em 4 de dezembro".into(), refs: vec![134.0, 140.0] }],
            action_items: vec![
                Action { text: "Enviar o convite".into(), owner: Some("Ana".into()), due: Some("2026-11-27".into()), refs: vec![185.0] },
                Action { text: "Revisar os preços".into(), owner: None, due: None, refs: vec![358.0] },
            ],
            flagged: vec![Flagged { section: "summary".into(), text: "Custa R$ 30 mil".into(), reason: "30 isn't said in the cited lines".into(), refs: vec![300.0] }],
            model: "Qwen3.5-2B-Q4_K_M".into(),
            gen_tokens_per_s: 17.0,
        }
    }

    const HEAD: &str = "---\ntitle: \"Planejamento do lançamento\"\ndate: 2026-11-20T14:15:00-03:00\nduration: \"11:04\"\nattendees: [\"Ana Souza\", \"Bruno Reis\"]\nlabels: [\"trabalho\"]\n";

    #[test]
    fn folder_names_are_safe() {
        let name = |t: &str| folder_name(&meta(t));
        assert_eq!(name("Meeting 20/11 14:02"), "2026-11-20 Meeting 20-11 14-02");
        assert_eq!(name("1:1 Fernanda"), "2026-11-20 1-1 Fernanda");
        assert_eq!(name("Revisão — orçamento"), "2026-11-20 Revisão — orçamento");
        assert_eq!(name("  ...  "), "2026-11-20 Meeting");
        assert_eq!(name(""), "2026-11-20 Meeting");
        assert_eq!(name("a\tb\n"), "2026-11-20 a b");
        assert_eq!(name("..hidden.."), "2026-11-20 hidden");
        // 300 bytes of two-byte characters: capped at 200 bytes without splitting one
        let long = name(&"ç".repeat(150));
        assert_eq!(long, format!("2026-11-20 {}", "ç".repeat(100)));
        let odd = safe_name(&format!("a{}", "ç".repeat(150)), 200);
        assert_eq!(odd.len(), 199, "the 101st ç would cross 200 bytes");
        // the date is the meeting's own, not UTC's
        let mut late = meta("x");
        late.started_at = "2026-11-20T23:30:00-03:00".into();
        assert_eq!(folder_name(&late), "2026-11-20 x");
    }

    #[test]
    fn clocks() {
        assert_eq!(clock(65.4), "01:05");
        assert_eq!(clock(3599.0), "59:59");
        assert_eq!(clock(3600.0), "1:00:00");
        assert_eq!(clock(4510.0), "1:15:10");
        assert_eq!(srt_time(3725.0456), "01:02:05,046");
        assert_eq!(srt_time(0.0), "00:00:00,000");
    }

    #[test]
    fn transcript_md_in_pt_with_a_pause_and_past_an_hour() {
        let mut m = meeting(vec![
            seg(5.0, 9.0, " Bom dia.", Track::You, Some("you")),
            seg(12.0, 15.0, "Oi!", Track::Call, Some("s1")),
            seg(3700.0, 3705.0, "Fechado.", Track::Call, Some("s2")),
            seg(3710.0, 3712.0, "Até.", Track::Call, None),
        ]);
        m.meta.pauses = vec![Pause { at_s: 20.0, from: "2026-11-20T14:16:00-03:00".into(), to: Some("2026-11-20T14:19:10-03:00".into()) }];
        let want = format!(
            "{HEAD}---\n\n# Planejamento do lançamento\n\n\
             **[00:05] Você:** Bom dia.\n\n\
             **[00:12] Ana:** Oi!\n\n\
             — pausa de 3 min —\n\n\
             **[1:01:40] Pessoa 2:** Fechado.\n\n\
             **[1:01:50] Chamada:** Até.\n"
        );
        assert_eq!(transcript_md(&m, "pt"), want);
        let en = transcript_md(&m, "en");
        assert!(en.contains("**[00:05] You:** Bom dia.") && en.contains("— paused 3 min —") && en.contains("**[1:01:40] Person 2:**") && en.contains("**[1:01:50] Call:**"), "{en}");
    }

    #[test]
    fn a_pause_after_the_last_line_and_one_that_never_resumed() {
        let mut m = meeting(vec![seg(1.0, 2.0, "Oi", Track::You, None)]);
        m.meta.pauses = vec![Pause { at_s: 30.0, from: "2026-11-20T14:16:00-03:00".into(), to: None }];
        assert!(transcript_md(&m, "en").ends_with("**[00:01] You:** Oi\n\n— paused —\n"));
    }

    #[test]
    fn srt_splits_long_segments_at_word_timings_and_numbers_cues() {
        let w = |start: f64, text: &str| Word { start, end: start + 0.9, text: format!(" {text}"), p: 1.0 };
        let mut long = seg(10.0, 22.0, "", Track::Call, Some("s1"));
        long.words = (0..12).map(|i| w(10.0 + i as f64, &format!("palavra{i}"))).collect();
        long.text = long.words.iter().map(|w| w.text.as_str()).collect::<String>().trim().into();
        let m = meeting(vec![seg(1.0, 3.5, "Bom dia.", Track::You, Some("you")), long, seg(11.0, 12.0, "Isso.", Track::You, Some("you"))]);
        let want = "1\n00:00:01,000 --> 00:00:03,500\nYou: Bom dia.\n\n\
                    2\n00:00:10,000 --> 00:00:16,900\nAna: palavra0 palavra1 palavra2\npalavra3 palavra4 palavra5 palavra6\n\n\
                    3\n00:00:17,000 --> 00:00:21,900\nAna: palavra7 palavra8\npalavra9 palavra10 palavra11\n\n\
                    4\n00:00:11,000 --> 00:00:12,000\nYou: Isso.\n\n";
        assert_eq!(transcript_srt(&m, "en"), want);
    }

    #[test]
    fn srt_splits_by_length_without_word_timings() {
        let text = "um dois três quatro cinco seis sete oito nove dez onze doze treze catorze quinze dezesseis";
        let m = meeting(vec![seg(0.0, 6.0, text, Track::You, None)]);
        let srt = transcript_srt(&m, "pt");
        assert!(srt.starts_with("1\n00:00:00,000 --> "), "{srt}");
        assert!(srt.contains("\n2\n"), "over 84 characters: two cues\n{srt}");
        let rejoined: String = srt.lines().filter(|l| l.starts_with("Você: ") || (!l.contains("-->") && !l.is_empty() && l.parse::<u32>().is_err())).collect::<Vec<_>>().join(" ").replace("Você: ", "");
        assert_eq!(rejoined, text, "no word lost");
        // short but long-lasting, without word timings: one cue, no invented split
        let m = meeting(vec![seg(3700.0, 3710.0, "Fechado então.", Track::Call, None)]);
        assert_eq!(transcript_srt(&m, "pt"), "1\n01:01:40,000 --> 01:01:50,000\nChamada: Fechado então.\n\n");
    }

    #[test]
    fn notes_md_renders_checked_notes_with_the_flagged_section() {
        let mut m = meeting(vec![]);
        m.notes = Some(notes());
        let want = format!(
            "{HEAD}model: \"Qwen3.5-2B-Q4_K_M\"\n---\n\n# Planejamento do lançamento\n\n\
             ## Resumo\n\n- O teste começa na segunda [01:02]\n\n\
             ## Decisões\n\n- Lançamento em 4 de dezembro [02:14] [02:20]\n\n\
             ## Próximos passos\n\n- Enviar o convite — Ana · 2026-11-27 [03:05]\n- Revisar os preços [05:58]\n\n\
             ## Não verificado\n\n- Custa R$ 30 mil — 30 isn't said in the cited lines [05:00]\n"
        );
        assert_eq!(notes_md(&m, "pt").unwrap(), want);
        let en = notes_md(&m, "en").unwrap();
        for h in ["## Summary", "## Decisions", "## Next steps", "## Couldn't verify"] {
            assert!(en.contains(h), "{h} in {en}");
        }
        assert_eq!(notes_source(&m), Some(NotesSource::Checked));
    }

    #[test]
    fn notes_md_falls_back_to_the_latest_final_summary_never_a_partial() {
        let mut m = meeting(vec![]);
        let s = |kind, text: &str| Summary { kind, at_s: 0.0, text: text.into(), model: "m".into(), gen_tokens_per_s: 0.0 };
        m.summaries = vec![s(SummaryKind::Partial, "parcial")];
        assert_eq!(notes_md(&m, "pt"), None);
        assert_eq!(notes_source(&m), None);
        m.summaries.push(s(SummaryKind::Final, "primeiro"));
        m.summaries.push(s(SummaryKind::Final, "**Resumo**\nsegundo\n"));
        m.summaries.push(s(SummaryKind::Partial, "outro parcial"));
        let want = format!("{HEAD}model: \"m\"\n---\n\n# Planejamento do lançamento\n\n**Resumo**\nsegundo\n");
        assert_eq!(notes_md(&m, "pt").unwrap(), want);
        assert_eq!(notes_source(&m), Some(NotesSource::Summary));
    }

    #[test]
    fn tasks_md_is_an_unchecked_checklist() {
        let mut m = meeting(vec![]);
        assert_eq!(tasks_md(&m), None);
        m.notes = Some(Notes { action_items: vec![], ..notes() });
        assert_eq!(tasks_md(&m), None, "checked notes without tasks");
        m.notes = Some(notes());
        let want = format!("{HEAD}---\n\n# Planejamento do lançamento\n\n- [ ] Enviar o convite — Ana · 2026-11-27 [03:05]\n- [ ] Revisar os preços [05:58]\n");
        assert_eq!(tasks_md(&m).unwrap(), want);
    }

    // ---------------------------------------------------------------- end to end, in temp dirs

    struct Fixture {
        root: PathBuf,
        store: Store,
        cfg: Config,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let root = std::env::temp_dir().join(format!("fofoca-export-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            // never the user's real screenshots folder: export re-scans first (spec 027 D5)
            let mut cfg = Config::default();
            cfg.screenshots.dir = root.join("Screenshots");
            Fixture { store: Store::new(root.join("meetings")).unwrap(), root, cfg }
        }

        /// A finished recording with two lines, checked notes and, when asked, both audio tracks.
        fn meeting(&self, title: &str, audio: bool, imported_from: Option<&str>) -> String {
            let info = crate::model::StartInfo { title: title.into(), started_at: Some("2026-11-20T14:15:00-03:00".into()), imported_from: imported_from.map(str::to_string), ..Default::default() };
            let id = self.store.create(&info).unwrap().id;
            self.store.append_segment(&id, &seg(1.0, 3.0, "Bom dia.", Track::You, None)).unwrap();
            self.store.append_segment(&id, &seg(4.0, 6.0, "Oi!", Track::Call, None)).unwrap();
            self.store.save_notes(&id, &notes()).unwrap();
            self.store.update_meta(&id, |m| { m.finished = true; m.duration_s = 664.0 }).unwrap();
            if audio {
                if imported_from.is_none() {
                    std::fs::write(self.store.dir(&id).join("mic.wav"), wav(3 * CHUNK + 17, 1)).unwrap();
                }
                std::fs::write(self.store.dir(&id).join("system.wav"), wav(CHUNK / 2, 2)).unwrap();
            }
            id
        }

        fn dest(&self) -> PathBuf {
            self.root.join("Documentos/fo-foca")
        }

        fn opts(&self, zip: bool) -> ExportOptions {
            ExportOptions { transcript: Some(TranscriptFormat::Both), notes: true, tasks: true, audio: true, screenshots: false, zip, dest: self.dest() }
        }

        fn listing(&self) -> Vec<String> {
            let mut out: Vec<String> = std::fs::read_dir(self.dest()).map(|d| d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
            out.sort();
            out
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn wav(len: usize, fill: u8) -> Vec<u8> {
        let mut v = b"RIFF".to_vec();
        v.resize(len, fill);
        v
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() {
                out.extend(files_in(&e.path()).into_iter().map(|f| format!("{name}/{f}")));
            } else {
                out.push(name);
            }
        }
        out.sort();
        out
    }

    #[test]
    fn exports_a_folder_and_a_zip_then_a_second_export_gets_a_suffix() {
        let f = Fixture::new("full");
        let id = f.meeting("Sync 20/11", true, None);
        let plan = plan(&f.store, &f.cfg, &id, &f.opts(true)).unwrap();
        assert_eq!(plan.folder_name, "2026-11-20 Sync 20-11");
        assert_eq!(plan.zip, Some(f.dest().join("2026-11-20 Sync 20-11.zip")));
        let paths: Vec<&str> = plan.files.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["transcript.md", "transcript.srt", "notes.md", "tasks.md", "audio/mic.wav", "audio/call.wav"]);
        assert_eq!(plan.files[4].bytes, (3 * CHUNK + 17) as u64);
        assert_eq!(plan.parts, Parts { transcript_lines: 2, notes: Some(NotesSource::Checked), tasks: 2, audio_tracks: 2, audio_deleted_at: None, imported: false, screenshots_kept: 0 });
        assert!(!f.dest().exists(), "planning writes nothing");

        let events = std::cell::RefCell::new(Vec::new());
        let done = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &id, &f.opts(true), &|p| events.borrow_mut().push(p), &AtomicBool::new(false)).unwrap();
        assert_eq!(done.folder, plan.folder);
        assert_eq!(files_in(&done.folder), ["audio/call.wav", "audio/mic.wav", "notes.md", "tasks.md", "transcript.md", "transcript.srt"]);
        assert_eq!(std::fs::read(done.folder.join("audio/mic.wav")).unwrap(), wav(3 * CHUNK + 17, 1), "copied as stored");
        let meeting = f.store.load(&id).unwrap();
        assert_eq!(std::fs::read_to_string(done.folder.join("transcript.md")).unwrap(), transcript_md(&meeting, "pt"));
        assert_eq!(f.listing(), ["2026-11-20 Sync 20-11", "2026-11-20 Sync 20-11.zip"], "no temp folder or .part left");

        // the zip holds the folder: WAV stored, text deflated
        let mut z = zip::ZipArchive::new(File::open(done.zip.as_ref().unwrap()).unwrap()).unwrap();
        let mut names: Vec<(String, zip::CompressionMethod)> = (0..z.len()).map(|i| { let e = z.by_index(i).unwrap(); (e.name().to_string(), e.compression()) }).collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        let (s, d) = (zip::CompressionMethod::Stored, zip::CompressionMethod::Deflated);
        let n = |p: &str| format!("2026-11-20 Sync 20-11/{p}");
        let year = z.by_index(0).unwrap().last_modified().map(|t| t.year());
        assert_eq!(year, Some(chrono::Local::now().year() as u16), "entries carry the export time, not 1980");
        assert_eq!(names, [(n("audio/call.wav"), s), (n("audio/mic.wav"), s), (n("notes.md"), d), (n("tasks.md"), d), (n("transcript.md"), d), (n("transcript.srt"), d)]);
        let mut notes = String::new();
        z.by_name(&n("notes.md")).unwrap().read_to_string(&mut notes).unwrap();
        assert_eq!(notes, notes_md(&meeting, "pt").unwrap());

        // progress: files in order, then the zip; bytes never go back and end at the total
        let events = events.into_inner();
        let steps: Vec<(ExportStep, &str)> = events.iter().map(|e| (e.step, e.file.as_str())).collect();
        assert_eq!(steps.first(), Some(&(ExportStep::Writing, "transcript.md")));
        assert!(steps.contains(&(ExportStep::Copying, "audio/mic.wav")));
        assert_eq!(steps.last().unwrap().0, ExportStep::Zipping);
        assert!(events.windows(2).all(|w| w[0].done <= w[1].done));
        let total: u64 = plan.files.iter().map(|p| p.bytes).sum();
        assert!(events.iter().all(|e| e.total == 2 * total));

        // exporting again doesn't touch the first one
        let again = plan_and_run(&f, &id, true);
        assert_eq!(again.folder, f.dest().join("2026-11-20 Sync 20-11 (2)"));
        assert_eq!(again.zip, Some(f.dest().join("2026-11-20 Sync 20-11 (2).zip")));
        // a zip alone also takes the name
        std::fs::rename(&done.folder, f.root.join("moved")).unwrap();
        assert_eq!(super::plan(&f.store, &f.cfg, &id, &f.opts(false)).unwrap().folder_name, "2026-11-20 Sync 20-11 (3)");
    }

    fn plan_and_run(f: &Fixture, id: &str, zip: bool) -> ExportDone {
        let p = plan(&f.store, &f.cfg, id, &f.opts(zip)).unwrap();
        let done = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), id, &f.opts(zip), &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(done.folder, p.folder);
        done
    }

    #[test]
    fn deleted_audio_and_missing_parts() {
        let f = Fixture::new("noaudio");
        let id = f.meeting("Sem áudio", true, None);
        crate::retention::delete_audio(&f.store, &id).unwrap();
        let p = plan(&f.store, &f.cfg, &id, &f.opts(false)).unwrap();
        assert_eq!((p.parts.audio_tracks, p.parts.audio_deleted_at.is_some()), (0, true));
        assert!(p.files.iter().all(|x| x.part != FilePart::Audio));
        let err = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &id, &f.opts(false), &|_| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(err.to_string().contains("audio"), "{err}");
        assert!(f.listing().is_empty(), "a refused export writes nothing");

        let text_only = ExportOptions { audio: false, ..f.opts(false) };
        let done = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &id, &text_only, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(files_in(&done.folder), ["notes.md", "tasks.md", "transcript.md", "transcript.srt"], "no empty audio/ folder");

        // no summary and no notes: notes.md can't be asked for
        let bare = f.store.create(&crate::model::StartInfo { title: "Rápida".into(), ..Default::default() }).unwrap().id;
        let p = plan(&f.store, &f.cfg, &bare, &f.opts(false)).unwrap();
        assert_eq!((p.parts.notes, p.parts.tasks, p.parts.audio_tracks, p.parts.audio_deleted_at.clone()), (None, 0, 0, None));
        assert!(run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &bare, &ExportOptions { audio: false, tasks: false, ..f.opts(false) }, &|_| {}, &AtomicBool::new(false)).is_err());
        let nothing = ExportOptions { transcript: None, notes: false, tasks: false, audio: false, ..f.opts(false) };
        assert!(run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &bare, &nothing, &|_| {}, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn an_import_exports_its_track_under_the_original_name() {
        let f = Fixture::new("import");
        let id = f.meeting("Cliente", true, Some("Gravação: cliente BH.m4a"));
        let p = plan(&f.store, &f.cfg, &id, &f.opts(false)).unwrap();
        assert!(p.parts.imported);
        let audio: Vec<&str> = p.files.iter().filter(|x| x.part == FilePart::Audio).map(|x| x.path.as_str()).collect();
        assert_eq!(audio, ["audio/Gravação- cliente BH.wav"]);
        let done = plan_and_run(&f, &id, false);
        assert!(done.folder.join("audio/Gravação- cliente BH.wav").is_file());
    }

    #[test]
    fn timing_json_goes_with_the_audio_and_the_readme_says_why() {
        let f = Fixture::new("timing");
        let id = f.meeting("Sincronia", true, None);
        let plain = plan(&f.store, &f.cfg, &id, &f.opts(false)).unwrap();
        assert!(plain.files.iter().all(|x| !x.path.ends_with("timing.json")), "no timing.json: nothing extra");
        let t = crate::timing::TimingFile { version: 1, sample_rate: 16_000, t0: "2026-11-20T14:15:00.000-03:00".into(), tracks: Default::default() };
        f.store.save_timing(&id, &t).unwrap();
        let p = plan(&f.store, &f.cfg, &id, &f.opts(false)).unwrap();
        assert_eq!(p.parts.audio_tracks, 2, "timing.json isn't a track");
        let done = plan_and_run(&f, &id, false);
        assert_eq!(std::fs::read(done.folder.join("audio/timing.json")).unwrap(), std::fs::read(f.store.dir(&id).join("timing.json")).unwrap());
        assert!(std::fs::read_to_string(done.folder.join("audio/README.txt")).unwrap().contains("meeting time"));
        let no_audio = plan(&f.store, &f.cfg, &id, &ExportOptions { audio: false, ..f.opts(false) }).unwrap();
        assert!(no_audio.files.iter().all(|x| !x.path.starts_with("audio/")));
    }

    #[test]
    fn audio_deleted_during_the_export_is_still_copied() {
        let f = Fixture::new("racing");
        let id = f.meeting("Corrida", true, None);
        let dir = f.store.dir(&id);
        // the first progress event comes after the audio files were opened
        let deleted = std::cell::Cell::new(false);
        let done = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &id, &f.opts(false), &|_| if !deleted.replace(true) { crate::retention::delete_audio(&f.store, &id).unwrap(); }, &AtomicBool::new(false)).unwrap();
        assert!(!dir.join("mic.wav").exists());
        assert_eq!(std::fs::read(done.folder.join("audio/mic.wav")).unwrap(), wav(3 * CHUNK + 17, 1));
    }

    #[test]
    fn cancel_removes_the_temp_folder_and_the_partial_zip() {
        let f = Fixture::new("cancel");
        let id = f.meeting("Longa", true, None);
        for at in [ExportStep::Copying, ExportStep::Zipping] {
            let cancel = AtomicBool::new(false);
            let partial = std::cell::Cell::new(false);
            let err = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &id, &f.opts(true), &|p| {
                if p.step == at {
                    // something was written before the cancel lands
                    partial.set(partial.get() || f.listing().iter().any(|n| n.contains("fofoca-export")));
                    cancel.store(true, Ordering::Relaxed);
                }
            }, &cancel).unwrap_err();
            assert!(is_cancelled(&err), "{err}");
            assert!(partial.get(), "the temp folder existed while exporting");
            assert!(f.listing().is_empty(), "cancel at {at:?} left {:?}", f.listing());
        }
    }

    #[test]
    fn screenshot_names_by_meeting_time_with_collisions() {
        let names = shot_names(&[
            (0.0, Place::Before, "PNG"),
            (585.4, Place::During, "png"),
            (585.9, Place::During, "png"),
            (585.0, Place::During, "jpg"),
            (4510.0, Place::During, "webp"),
            (664.0, Place::After, "png"),
            (664.0, Place::After, "png"),
        ]);
        assert_eq!(names, ["before.png", "09-45.png", "09-45 (2).png", "09-45.jpg", "1-15-10.webp", "after.png", "after (2).png"]);
    }

    #[test]
    fn transcript_md_links_screenshots_at_their_inline_position() {
        let m = meeting(vec![seg(1.0, 3.0, "Bom dia.", Track::You, None), seg(4.0, 6.0, "Oi!", Track::Call, Some("s1")), seg(20.0, 22.0, "Vamos lá.", Track::You, None)]);
        let shot = |at_s, place, name: &str| ShotFile { at_s, place, name: name.into() };
        let shots = [shot(664.0, Place::After, "after.png"), shot(0.0, Place::Before, "before.png"), shot(3.0, Place::During, "00-03 (2).png"), shot(4.0, Place::During, "00-04.png"), shot(30.0, Place::During, "00-30.webp")];
        let md = transcript_md_with_shots(&m, "pt", &shots);
        let pos = |needle: &str| md.find(needle).unwrap_or_else(|| panic!("{needle} missing in\n{md}"));
        let order = [
            pos("![](screenshots/before.png)"),
            pos("Bom dia."),
            pos("![](<screenshots/00-03 (2).png>)"),
            pos("![](screenshots/00-04.png)"),
            pos("Oi!"),
            pos("Vamos lá."),
            pos("![](screenshots/00-30.webp)"),
            pos("![](screenshots/after.png)"),
        ];
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{md}");
        assert!(pos("# Planejamento") < order[0], "after the heading");
        assert_eq!(transcript_md_with_shots(&m, "pt", &[]), transcript_md(&m, "pt"));
    }

    /// #52 S2: the export's re-scan reads the screenshot setting when it runs (and again under the
    /// meeting's lock), not the copy in `cfg`. Matching turned off while the export waited for the
    /// lock, or off all along, means no new picture is discovered; the one already listed goes.
    #[test]
    fn export_reads_the_live_screenshot_setting() {
        use crate::config::ScreenshotsConfig;
        let f = Fixture::new("live-setting");
        let id = f.meeting("Sync", false, None);
        let pics = f.cfg.screenshots.dir.clone();
        std::fs::create_dir_all(&pics).unwrap();
        // dated by their headers (with an offset), 1 and 2 minutes into the call
        let pic = |name: &str, at: &str| std::fs::write(pics.join(name), crate::screenshots::tests::png(&[("Creation Time", at)], &[])).unwrap();
        pic("slide1.png", "2026-11-20T14:16:00-03:00");
        let on = ScreenshotsConfig { enabled: true, dir: pics.clone() };
        let off = ScreenshotsConfig { enabled: false, ..on.clone() };
        assert_eq!(crate::screenshots::refresh(&f.store, &on, &id, chrono::Local::now().fixed_offset()).unwrap().unwrap().items.len(), 1);
        pic("slide2.png", "2026-11-20T14:17:00-03:00");
        let with = ExportOptions { audio: false, screenshots: true, ..f.opts(false) };
        let exported = |settings: &dyn Fn() -> ScreenshotsConfig| {
            let done = run(&f.store, &f.cfg, settings, &id, &with, &|_| {}, &AtomicBool::new(false)).unwrap();
            files_in(&done.folder).iter().filter(|x| x.starts_with("screenshots/")).count()
        };
        // on when the export starts, off by the time it holds the lock: nothing new is read
        let calls = std::cell::Cell::new(0);
        let turned_off = || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 { on.clone() } else { off.clone() }
        };
        assert_eq!(exported(&turned_off), 1, "only the picture already listed");
        assert!(calls.get() >= 2, "the setting was read again under the lock");
        assert_eq!(exported(&|| off.clone()), 1, "off all along: no discovery");
        assert_eq!(f.store.screenshots(&id).unwrap().items.len(), 1, "the list wasn't touched");
        // the control: on all along, the second picture is found
        assert_eq!(exported(&|| on.clone()), 2);
    }

    /// #51 S1 (D13 "Export eligibility"): the export re-decides, under the meeting's lock, which
    /// saved pictures it may copy. Only kept ones the arbiter gives to this meeting **now**; when
    /// ownership can't be established it stops before writing anything.
    #[test]
    fn export_copies_only_pictures_this_meeting_owns_now() {
        use crate::config::ScreenshotsConfig;
        use crate::screenshots::{Choice, Item, ShotList, Source, VERSION};
        let f = Fixture::new("eligible");
        let a = f.meeting("Sync", false, None); // 14:15:00 to 14:26:04
        let pics = f.cfg.screenshots.dir.clone();
        std::fs::create_dir_all(&pics).unwrap();
        std::fs::write(pics.join("during.png"), vec![1u8; 500]).unwrap();
        std::fs::write(pics.join("margin.png"), vec![2u8; 500]).unwrap();
        let item = |name: &str, taken: &str, at_s: f64, place| Item { id: 0, path: pics.join(name).display().to_string(), folder: pics.display().to_string(), fingerprint: crate::screenshots::fingerprint(&pics.join(name)).ok(), taken_at: taken.into(), source: Source::Png, at_s, place, added_at: "a".into(), choice: Some(Choice::Keep), suggestion: None, replaced_at: None, folder_id: None };
        let mut list = ShotList { version: VERSION, revision: 0, next_id: 1, folder: "x".into(), reviewed_at: None, items: vec![
            item("during.png", "2026-11-20T14:16:00-03:00", 60.0, Place::During),
            item("margin.png", "2026-11-20T14:27:00-03:00", 664.0, Place::After), // 56 s after A's end
        ] };
        list.assign_ids();
        f.store.save_screenshots(&a, &list).unwrap();
        let off = ScreenshotsConfig { enabled: false, dir: pics.clone() };
        let on = ScreenshotsConfig { enabled: true, ..off.clone() };
        let with = ExportOptions { audio: false, screenshots: true, ..f.opts(false) };
        let exported = |settings: &dyn Fn() -> ScreenshotsConfig| -> Result<Vec<String>> {
            let done = run(&f.store, &f.cfg, settings, &a, &with, &|_| {}, &AtomicBool::new(false))?;
            Ok(files_in(&done.folder).into_iter().filter(|x| x.starts_with("screenshots/")).collect())
        };
        // (d) the normal case, matching off (no folder read) and on: both are A's
        assert_eq!(exported(&|| off.clone()).unwrap().len(), 2);
        assert_eq!(exported(&|| on.clone()).unwrap().len(), 2);
        // (b) a meeting B that started 26 s after A ended has finished: its core covers the
        // margin picture, which isn't A's any more, so it isn't exported (matching off: no scan)
        let b = f.meeting("Next", false, None);
        f.store.update_meta(&b, |m| { m.started_at = "2026-11-20T14:26:30-03:00".into(); m.duration_s = 600.0; }).unwrap();
        assert_eq!(exported(&|| off.clone()).unwrap(), vec!["screenshots/01-00.png".to_string()]);
        // (c) B was paused over that moment: its core claim there gives the picture to nobody
        f.store.update_meta(&b, |m| m.pauses = vec![crate::model::Pause { at_s: 20.0, from: "2026-11-20T14:26:50-03:00".into(), to: Some("2026-11-20T14:28:00-03:00".into()) }]).unwrap();
        assert_eq!(exported(&|| off.clone()).unwrap(), vec!["screenshots/01-00.png".to_string()]);
        // (a) a meeting's record can't be read: ownership can't be established, so only the
        // screenshots part is skipped (no files, no links), the rest is written, and the result
        // says why; with matching off or on
        std::fs::write(f.store.dir(&b).join("meta.json"), b"{ not json").unwrap();
        for settings in [&off, &on] {
            let done = run(&f.store, &f.cfg, &|| settings.clone(), &a, &with, &|_| {}, &AtomicBool::new(false)).unwrap();
            let files = files_in(&done.folder);
            assert!(files.iter().any(|x| x.starts_with("transcript")), "the rest is written: {files:?}");
            assert!(!files.iter().any(|x| x.starts_with("screenshots")), "no screenshot copied: {files:?}");
            let md = files.iter().find(|x| x.ends_with(".md") && x.starts_with("transcript")).map(|x| std::fs::read_to_string(done.folder.join(x)).unwrap()).unwrap_or_default();
            assert!(!md.contains("screenshots/"), "no screenshot linked");
            assert!(done.screenshots_unconfirmed.as_deref().is_some_and(|w| w.contains("can't confirm which screenshots")), "{:?}", done.screenshots_unconfirmed);
            std::fs::remove_dir_all(&done.folder).unwrap();
        }
        // only the Screenshots part ticked: nothing else to write, so the export fails with the
        // reason and writes nothing
        let before = f.listing();
        let only_shots = ExportOptions { transcript: None, notes: false, tasks: false, ..with.clone() };
        let err = run(&f.store, &f.cfg, &|| off.clone(), &a, &only_shots, &|_| {}, &AtomicBool::new(false)).unwrap_err().to_string();
        assert!(err.contains("screenshots not exported") && err.contains("can't confirm"), "{err}");
        assert_eq!(f.listing(), before, "nothing written");
        // without the Screenshots part the rest still exports
        let text = ExportOptions { screenshots: false, ..with.clone() };
        assert!(run(&f.store, &f.cfg, &|| off.clone(), &a, &text, &|_| {}, &AtomicBool::new(false)).is_ok());
    }

    #[test]
    fn exports_kept_screenshots_and_links_them() {
        use crate::screenshots::{Choice, Item, ShotList, Source, VERSION};
        let f = Fixture::new("shots");
        let id = f.meeting("Sync", false, None);
        let pics = f.root.join("Screenshots");
        std::fs::create_dir_all(&pics).unwrap();
        for (name, fill) in [("a.png", 1u8), ("b.png", 2), ("c.png", 3), ("d.JPG", 4)] {
            std::fs::write(pics.join(name), vec![fill; 2000]).unwrap();
        }
        // taken at their meeting time: the export asks the arbiter who owns them now (D13)
        let taken = |at_s: f64| (chrono::DateTime::parse_from_rfc3339("2026-11-20T14:15:00-03:00").unwrap() + chrono::Duration::milliseconds((at_s * 1000.0) as i64)).to_rfc3339();
        let item = |name: &str, at_s: f64, place, choice| Item { id: 0, path: pics.join(name).display().to_string(), folder: pics.display().to_string(), fingerprint: crate::screenshots::fingerprint(&pics.join(name)).ok(), taken_at: taken(at_s), source: Source::Name, at_s, place, added_at: "a".into(), choice, suggestion: None, replaced_at: None, folder_id: None };
        let list = ShotList { version: VERSION, revision: 0, next_id: 0, folder: "x".into(), reviewed_at: None, items: vec![
            item("a.png", 2.0, Place::During, Some(Choice::Keep)),
            item("b.png", 2.5, Place::During, None), // not reviewed yet: kept
            item("c.png", 3.0, Place::During, Some(Choice::LeaveOut)),
            item("gone.png", 3.5, Place::During, Some(Choice::Keep)),
            item("d.JPG", 664.0, Place::After, Some(Choice::Keep)),
        ] };
        f.store.save_screenshots(&id, &list).unwrap();
        let with = ExportOptions { audio: false, screenshots: true, ..f.opts(true) };
        let p = plan(&f.store, &f.cfg, &id, &with).unwrap();
        assert_eq!(p.parts.screenshots_kept, 3);
        let shots: Vec<(&str, u64)> = p.files.iter().filter(|x| x.part == FilePart::Screenshot).map(|x| (x.path.as_str(), x.bytes)).collect();
        assert_eq!(shots, [("screenshots/00-02.png", 2000), ("screenshots/00-02 (2).png", 2000), ("screenshots/after.jpg", 2000)]);

        let done = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &id, &with, &|_| {}, &AtomicBool::new(false)).unwrap();
        let files = files_in(&done.folder);
        assert!(files.contains(&"screenshots/00-02 (2).png".to_string()) && !files.iter().any(|x| x.starts_with("audio")), "{files:?}");
        assert_eq!(std::fs::read(done.folder.join("screenshots/00-02 (2).png")).unwrap(), vec![2u8; 2000], "copied as is");
        assert!(pics.join("b.png").exists(), "the original stays");
        let md = std::fs::read_to_string(done.folder.join("transcript.md")).unwrap();
        assert!(md.contains("![](screenshots/00-02.png)") && md.contains("![](<screenshots/00-02 (2).png>)") && md.contains("![](screenshots/after.jpg)"), "{md}");
        assert!(!md.contains("c.png") && !md.contains("gone"));
        let mut z = zip::ZipArchive::new(File::open(done.zip.as_ref().unwrap()).unwrap()).unwrap();
        assert_eq!(z.by_name("2026-11-20 Sync/screenshots/after.jpg").unwrap().compression(), zip::CompressionMethod::Stored);
        assert_eq!(done.skipped_screenshots, 0);
        // D16: bytes that change after the export's re-scan (between it and the copy) are caught
        // by the verified read: that picture is skipped and counted, its link left out
        std::fs::write(pics.join("a.png"), vec![9u8; 2000]).unwrap();
        let m = f.store.load(&id).unwrap();
        let (entries, parts, skipped) = entries(&f.store, &m, "en", &with, true, None).unwrap();
        assert_eq!((skipped, parts.screenshots_kept), (1, 2));
        let shots: Vec<&str> = entries.iter().filter(|e| e.file.part == FilePart::Screenshot).map(|e| e.file.path.as_str()).collect();
        assert_eq!(shots, ["screenshots/00-02.png", "screenshots/after.jpg"], "b.png now takes the plain name");
        assert!(entries.iter().all(|e| !matches!(e.source, super::Source::File(_)) || e.file.part != FilePart::Screenshot), "screenshots are written from verified bytes");

        // without the part: no pictures and no links to them
        let without = ExportOptions { screenshots: false, ..with.clone() };
        assert!(plan(&f.store, &f.cfg, &id, &without).unwrap().files.iter().all(|x| x.part != FilePart::Screenshot));
        let done = run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &id, &without, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert!(!std::fs::read_to_string(done.folder.join("transcript.md")).unwrap().contains("screenshots/"));
        assert!(!done.folder.join("screenshots").exists());

        // a meeting without kept screenshots can't export the part
        let bare = f.meeting("Bare", false, None);
        assert_eq!(plan(&f.store, &f.cfg, &bare, &with).unwrap().parts.screenshots_kept, 0);
        assert!(run(&f.store, &f.cfg, &|| f.cfg.screenshots.clone(), &bare, &with, &|_| {}, &AtomicBool::new(false)).unwrap_err().to_string().contains("no screenshots"));
    }

    #[test]
    fn front_matter_quotes_titles_and_keeps_the_offset() {
        let mut m = meta("Ele disse \"oi\": 1:1");
        m.started_at = "2026-07-01T09:00:00+01:00".into();
        m.attendees.clear();
        let fm = front_matter(&m, None);
        assert!(fm.starts_with("---\ntitle: \"Ele disse \\\"oi\\\": 1:1\"\ndate: 2026-07-01T09:00:00+01:00\n"), "{fm}");
        assert!(fm.contains("attendees: []\n"));
    }
}
