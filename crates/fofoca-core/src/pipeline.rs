//! After-call processing as a graph of steps (spec 028; the steps come from 003, 005, 011, 012 and
//! 020). Each step writes its own output atomically and then, in one `update_meta`, moves from
//! `meta.queued` to `meta.steps_done` (or `meta.skipped`), so a quit or a crash between steps
//! redoes only the steps still queued.
//!
//! ```text
//! convert (imports) ─▶ track_call ─┐
//!                  ─▶ track_you  ─┴▶ merge ─┐
//!                  ─▶ diarize ──────────────┴▶ speakers ─▶ notes ─▶ retention
//! ```
//!
//! The app runs the steps with the scheduler (`scheduler.rs`); the CLI runs a graph inline, in
//! this order, with [`run_queued`].

use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::config::{Config, Device};
use crate::model::MeetingMeta;
use crate::servers::{Kind, ModelServer};
use crate::store::Store;
use crate::{audio, diarize, speakers};

mod tracks;
pub use tracks::*;

pub const STEP_SPEAKERS: &str = "speakers";
pub const STEP_NOTES: &str = "notes";
/// Voice turns found by `diarize`, read by `speakers`.
pub const TURNS_FILE: &str = "turns.json";

/// One step of a meeting's processing graph (spec 028, D3). The order of [`Step::ALL`] is a
/// valid running order: every step comes after the steps it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// ffmpeg: an imported file → `system.wav`.
    Convert,
    /// Whisper on `system.wav` → `transcript.track-call.jsonl`.
    TrackCall,
    /// Whisper on `mic.wav` → `transcript.track-you.jsonl`.
    TrackYou,
    /// The two track files → `transcript.tracks.jsonl` and the saved transcript.
    Merge,
    /// Voice turns on `system.wav` → `turns.json`.
    Diarize,
    /// Voices put on the transcript lines (`speakers.json`).
    Speakers,
    /// Checked notes and the final summary.
    Notes,
    /// The audio policy (spec 011), once nothing else reads the audio.
    Retention,
}

impl Step {
    pub const ALL: [Step; 8] = [Step::Convert, Step::TrackCall, Step::TrackYou, Step::Merge, Step::Diarize, Step::Speakers, Step::Notes, Step::Retention];

    /// The id stored in `meta.json` and shown in the UI.
    pub fn id(self) -> &'static str {
        match self {
            Step::Convert => "convert",
            Step::TrackCall => "track_call",
            Step::TrackYou => "track_you",
            Step::Merge => "merge",
            Step::Diarize => "diarize",
            Step::Speakers => STEP_SPEAKERS,
            Step::Notes => STEP_NOTES,
            Step::Retention => "retention",
        }
    }

    pub fn parse(id: &str) -> Option<Step> {
        Step::ALL.into_iter().find(|s| s.id() == id)
    }

    /// Steps that must be done (or skipped, or not in the graph) before this one starts.
    pub fn needs(self) -> &'static [Step] {
        use Step::*;
        match self {
            Convert => &[],
            TrackCall | TrackYou | Diarize => &[Convert],
            Merge => &[Convert, TrackCall, TrackYou],
            Speakers => &[Convert, TrackCall, TrackYou, Merge, Diarize],
            Notes => &[Convert, TrackCall, TrackYou, Merge, Diarize, Speakers],
            Retention => &[Convert, TrackCall, TrackYou, Merge, Diarize, Speakers, Notes],
        }
    }
}

/// The graph after a recording stops. `summarize` is false when the user stopped without a summary.
pub fn after_call_graph(cfg: &Config, summarize: bool) -> Vec<Step> {
    let w = &cfg.workflow;
    let mut steps = Vec::new();
    if !w.live_transcript || w.transcript_after {
        steps.extend([Step::TrackCall, Step::TrackYou, Step::Merge]);
    }
    if w.speakers_after {
        steps.extend([Step::Diarize, Step::Speakers]);
    }
    if w.notes_after && summarize {
        steps.push(Step::Notes);
    }
    steps.push(Step::Retention);
    steps
}

/// The graph of an explicit request (Retranscribe, an import): the per-track transcript runs
/// whatever the automatic toggle says. `imported`: there is no mic track; `convert`: the file
/// still has to be converted.
pub fn rerun_graph(cfg: &Config, imported: bool, convert: bool) -> Vec<Step> {
    let w = &cfg.workflow;
    let mut steps = Vec::new();
    if convert {
        steps.push(Step::Convert);
    }
    steps.push(Step::TrackCall);
    if !imported {
        steps.push(Step::TrackYou);
    }
    steps.push(Step::Merge);
    if w.speakers_after {
        steps.extend([Step::Diarize, Step::Speakers]);
    }
    if w.notes_after {
        steps.push(Step::Notes);
    }
    steps.push(Step::Retention);
    steps
}

/// How a step ended, when it didn't fail.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Its output is written. The message, if any, is shown as a notice.
    Done(Option<String>),
    /// Not possible (models missing, audio gone, too few words…): counts as done for the steps
    /// after it, and leaves the meeting `processed = false`.
    Skipped(String),
}

/// Record a finished step in `meta.steps_done` (outside a graph: the Notes tab, the CLI).
pub fn mark_done(store: &Store, id: &str, step: &str) -> Result<()> {
    store.update_meta(id, |m| {
        if !m.steps_done.iter().any(|s| s == step) {
            m.steps_done.push(step.into());
        }
    })?;
    Ok(())
}

/// When only retention (or nothing) is left, the meeting is processed unless a step was skipped.
fn settle(m: &mut MeetingMeta) {
    if m.queued.iter().all(|q| q == Step::Retention.id()) {
        m.processed = m.skipped.is_empty();
    }
    if m.queued.is_empty() {
        m.queued_at = None;
    }
}

/// Recorded in `meta.skipped` when the recording itself failed (a WAV write or its finalization):
/// the audio may be incomplete, so the meeting is never `processed` by this graph and the
/// audio policy keeps what was saved.
pub const CAPTURE_FAILED: &str = "capture";

/// Recorded in `meta.skipped` when speech never reached the live transcript (Whisper didn't
/// start, a chunk failed, a line wasn't saved) and no per-track transcript in the graph replaces
/// it: "too little was said" may be that gap, so the meeting isn't `processed` and keeps its audio.
pub const LIVE_FAILED: &str = "live_transcript";

/// Write a new graph for the meeting: its steps are queued, and forgotten in `steps_done` and
/// `skipped`. `also` changes other fields in the same write (e.g. `finished` at Stop, or
/// [`CAPTURE_FAILED`] in `skipped`); it runs after that reset.
pub fn queue_graph(store: &Store, id: &str, steps: &[Step], also: impl FnOnce(&mut MeetingMeta)) -> Result<MeetingMeta> {
    let now = chrono::Local::now().to_rfc3339();
    store.update_meta(id, |m| {
        let ids: Vec<String> = steps.iter().map(|s| s.id().to_string()).collect();
        m.steps_done.retain(|s| !ids.contains(s));
        m.skipped.clear();
        m.queued = ids;
        m.queued_at = Some(now);
        m.processed = false;
        m.rerun = false;
        also(m);
        settle(m);
    })
}

/// The steps a meeting still has to run, in running order (unknown ids are ignored).
pub fn queued_steps(meta: &MeetingMeta) -> Vec<Step> {
    Step::ALL.into_iter().filter(|s| meta.queued.iter().any(|q| q == s.id())).collect()
}

/// Move a step that ended from `queued` to `steps_done` or `skipped`, in one write. Inputs a
/// step only consumes (the merge's per-track files) are removed after that write, never before.
pub fn record_outcome(store: &Store, id: &str, step: Step, outcome: &Outcome) -> Result<MeetingMeta> {
    let meta = write_outcome(store, id, step, outcome)?;
    if step == Step::Merge {
        tracks::remove_track_files(store, id);
    }
    Ok(meta)
}

fn write_outcome(store: &Store, id: &str, step: Step, outcome: &Outcome) -> Result<MeetingMeta> {
    let sid = step.id().to_string();
    store.update_meta(id, |m| {
        m.queued.retain(|q| *q != sid);
        match outcome {
            Outcome::Done(_) => {
                // The imported file's full path is kept only until it is converted (spec 028,
                // D8), and goes in the same write as the outcome: no interruption leaves it.
                if step == Step::Convert {
                    m.import_source = None;
                }
                m.skipped.retain(|q| *q != sid);
                if !m.steps_done.contains(&sid) {
                    m.steps_done.push(sid.clone());
                }
            }
            Outcome::Skipped(_) => {
                m.steps_done.retain(|q| *q != sid);
                if !m.skipped.contains(&sid) {
                    m.skipped.push(sid.clone());
                }
                // A Retranscribe whose transcript has nothing new stops here (020 §9): speakers
                // and notes aren't redone on the old text, and retention doesn't run.
                if step == Step::Merge && m.rerun {
                    m.queued.clear();
                }
            }
        }
        settle(m);
    })
}

/// Drop what is left of a graph (the CLI gives up after a failed step, as it always did).
pub fn abandon(store: &Store, id: &str) -> Result<()> {
    store.update_meta(id, |m| {
        m.queued.clear();
        m.queued_at = None;
        m.processed = false;
    })?;
    Ok(())
}

/// The model server a step uses, kept loaded between steps that use the same model on the same
/// device (spec 028, D7). Servers are started on the caller's thread, so a server must only be
/// asked for on a thread that outlives it (spec 013: it dies with the thread that started it).
#[derive(Default)]
pub struct Models {
    slot: Mutex<Option<(Kind, Device, ModelServer)>>,
}

impl Models {
    pub fn new() -> Models {
        Models::default()
    }

    /// The base URL of a ready server for `kind` on `device`: the loaded one if it matches,
    /// otherwise the loaded one is stopped and a new one started.
    pub fn url(&self, kind: Kind, cfg: &Config, device: Device, cancel: &AtomicBool) -> Result<String> {
        {
            let mut slot = self.slot.lock().unwrap();
            match slot.as_ref() {
                Some((k, d, s)) if *k == kind && *d == device => return Ok(s.base_url.clone()),
                Some(_) => drop(slot.take()),
                None => {}
            }
        }
        let server = ModelServer::start_cancellable(kind, cfg, device, cancel)?;
        let url = server.base_url.clone();
        *self.slot.lock().unwrap() = Some((kind, device, server));
        // The scheduler sets `cancel` before it evicts: either it saw this server, or we see it.
        if cancel.load(Ordering::SeqCst) {
            drop(self.evict());
            anyhow::bail!("cancelled");
        }
        Ok(url)
    }

    /// The model loaded now, if any.
    pub fn loaded(&self) -> Option<(Kind, Device)> {
        self.slot.lock().unwrap().as_ref().map(|(k, d, _)| (*k, *d))
    }

    /// Take the loaded server out; dropping it stops the process and frees its memory.
    pub fn evict(&self) -> Option<ModelServer> {
        self.slot.lock().unwrap().take().map(|(_, _, s)| s)
    }
}

/// What a running step gets from whoever runs it.
pub struct StepCtx<'a> {
    /// Set when the step must stop (a recording started, the app quits). Long steps check it.
    pub cancel: &'a AtomicBool,
    /// Fraction done, 0..=1, when the step knows it.
    pub progress: &'a dyn Fn(f64),
    pub models: &'a Models,
}

impl StepCtx<'_> {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
    fn check(&self) -> Result<()> {
        anyhow::ensure!(!self.cancelled(), "cancelled");
        Ok(())
    }
}

/// Run one step of a meeting. Its output is written atomically before it returns `Ok`; the
/// caller then records the outcome ([`record_outcome`]).
pub fn run_step(store: &Store, cfg: &Config, id: &str, step: Step, ctx: &StepCtx) -> Result<Outcome> {
    match step {
        Step::Convert => convert(store, id, ctx),
        Step::TrackCall => run_track(store, cfg, id, crate::model::Track::Call, ctx),
        Step::TrackYou => run_track(store, cfg, id, crate::model::Track::You, ctx),
        Step::Merge => run_merge(store, id),
        Step::Diarize => diarize_step(store, cfg, id, ctx),
        Step::Speakers => speakers_step(store, id),
        Step::Notes => notes_step(store, cfg, id, ctx),
        Step::Retention => retention_step(store, cfg, id),
    }
}

fn convert(store: &Store, id: &str, ctx: &StepCtx) -> Result<Outcome> {
    let meta = store.load(id)?.meta;
    let src = meta.import_source.context("the imported file's path is not stored")?;
    let tmp = store.dir(id).join("system.wav.tmp");
    let wav = store.dir(id).join("system.wav");
    if let Err(e) = crate::import::convert_cancellable(std::path::Path::new(&src), &tmp, ctx.cancel) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, &wav)?;
    let duration = hound::WavReader::open(&wav)?.duration() as f64 / audio::SAMPLE_RATE as f64;
    store.update_meta(id, |m| m.duration_s = duration)?;
    Ok(Outcome::Done(None))
}

fn diarize_step(store: &Store, cfg: &Config, id: &str, ctx: &StepCtx) -> Result<Outcome> {
    let dc = &cfg.diarization;
    if !dc.segmentation_model.exists() || !dc.embedding_model.exists() {
        return Ok(Outcome::Skipped(format!(
            "Speaker separation skipped: models not found in {}.",
            dc.segmentation_model.parent().map(|p| p.display().to_string()).unwrap_or_default()
        )));
    }
    let wav = store.dir(id).join("system.wav");
    if !wav.exists() {
        return Ok(Outcome::Skipped("Speaker separation skipped: the call audio is no longer stored.".into()));
    }
    let samples = audio::read_wav(&wav)?;
    ctx.check()?;
    // No speaker cap: the attendee-based one was unreliable and its floor of 4 hid bad clustering
    // (spec 022). Small clusters are folded instead.
    let opts = diarize::Options { threshold: dc.threshold, max_speakers: None, min_cluster_s: diarize::MIN_CLUSTER_S };
    let turns = diarize::separate_cancellable(&samples, &dc.segmentation_model, &dc.embedding_model, &opts, ctx.cancel)?;
    store.write_atomic(id, TURNS_FILE, &serde_json::to_vec(&turns)?)?;
    Ok(Outcome::Done(None))
}

/// Put the voices found by `diarize` on the transcript. Re-running starts again from the
/// selected base transcript; names already given to `s1`, `s2`, … are kept.
fn speakers_step(store: &Store, id: &str) -> Result<Outcome> {
    // An older `turns.json` isn't this run's: diarization was skipped now.
    if store.load(id)?.meta.skipped.iter().any(|s| s == Step::Diarize.id()) {
        return Ok(Outcome::Skipped("Speaker separation skipped: no voice turns were found.".into()));
    }
    let path = store.dir(id).join(TURNS_FILE);
    if !path.is_file() {
        return Ok(Outcome::Skipped("Speaker separation skipped: no voice turns were found.".into()));
    }
    let turns: Vec<diarize::Turn> = serde_json::from_slice(&std::fs::read(&path)?).context("reading turns.json")?;
    let segments = speakers::assign(&store.base_transcript(id)?, &turns);
    let roster = speakers::roster(&segments, &store.speakers(id));
    store.replace_transcript(id, &segments)?;
    store.save_speakers(id, &roster)?;
    Ok(Outcome::Done(None))
}

/// Checked notes (spec 005); a plain summary if extraction fails (then the meeting isn't processed).
fn notes_step(store: &Store, cfg: &Config, id: &str, ctx: &StepCtx) -> Result<Outcome> {
    use crate::model::{Summary, SummaryKind};
    let m = store.load(id)?;
    let words: usize = m.segments.iter().map(|s| s.text.split_whitespace().count()).sum();
    // Not a skip (spec 011): a meeting too short for a summary is fully processed without one.
    if words < crate::session::MIN_WORDS_TO_SUMMARIZE {
        return Ok(Outcome::Done(Some("Too little was said for a summary — the transcript is saved.".into())));
    }
    let url = ctx.models.url(Kind::Llm, cfg, cfg.workflow.notes_device, ctx.cancel)?;
    let client = crate::llm::LlmClient::new(&url)?;
    let lang = cfg.language.as_str();
    match crate::notes::extract(&client, &m.segments, &m.speakers, &m.meta, cfg) {
        Ok(n) => {
            store.save_notes(id, &n)?;
            let text = crate::notes::to_markdown(&n, lang);
            store.set_final_summary(id, &Summary { kind: SummaryKind::Final, at_s: m.meta.duration_s, text, model: n.model.clone(), gen_tokens_per_s: n.gen_tokens_per_s })?;
            Ok(Outcome::Done(None))
        }
        Err(e) if ctx.cancelled() => Err(e),
        // The parse error may quote generated text: it isn't shown or stored.
        Err(_) => {
            let text = crate::prompts::transcript_text(&m.segments, &m.speakers, lang);
            let c = client.complete(&crate::prompts::final_summary(&text, lang), 700)?;
            store.set_final_summary(id, &Summary { kind: SummaryKind::Final, at_s: m.meta.duration_s, text: c.text, model: cfg.llm_name(), gen_tokens_per_s: c.gen_tokens_per_s })?;
            Ok(Outcome::Skipped("Couldn't write checked notes; wrote a plain summary instead.".into()))
        }
    }
}

fn retention_step(store: &Store, cfg: &Config, id: &str) -> Result<Outcome> {
    let freed = crate::retention::apply(store, &cfg.audio, chrono::Local::now().fixed_offset(), Some(id), false)?;
    Ok(Outcome::Done((!freed.is_empty()).then(|| "Audio deleted after processing, as set in Settings — the transcript and notes are kept.".to_string())))
}

/// Run the meeting's queued steps one after another, in graph order, on this thread (the CLI).
/// Stops at the first failed step and drops the rest of the graph.
pub fn run_queued(store: &Store, cfg: &Config, id: &str, models: &Models, progress: &dyn Fn(Step, f64), on_step: &mut dyn FnMut(Step, &Outcome)) -> Result<()> {
    let cancel = AtomicBool::new(false);
    for step in queued_steps(&store.load(id)?.meta) {
        // A step's outcome can drop the rest of the graph (a re-run with nothing new).
        if !store.load(id)?.meta.queued.iter().any(|q| q == step.id()) {
            continue;
        }
        let p = |f: f64| progress(step, f);
        let ctx = StepCtx { cancel: &cancel, progress: &p, models };
        let result = run_step(store, cfg, id, step, &ctx).and_then(|o| record_outcome(store, id, step, &o).map(|_| o));
        match result {
            Ok(outcome) => on_step(step, &outcome),
            Err(e) => {
                abandon(store, id)?;
                return Err(e.context(format!("step {}", step.id())));
            }
        }
    }
    Ok(())
}

pub enum StepResult {
    Done { speakers: usize, took_s: f64 },
    /// Nothing to do or not possible right now — the message says why (shown as a notice).
    Skipped(String),
}

/// Separate the voices on the call track (CPU) and put them on the transcript, as one call (the
/// Speakers tab, `fofoca-cli diarize`): `diarize` then `speakers`, outside any graph.
pub fn separate_speakers(store: &Store, cfg: &Config, id: &str) -> Result<StepResult> {
    let t0 = Instant::now();
    let cancel = AtomicBool::new(false);
    let models = Models::new();
    let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models };
    for step in [Step::Diarize, Step::Speakers] {
        match run_step(store, cfg, id, step, &ctx)? {
            Outcome::Skipped(why) => return Ok(StepResult::Skipped(why)),
            Outcome::Done(_) => mark_done(store, id, step.id())?,
        }
    }
    Ok(StepResult::Done { speakers: store.speakers(id).len(), took_s: t0.elapsed().as_secs_f64() })
}

pub struct ChainReport {
    pub tracks: TrackCounts,
    pub speakers: String,
    pub notes: String,
}

/// What became of the speakers and notes steps, for the CLI's one-line report.
#[derive(Default)]
struct Report {
    speakers: Option<String>,
    notes: Option<String>,
}

impl Report {
    fn note(&mut self, store: &Store, id: &str, step: Step, outcome: &Outcome) {
        let text = match outcome {
            Outcome::Skipped(why) => why.clone(),
            Outcome::Done(Some(why)) if step == Step::Notes => why.clone(),
            Outcome::Done(_) if step == Step::Speakers => format!("{} voices", store.speakers(id).len()),
            Outcome::Done(_) => "written".into(),
        };
        match step {
            Step::Diarize | Step::Speakers => {
                if step == Step::Speakers || matches!(outcome, Outcome::Skipped(_)) {
                    self.speakers.get_or_insert(text);
                }
            }
            Step::Notes => self.notes = Some(text),
            _ => {}
        }
    }
    fn finish(self) -> (String, String) {
        (self.speakers.unwrap_or_else(|| "off".into()), self.notes.unwrap_or_else(|| "off".into()))
    }
}

/// Queue Retranscribe's graph (the app and the CLI). An explicit request, so the meeting is
/// `finished` in the same write: a recording cut short by a crash (left unfinished) is resumed
/// after a restart like any other (028 review S4). The caller refuses a live recording.
pub fn queue_rerun(store: &Store, cfg: &Config, id: &str) -> Result<MeetingMeta> {
    let imported = store.load(id)?.meta.imported_from.is_some();
    queue_graph(store, id, &rerun_graph(cfg, imported, false), |m| {
        m.finished = true;
        m.rerun = true;
    })
}

/// Retranscribe a stored meeting on this thread (the CLI): the re-run graph, inline.
pub fn retranscribe(store: &Store, cfg: &Config, id: &str, progress: &dyn Fn(Step, f64)) -> Result<ChainReport> {
    queue_rerun(store, cfg, id)?;
    run_report(store, cfg, id, progress)
}

/// Run the queued graph inline and report on it; a per-track transcript that was skipped ends
/// it, as before spec 028 (the live transcript is kept).
fn run_report(store: &Store, cfg: &Config, id: &str, progress: &dyn Fn(Step, f64)) -> Result<ChainReport> {
    let models = Models::new();
    let cancel = AtomicBool::new(false);
    let t0 = Instant::now();
    let mut tracks_s = 0.0;
    let mut report = Report::default();
    for step in queued_steps(&store.load(id)?.meta) {
        let p = |f: f64| progress(step, f);
        let ctx = StepCtx { cancel: &cancel, progress: &p, models: &models };
        let outcome = match run_step(store, cfg, id, step, &ctx).and_then(|o| record_outcome(store, id, step, &o).map(|_| o)) {
            Ok(o) => o,
            Err(e) => {
                abandon(store, id)?;
                return Err(e.context(format!("step {}", step.id())));
            }
        };
        report.note(store, id, step, &outcome);
        if step == Step::Merge {
            tracks_s = t0.elapsed().as_secs_f64();
            // A skipped per-track transcript ends the run, as before spec 028.
            if let Outcome::Skipped(why) = outcome {
                abandon(store, id)?;
                anyhow::bail!(why);
            }
        }
    }
    let lines = store.source_transcript(id, crate::model::TranscriptSource::Tracks).unwrap_or_default();
    let you = lines.iter().filter(|s| s.track == crate::model::Track::You).count();
    let (speakers, notes) = report.finish();
    let processed = store.load(id)?.meta.processed;
    let tracks = TrackCounts { you, call: lines.len() - you, took_s: tracks_s };
    anyhow::ensure!(processed, "You {}, Call {}, tracks {:.1}s: speakers {speakers}, notes {notes}", tracks.you, tracks.call, tracks.took_s);
    Ok(ChainReport { tracks, speakers, notes })
}

/// Import a recording on this thread (the CLI): the import graph, inline.
pub fn run_import(store: &Store, cfg: &Config, id: &str, src: &std::path::Path, progress: &dyn Fn(Step, f64)) -> Result<()> {
    let src = src.canonicalize().unwrap_or_else(|_| src.to_path_buf());
    queue_graph(store, id, &rerun_graph(cfg, true, true), |m| {
        m.import_source = Some(src.display().to_string());
        m.finished = true;
    })?;
    run_report(store, cfg, id, progress).map(|_| ())
}

/// After choosing another base transcript (`fofoca-cli transcript use`): speakers and notes
/// again, inline, without touching the audio.
pub fn finish_transcript(store: &Store, cfg: &Config, id: &str) -> Result<(String, String)> {
    store.clear_transcript_results(id)?;
    let mut steps = Vec::new();
    if cfg.workflow.speakers_after {
        steps.extend([Step::Diarize, Step::Speakers]);
    }
    if cfg.workflow.notes_after {
        steps.push(Step::Notes);
    }
    queue_graph(store, id, &steps, |_| {})?;
    let mut report = Report::default();
    run_queued(store, cfg, id, &Models::new(), &|_, _| {}, &mut |step, o| report.note(store, id, step, o))?;
    let (speakers, notes) = report.finish();
    anyhow::ensure!(store.load(id)?.meta.processed, "Speakers {speakers}, notes {notes}");
    Ok((speakers, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Segment, StartInfo, Track};
    use crate::whisper::approx_words;

    fn temp_store(name: &str) -> (Store, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("fofoca-pipeline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        (Store::new(&root).unwrap(), root)
    }

    #[test]
    fn graphs_follow_the_settings() {
        let mut cfg = Config::default();
        use Step::*;
        assert_eq!(after_call_graph(&cfg, true), [TrackCall, TrackYou, Merge, Diarize, Speakers, Notes, Retention]);
        assert_eq!(after_call_graph(&cfg, false), [TrackCall, TrackYou, Merge, Diarize, Speakers, Retention], "Stop without a summary");
        cfg.workflow.transcript_after = false;
        cfg.workflow.speakers_after = false;
        assert_eq!(after_call_graph(&cfg, true), [Notes, Retention]);
        cfg.workflow.live_transcript = false; // record only: the tracks are the transcript
        assert_eq!(after_call_graph(&cfg, true), [TrackCall, TrackYou, Merge, Notes, Retention]);
        assert_eq!(rerun_graph(&cfg, true, true), [Convert, TrackCall, Merge, Notes, Retention], "the toggle doesn't apply to a re-run");
        for s in Step::ALL {
            assert_eq!(Step::parse(s.id()), Some(s));
            for n in s.needs() {
                assert!(n < &s, "{s:?} comes after what it needs");
            }
        }
    }

    #[test]
    fn outcomes_move_steps_and_settle_processed() {
        let (store, root) = temp_store("outcomes");
        let id = store.create(&StartInfo::default()).unwrap().id;
        store.update_meta(&id, |m| m.steps_done = vec!["speakers".into(), "older".into()]).unwrap();
        let m = queue_graph(&store, &id, &[Step::Diarize, Step::Speakers, Step::Retention], |m| m.finished = true).unwrap();
        assert_eq!(m.queued, ["diarize", "speakers", "retention"]);
        assert_eq!(m.steps_done, ["older"], "the graph's steps are run again");
        assert!(m.finished && !m.processed && m.queued_at.is_some());
        record_outcome(&store, &id, Step::Diarize, &Outcome::Done(None)).unwrap();
        let m = record_outcome(&store, &id, Step::Speakers, &Outcome::Done(None)).unwrap();
        assert!(m.processed, "only retention is left and nothing was skipped");
        let m = record_outcome(&store, &id, Step::Retention, &Outcome::Done(None)).unwrap();
        assert!(m.queued.is_empty() && m.queued_at.is_none() && m.processed);

        queue_graph(&store, &id, &[Step::Notes, Step::Retention], |_| {}).unwrap();
        let m = record_outcome(&store, &id, Step::Notes, &Outcome::Skipped("too few words".into())).unwrap();
        assert_eq!(m.skipped, ["notes"]);
        assert!(!m.processed, "a skipped step leaves the meeting unprocessed");
        assert_eq!(queue_graph(&store, &id, &[Step::Retention], |_| {}).unwrap().skipped, Vec::<String>::new());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn speakers_step_is_atomic_and_repeatable() {
        let (store, root) = temp_store("speakers");
        let id = store.create(&StartInfo::default()).unwrap().id;
        for (i, track) in [Track::You, Track::Call, Track::Call].into_iter().enumerate() {
            let (start, end) = (i as f64 * 4.0, i as f64 * 4.0 + 3.0);
            let text = "an invented line".to_string();
            store.append_segment(&id, &Segment { start, end, words: approx_words(start, end, &text), text, track, speaker: None }).unwrap();
        }
        assert!(matches!(speakers_step(&store, &id).unwrap(), Outcome::Skipped(_)), "no turns yet");
        let turns = vec![diarize::Turn { start: 4.0, end: 7.0, speaker: 1 }, diarize::Turn { start: 8.0, end: 11.0, speaker: 2 }];
        // a failed write of the turns leaves no file, so speakers still has nothing to read
        std::fs::create_dir_all(store.dir(&id).join("turns.json.tmp")).unwrap();
        assert!(store.write_atomic(&id, TURNS_FILE, &serde_json::to_vec(&turns).unwrap()).is_err());
        assert!(matches!(speakers_step(&store, &id).unwrap(), Outcome::Skipped(_)));
        std::fs::remove_dir_all(store.dir(&id).join("turns.json.tmp")).unwrap();
        store.write_atomic(&id, TURNS_FILE, &serde_json::to_vec(&turns).unwrap()).unwrap();
        assert_eq!(speakers_step(&store, &id).unwrap(), Outcome::Done(None));
        let first = store.load(&id).unwrap();
        assert_eq!(speakers_step(&store, &id).unwrap(), Outcome::Done(None));
        let again = store.load(&id).unwrap();
        assert_eq!(first.segments, again.segments, "a re-run gives the same transcript");
        assert_eq!(first.speakers, again.speakers);
        assert_eq!(again.speakers.len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn notes_with_too_few_words_are_done_and_retention_follows_processed() {
        let (store, root) = temp_store("notes");
        let id = store.create(&StartInfo::default()).unwrap().id;
        let cancel = AtomicBool::new(false);
        let models = Models::new();
        let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models };
        let cfg = Config::default();
        let few = run_step(&store, &cfg, &id, Step::Notes, &ctx).unwrap();
        assert!(matches!(few, Outcome::Done(Some(_))), "too few words is done, not skipped (spec 011)");
        assert!(models.loaded().is_none(), "no model was loaded for nothing");
        std::fs::write(store.dir(&id).join("system.wav"), audio::wav_bytes(&[0; 160])).unwrap();
        let mut policy = cfg.clone();
        policy.audio.keep = crate::config::KeepAudio::AfterProcessing;
        queue_graph(&store, &id, &[Step::Notes, Step::Retention], |m| m.finished = true).unwrap();
        assert!(record_outcome(&store, &id, Step::Notes, &few).unwrap().processed, "#53 review S4");
        queue_graph(&store, &id, &[Step::Notes, Step::Retention], |_| {}).unwrap();
        record_outcome(&store, &id, Step::Notes, &Outcome::Skipped("models missing".into())).unwrap();
        assert_eq!(run_step(&store, &policy, &id, Step::Retention, &ctx).unwrap(), Outcome::Done(None));
        assert!(store.dir(&id).join("system.wav").exists(), "kept: a step was skipped");
        queue_graph(&store, &id, &[Step::Retention], |_| {}).unwrap();
        assert!(matches!(run_step(&store, &policy, &id, Step::Retention, &ctx).unwrap(), Outcome::Done(Some(_))));
        assert!(!store.dir(&id).join("system.wav").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #53 re-review S5: a skipped `merge` ends an explicit re-run in the same write, but not an
    /// after-call graph (it goes on with the live transcript); a new graph forgets the marker.
    /// `speakers` ignores an older `turns.json` when this run's `diarize` was skipped.
    #[test]
    fn a_skipped_merge_stops_a_rerun_and_speakers_ignore_old_turns() {
        let (store, root) = temp_store("rerun-merge");
        let id = store.create(&StartInfo::default()).unwrap().id;
        let skip = Outcome::Skipped("no speech".into());
        let m = queue_rerun(&store, &Config::default(), &id).unwrap();
        assert!(m.rerun && m.finished);
        let m = record_outcome(&store, &id, Step::Merge, &skip).unwrap();
        assert!(m.queued.is_empty() && !m.processed && m.queued_at.is_none(), "{:?}", m.queued);

        let m = queue_graph(&store, &id, &[Step::Merge, Step::Notes, Step::Retention], |m| m.finished = true).unwrap();
        assert!(!m.rerun, "an after-call graph");
        assert_eq!(record_outcome(&store, &id, Step::Merge, &skip).unwrap().queued, ["notes", "retention"]);

        store.write_atomic(&id, TURNS_FILE, b"[]").unwrap(); // an older run's turns
        queue_graph(&store, &id, &[Step::Diarize, Step::Speakers], |_| {}).unwrap();
        record_outcome(&store, &id, Step::Diarize, &Outcome::Skipped("models missing".into())).unwrap();
        assert!(matches!(speakers_step(&store, &id).unwrap(), Outcome::Skipped(_)));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_retranscribe_without_audio_fails_as_before_and_drops_its_graph() {
        let (store, root) = temp_store("rerun");
        let id = store.create(&StartInfo::default()).unwrap().id;
        store.update_meta(&id, |m| m.finished = true).unwrap();
        let err = retranscribe(&store, &Config::default(), &id, &|_, _| {}).err().unwrap();
        assert!(format!("{err:#}").contains("audio is no longer stored"), "{err:#}");
        let m = store.load(&id).unwrap().meta;
        assert!(m.queued.is_empty(), "the app won't pick up a graph the CLI gave up on");
        assert!(!m.processed);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_ffmpeg_leaves_no_file() {
        if std::process::Command::new("ffmpeg").arg("-version").output().is_err() {
            return; // ffmpeg not installed here
        }
        let (store, root) = temp_store("convert");
        let id = store.create(&StartInfo { imported_from: Some("memo.ogg".into()), ..Default::default() }).unwrap().id;
        let src = root.join("memo.wav");
        std::fs::write(&src, audio::wav_bytes(&vec![0; 16000])).unwrap();
        store.update_meta(&id, |m| m.import_source = Some(src.display().to_string())).unwrap();
        let cancel = AtomicBool::new(true);
        let models = Models::new();
        let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models };
        assert!(run_step(&store, &Config::default(), &id, Step::Convert, &ctx).is_err());
        assert!(!store.dir(&id).join("system.wav").exists() && !store.dir(&id).join("system.wav.tmp").exists());
        cancel.store(false, Ordering::SeqCst);
        assert_eq!(run_step(&store, &Config::default(), &id, Step::Convert, &ctx).unwrap(), Outcome::Done(None));
        assert!((store.load(&id).unwrap().meta.duration_s - 1.0).abs() < 0.05);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #53 review S3: two imports of files with the same name, cut by a quit before conversion,
    /// each convert their own file on the next run; the full path goes once converted.
    #[test]
    fn imports_cut_before_conversion_convert_their_own_same_named_files() {
        if std::process::Command::new("ffmpeg").arg("-version").output().is_err() {
            return; // ffmpeg not installed here
        }
        let (store, root) = temp_store("same-name");
        let mut ids = Vec::new();
        for (folder, seconds) in [("a", 1usize), ("b", 2)] {
            let src = root.join(folder).join("call.wav");
            std::fs::create_dir_all(src.parent().unwrap()).unwrap();
            std::fs::write(&src, audio::wav_bytes(&vec![0; 16000 * seconds])).unwrap();
            let id = store.create(&StartInfo { imported_from: Some("call.wav".into()), ..Default::default() }).unwrap().id;
            // What the import command writes, in one write, before anything runs.
            queue_graph(&store, &id, &[Step::Convert], |m| {
                m.import_source = Some(src.display().to_string());
                m.finished = true;
            })
            .unwrap();
            ids.push((id, seconds as f64));
        }
        // The app quit here; the next run finds both still queued.
        for (id, seconds) in &ids {
            let m = store.load(id).unwrap().meta;
            assert!(m.finished && m.queued == ["convert"] && m.import_source.is_some());
            // The boundary: the convert outcome's own write drops the path.
            let models = Models::new();
            let cancel = AtomicBool::new(false);
            let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models };
            let outcome = run_step(&store, &Config::default(), id, Step::Convert, &ctx).unwrap();
            assert!(store.load(id).unwrap().meta.import_source.is_some(), "kept until the outcome is written");
            let written = write_outcome(&store, id, Step::Convert, &outcome).unwrap();
            assert!(written.import_source.is_none() && written.queued.is_empty(), "one write");
            let m = store.load(id).unwrap().meta;
            assert!((m.duration_s - seconds).abs() < 0.05, "{id} converted its own file: {}", m.duration_s);
            assert!(m.import_source.is_none(), "the full path is dropped once converted");
            assert_eq!(m.imported_from.as_deref(), Some("call.wav"));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Runs the real models. `FOFOCA_DIAR_WAV=<16 kHz mono wav> cargo test -- --ignored speakers_step`
    /// (pyannote-rs' public `6_speakers.wav` works); models from the default config paths.
    #[test]
    #[ignore]
    fn speakers_step_on_a_real_recording() {
        let wav = std::env::var("FOFOCA_DIAR_WAV").expect("set FOFOCA_DIAR_WAV");
        let (store, root) = temp_store("diar");
        let meta = store.create(&StartInfo { title: "diar".into(), ..Default::default() }).unwrap();
        std::fs::copy(&wav, store.dir(&meta.id).join("system.wav")).unwrap();
        let secs = audio::read_wav(std::path::Path::new(&wav)).unwrap().len() as f64 / audio::SAMPLE_RATE as f64;
        // a fake live transcript: one 5 s Call line after another
        let mut t = 0.0;
        while t < secs {
            let end = (t + 5.0).min(secs);
            let text = "palavra ".repeat(10);
            let seg = Segment { start: t, end, words: approx_words(t, end, &text), text, track: Track::Call, speaker: None };
            store.append_segment(&meta.id, &seg).unwrap();
            t = end;
        }
        let before = store.load(&meta.id).unwrap().segments.len();
        let cfg = Config::default();
        match separate_speakers(&store, &cfg, &meta.id).unwrap() {
            StepResult::Done { speakers, took_s } => {
                let m = store.load(&meta.id).unwrap();
                eprintln!("{speakers} voices in {took_s:.1}s; {before} lines -> {}", m.segments.len());
                assert!(speakers >= 2, "a multi-speaker file has more than one voice");
                assert!(m.segments.iter().all(|s| s.speaker.is_some()));
                assert!(m.meta.steps_done.contains(&STEP_SPEAKERS.to_string()));
                assert_eq!(store.live_transcript(&meta.id).unwrap().len(), before);
            }
            StepResult::Skipped(msg) => panic!("skipped: {msg}"),
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
