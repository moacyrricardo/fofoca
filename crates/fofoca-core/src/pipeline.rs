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
use crate::model::{MeetingMeta, Segment};
use crate::servers::{Kind, ModelServer};
use crate::store::Store;
use crate::{audio, diarize, speakers};

mod tracks;
pub use tracks::*;

pub const STEP_SPEAKERS: &str = "speakers";
pub const STEP_NOTES: &str = "notes";
/// Voice turns found by `diarize`, read by `speakers`.
pub const TURNS_FILE: &str = "turns.json";

/// What `diarize` found: the call track's turns and, when the meeting separates the mic too
/// (spec 025), the mic track's, each found on its own. `mic_off` says why the mic was asked for
/// but couldn't be separated: `speakers` then turns the meeting's mic choice off.
#[derive(serde::Serialize, serde::Deserialize, Default)]
pub struct Turns {
    pub call: Vec<diarize::Turn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic: Option<Vec<diarize::Turn>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_off: Option<String>,
}

/// Where a graph's `diarize` leaves its turns for its own `speakers`: under the run's number, so
/// a dropped or replaced run never touches the published `turns.json` (spec 028, D8). Outside a
/// graph (the Speakers tab, the CLI) the turns go straight to `turns.json`.
fn turns_file(graph: Option<u64>) -> String {
    graph.map_or_else(|| TURNS_FILE.to_string(), |g| format!("turns.{g}.json"))
}

/// One step of a meeting's processing graph (spec 028, D3). The order of [`Step::ALL`] is a
/// valid running order: every step comes after the steps it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// ffmpeg: an imported file → `system.wav`.
    Convert,
    /// The stop scan of spec 027: the screenshots taken during the call are matched to the
    /// meeting. Light file work, after-call graphs only.
    Screenshots,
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
    pub const ALL: [Step; 9] = [Step::Convert, Step::Screenshots, Step::TrackCall, Step::TrackYou, Step::Merge, Step::Diarize, Step::Speakers, Step::Notes, Step::Retention];

    /// The id stored in `meta.json` and shown in the UI.
    pub fn id(self) -> &'static str {
        match self {
            Step::Convert => "convert",
            Step::Screenshots => "screenshots",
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
            Convert | Screenshots => &[],
            TrackCall | TrackYou | Diarize => &[Convert],
            Merge => &[Convert, TrackCall, TrackYou],
            Speakers => &[Convert, TrackCall, TrackYou, Merge, Diarize],
            Notes => &[Convert, TrackCall, TrackYou, Merge, Diarize, Speakers],
            Retention => &[Convert, Screenshots, TrackCall, TrackYou, Merge, Diarize, Speakers, Notes],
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
        // A manual success replaces an earlier skip of the same step (spec 028, D8).
        m.skipped.retain(|s| s != step);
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
        m.graph += 1;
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

/// [`record_outcome`] for a step started for graph `graph` (the scheduler). `None` when that run
/// is over: the graph was replaced or dropped, or the step is no longer queued. Then nothing is
/// recorded and the run's own turns file is removed. When `speakers` is recorded, its run's
/// turns become `turns.json` in the same write.
pub fn record_run_outcome(store: &Store, id: &str, step: Step, outcome: &Outcome, graph: u64) -> Result<Option<MeetingMeta>> {
    let run_turns = store.dir(id).join(turns_file(Some(graph)));
    let mut current = false;
    let mut publish: Result<()> = Ok(());
    store.update_meta(id, |m| {
        current = m.graph == graph && m.queued.iter().any(|q| q == step.id());
        if !current {
            return;
        }
        if step == Step::Speakers && matches!(outcome, Outcome::Done(_)) && run_turns.exists() {
            publish = std::fs::rename(&run_turns, store.dir(id).join(TURNS_FILE)).context("publishing turns.json");
            if publish.is_err() {
                return;
            }
        }
        apply_outcome(m, step, outcome);
    })?;
    publish?;
    if !current {
        if step == Step::Diarize {
            let _ = std::fs::remove_file(&run_turns);
        }
        return Ok(None);
    }
    let meta = store.load(id)?.meta;
    if step == Step::Merge {
        tracks::remove_track_files(store, id);
        // A re-run that stopped here: its turns are never published.
        if meta.queued.is_empty() {
            let _ = std::fs::remove_file(&run_turns);
        }
    }
    Ok(Some(meta))
}

fn write_outcome(store: &Store, id: &str, step: Step, outcome: &Outcome) -> Result<MeetingMeta> {
    store.update_meta(id, |m| apply_outcome(m, step, outcome))
}

fn apply_outcome(m: &mut MeetingMeta, step: Step, outcome: &Outcome) {
    let sid = step.id().to_string();
    {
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
    }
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
    /// The graph this step was started for, when the scheduler runs it (spec 028, D8).
    pub graph: Option<u64>,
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
        Step::Screenshots => screenshots_step(store, cfg, id),
        Step::TrackCall => run_track(store, cfg, id, crate::model::Track::Call, ctx),
        Step::TrackYou => run_track(store, cfg, id, crate::model::Track::You, ctx),
        Step::Merge => run_merge(store, id),
        Step::Diarize => diarize_step(store, cfg, id, ctx),
        Step::Speakers => speakers_step(store, id, ctx.graph),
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
    let dir = store.dir(id);
    let call_wav = dir.join("system.wav");
    if !call_wav.exists() {
        return Ok(Outcome::Skipped("Speaker separation skipped: the call audio is no longer stored.".into()));
    }
    if !dc.segmentation_model.exists() || !dc.embedding_model.exists() {
        return Ok(Outcome::Skipped(format!(
            "Speaker separation skipped: models not found in {}.",
            dc.segmentation_model.parent().map(|p| p.display().to_string()).unwrap_or_default()
        )));
    }
    // Spec 025: the mic track too when the meeting asks for it. Asked for but gone (or an
    // import): the call is still separated and `speakers` turns the mic off, saying why.
    let mut turns = Turns::default();
    let mut mic_wav = None;
    if store.load(id)?.meta.separate_mic {
        match mic_unavailable(store, id)? {
            Some(why) => turns.mic_off = Some(why.to_string()),
            None => mic_wav = Some(dir.join("mic.wav")),
        }
    }
    // No speaker cap: the attendee-based one was unreliable and its floor of 4 hid bad clustering
    // (spec 022). Small clusters are folded instead.
    let opts = diarize::Options { threshold: dc.threshold, max_speakers: None, min_cluster_s: diarize::MIN_CLUSTER_S };
    let turns_of = |wav: &std::path::Path| -> Result<Vec<diarize::Turn>> {
        let samples = audio::read_wav(wav)?;
        ctx.check()?;
        diarize::separate_cancellable(&samples, &dc.segmentation_model, &dc.embedding_model, &opts, ctx.cancel)
    };
    // Spec 021: turns come in track-file time; the transcript is in meeting time.
    let maps = store.time_maps(id)?;
    turns.call = turns_to_meeting(turns_of(&call_wav)?, &maps.call);
    // Each track on its own: they hold different people, so no voice is matched across them.
    turns.mic = mic_wav.as_deref().map(turns_of).transpose()?.map(|t| turns_to_meeting(t, &maps.mic));
    store.write_atomic(id, &turns_file(ctx.graph), &serde_json::to_vec(&turns)?)?;
    Ok(Outcome::Done(None))
}

/// Put the voices found by `diarize` on the transcript, both tracks' (spec 025). Re-running
/// starts again from the selected base transcript; names already given to `s1`, `m1`, … are
/// kept by key. With the mic off, the mic voices aren't on the new lines, so the roster drops
/// them and their names.
fn speakers_step(store: &Store, id: &str, graph: Option<u64>) -> Result<Outcome> {
    // In a graph, an older `turns.json` isn't this run's when its diarization was skipped. A
    // manual run (no graph) has just written its own.
    if graph.is_some() && store.load(id)?.meta.skipped.iter().any(|s| s == Step::Diarize.id()) {
        return Ok(Outcome::Skipped("Speaker separation skipped: no voice turns were found.".into()));
    }
    let Some(turns) = read_turns(store, id, graph)? else {
        return Ok(Outcome::Skipped("Speaker separation skipped: no voice turns were found.".into()));
    };
    let segments = speakers::assign(&store.base_transcript(id)?, &turns.call, turns.mic.as_deref());
    let roster = speakers::roster(&segments, &store.speakers(id));
    publish_speakers(store, id, &segments, &roster, turns.mic_off.is_some())?;
    Ok(Outcome::Done(turns.mic_off.map(|why| format!("Mic not separated: {why}."))))
}

fn read_turns(store: &Store, id: &str, graph: Option<u64>) -> Result<Option<Turns>> {
    let path = store.dir(id).join(turns_file(graph));
    if !path.is_file() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&std::fs::read(&path)?).context("reading turns.json")?))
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

/// Spec 027's stop scan, with the screenshot setting as it is now (027 D5: off, nothing is read).
/// An error is a notice, as it was in the session: the step is done, and it holds neither
/// retention nor `processed`. The scan on opening the meeting tries again.
fn screenshots_step(store: &Store, cfg: &Config, id: &str) -> Result<Outcome> {
    let settings = || cfg.screenshots.clone();
    Ok(match crate::screenshots::scan_at_stop(store, &settings, id, chrono::Local::now().fixed_offset()) {
        Ok(_) => Outcome::Done(None),
        Err(e) => Outcome::Done(Some(format!("Couldn't match the screenshots: {e:#}"))),
    })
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
        let ctx = StepCtx { cancel: &cancel, progress: &p, models, graph: None };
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

/// "2 voices on the call" / "2 voices on the call, 3 on the mic" — counts only, never names.
pub fn voice_counts(call: usize, mic: Option<usize>) -> String {
    let call = format!("{call} voice{} on the call", if call == 1 { "" } else { "s" });
    match mic {
        Some(n) => format!("{call}, {n} on the mic"),
        None => call,
    }
}

/// Why the mic track of a meeting can't be separated, if it can't: an import has no mic track,
/// and the mic audio may have been deleted (spec 011).
fn mic_unavailable(store: &Store, id: &str) -> Result<Option<&'static str>> {
    if store.load(id)?.meta.imported_from.is_some() {
        return Ok(Some("an imported recording has no mic track"));
    }
    if !store.dir(id).join("mic.wav").is_file() {
        return Ok(Some("the mic audio is no longer stored"));
    }
    Ok(None)
}

/// Save whether a meeting separates the voices on the mic track too (spec 025). Turning it on
/// needs the mic audio. Turning it off needs no audio: the mic voices and their names are dropped
/// at once and the mic lines are You again. Callers run [`separate_speakers`] next when the audio
/// is there.
pub fn set_separate_mic(store: &Store, id: &str, on: bool) -> Result<()> {
    if on {
        if let Some(why) = mic_unavailable(store, id)? {
            anyhow::bail!("Can't separate the voices on the mic: {why}.");
        }
        store.update_meta(id, |m| m.separate_mic = true)?;
    } else {
        // The choice first, then the cleanup: if a write fails partway, the mic is already off and
        // the names are still there, and repeating this finishes the job. Never the other way
        // round (names gone while the mic still says on).
        store.update_meta(id, |m| m.separate_mic = false)?;
        drop_mic_voices(store, id)?;
    }
    Ok(())
}

/// Put the mic lines back on You and forget the mic voices (`m…` keys) and their names. Call
/// voices and their names are untouched. Safe to repeat: the speaker list is cleaned even when no
/// line carries a mic key any more (e.g. after `transcript use live`), and a retry after a failure
/// finishes the job.
fn drop_mic_voices(store: &Store, id: &str) -> Result<()> {
    let segments = store.load(id)?.segments;
    if segments.iter().any(|s| s.speaker.as_deref().is_some_and(speakers::is_mic_key)) {
        let segments: Vec<Segment> = segments
            .into_iter()
            .map(|s| match s.speaker.as_deref() {
                Some(k) if speakers::is_mic_key(k) => Segment { speaker: Some(speakers::YOU.into()), ..s },
                _ => s,
            })
            .collect();
        store.replace_transcript(id, &segments)?;
    }
    let mut roster = store.speakers(id);
    let before = roster.len();
    roster.retain(|k, _| !speakers::is_mic_key(k));
    if roster.len() != before {
        store.save_speakers(id, &roster)?;
    }
    Ok(())
}

/// Write a speakers run's result. Each file is replaced atomically; the order makes a failure at
/// any point recoverable by running again:
/// 1. the mic choice, when the run turns it off: if this fails, nothing has changed;
/// 2. the transcript, then 3. the speaker list: these drop the mic voices and their names, so they
///    only happen once the choice already says off (never names gone while it still says on).
///
/// The step mark is the caller's: the `speakers` step's recorded outcome, or `mark_done` after a
/// manual run. A failure after 1 leaves the mic off with the old lines and names, which the next
/// run (mic off) replaces the same way.
fn publish_speakers(store: &Store, id: &str, segments: &[Segment], roster: &std::collections::BTreeMap<String, crate::model::SpeakerInfo>, turn_mic_off: bool) -> Result<()> {
    if turn_mic_off {
        store.update_meta(id, |m| m.separate_mic = false)?;
    }
    store.replace_transcript(id, segments)?;
    store.save_speakers(id, roster)
}

pub enum StepResult {
    /// Voices found per track: `mic` is `None` when the mic track isn't separated (spec 025).
    /// `note` says why the mic wasn't separated although the meeting asked for it.
    Done { call: usize, mic: Option<usize>, took_s: f64, note: Option<String> },
    /// Nothing to do or not possible right now — the message says why (shown as a notice).
    Skipped(String),
}

/// Voices per track on the meeting now: the mic's only when it is separated (spec 025).
fn voices_now(store: &Store, id: &str) -> Result<(usize, Option<usize>)> {
    let roster = store.speakers(id);
    let count = |prefix: &str| roster.keys().filter(|k| k.starts_with(prefix)).count();
    let mic = store.load(id)?.meta.separate_mic.then(|| count(speakers::MIC_PREFIX));
    Ok((count(speakers::CALL_PREFIX), mic))
}

/// Move diarization turns from a track's file time to meeting time through its map (spec 021).
pub fn turns_to_meeting(turns: Vec<diarize::Turn>, map: &crate::timing::TimeMap) -> Vec<diarize::Turn> {
    turns.into_iter().map(|t| diarize::Turn { start: map.to_meeting(t.start), end: map.to_meeting(t.end), ..t }).collect()
}

/// Separate the voices on the call track (CPU), and on the mic track too when the meeting asks
/// for it (spec 025), and put them on the transcript, as one call (the Speakers tab,
/// `fofoca-cli diarize`): `diarize` then `speakers`, outside any graph. Nothing is changed
/// until the call has been separated: a failed run leaves the mic choice and the names as they
/// were.
pub fn separate_speakers(store: &Store, cfg: &Config, id: &str) -> Result<StepResult> {
    let t0 = Instant::now();
    let cancel = AtomicBool::new(false);
    let models = Models::new();
    let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
    let mut note = None;
    for step in [Step::Diarize, Step::Speakers] {
        match run_step(store, cfg, id, step, &ctx)? {
            Outcome::Skipped(why) => return Ok(StepResult::Skipped(why)),
            Outcome::Done(_) if step == Step::Diarize => {
                note = read_turns(store, id, None)?.and_then(|t| t.mic_off).map(|why| format!("mic not separated: {why}"));
                mark_done(store, id, step.id())?
            }
            Outcome::Done(_) => mark_done(store, id, step.id())?,
        }
    }
    let (call, mic) = voices_now(store, id)?;
    Ok(StepResult::Done { call, mic, took_s: t0.elapsed().as_secs_f64(), note })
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
            Outcome::Done(note) if step == Step::Speakers => {
                let (call, mic) = voices_now(store, id).unwrap_or_default();
                let counts = voice_counts(call, mic);
                note.as_ref().map_or(counts.clone(), |n| format!("{counts} ({n})"))
            }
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
        let ctx = StepCtx { cancel: &cancel, progress: &p, models: &models, graph: None };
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
    use crate::model::{Segment, SpeakerInfo, StartInfo, Track};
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
        assert!(matches!(speakers_step(&store, &id, None).unwrap(), Outcome::Skipped(_)), "no turns yet");
        let turns = Turns { call: vec![diarize::Turn { start: 4.0, end: 7.0, speaker: 1 }, diarize::Turn { start: 8.0, end: 11.0, speaker: 2 }], ..Default::default() };
        // a failed write of the turns leaves no file, so speakers still has nothing to read
        std::fs::create_dir_all(store.dir(&id).join("turns.json.tmp")).unwrap();
        assert!(store.write_atomic(&id, TURNS_FILE, &serde_json::to_vec(&turns).unwrap()).is_err());
        assert!(matches!(speakers_step(&store, &id, None).unwrap(), Outcome::Skipped(_)));
        std::fs::remove_dir_all(store.dir(&id).join("turns.json.tmp")).unwrap();
        store.write_atomic(&id, TURNS_FILE, &serde_json::to_vec(&turns).unwrap()).unwrap();
        assert_eq!(speakers_step(&store, &id, None).unwrap(), Outcome::Done(None));
        let first = store.load(&id).unwrap();
        assert_eq!(speakers_step(&store, &id, None).unwrap(), Outcome::Done(None));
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
        let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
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

    fn scratch(name: &str) -> (std::path::PathBuf, Store) {
        let root = std::env::temp_dir().join(format!("fofoca-pipeline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root).unwrap();
        (root, store)
    }

    fn meeting_with(store: &Store, imported: bool, mic_wav: bool) -> String {
        let meta = store.create(&StartInfo { title: "room".into(), ..Default::default() }).unwrap();
        std::fs::write(store.dir(&meta.id).join("system.wav"), b"").unwrap();
        if mic_wav {
            std::fs::write(store.dir(&meta.id).join("mic.wav"), b"").unwrap();
        }
        if imported {
            store.update_meta(&meta.id, |m| m.imported_from = Some("memo.m4a".into())).unwrap();
        }
        meta.id
    }

    fn line(start: f64, track: Track, speaker: &str) -> Segment {
        Segment { start, end: start + 1.0, words: vec![], text: "oi".into(), track, speaker: Some(speaker.into()) }
    }

    #[test]
    fn speaker_turns_mapped_through_the_call_map_land_on_the_right_lines() {
        use crate::timing::TimeMap;
        // the call lost 5 s at minute 1; the transcript is already in meeting time
        let call = TimeMap::from_anchors(&[(0.0, 0), (60.0, 960_000), (65.0, 960_000), (300.0, 4_720_000)], 16_000);
        let lines = vec![
            Segment { speaker: None, ..line(70.0, Track::Call, "") },
            Segment { speaker: None, ..line(80.0, Track::Call, "") },
        ];
        // in file time: speaker 1 at 64.5–66, speaker 2 at 74.5–76
        let turns = vec![diarize::Turn { start: 64.5, end: 66.0, speaker: 1 }, diarize::Turn { start: 74.5, end: 76.0, speaker: 2 }];
        let mapped = speakers::assign(&lines, &turns_to_meeting(turns.clone(), &call), None);
        assert_eq!(mapped.iter().map(|s| s.speaker.clone().unwrap()).collect::<Vec<_>>(), ["s1", "s2"]);
        let unmapped = speakers::assign(&lines, &turns, None);
        assert_ne!(unmapped.iter().map(|s| s.speaker.clone()).collect::<Vec<_>>(), mapped.iter().map(|s| s.speaker.clone()).collect::<Vec<_>>());
    }

    #[test]
    fn the_mic_flag_needs_mic_audio_and_is_never_saved_without_it() {
        let (root, store) = scratch("nomic");
        for (imported, mic_wav, why) in [(false, false, "no longer stored"), (true, false, "imported"), (true, true, "imported")] {
            let id = meeting_with(&store, imported, mic_wav);
            let err = set_separate_mic(&store, &id, true).unwrap_err().to_string();
            assert!(err.contains(why), "{err}");
            assert!(!store.load(&id).unwrap().meta.separate_mic, "flag saved although refused");
        }
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        assert!(store.load(&id).unwrap().meta.separate_mic);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn turning_the_mic_off_needs_no_audio_and_keeps_call_names() {
        let (root, store) = scratch("off");
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        let segs = [line(0.0, Track::Call, "s1"), line(1.0, Track::You, "m1"), line(2.0, Track::You, "m2")];
        store.replace_transcript(&id, &segs).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia")), ("m2".to_string(), SpeakerInfo::default())].into()).unwrap();
        // the audio is gone (retention, spec 011): turning off must still work
        for f in ["mic.wav", "system.wav"] {
            std::fs::remove_file(store.dir(&id).join(f)).unwrap();
        }
        set_separate_mic(&store, &id, false).unwrap();
        let m = store.load(&id).unwrap();
        assert!(!m.meta.separate_mic);
        let who: Vec<_> = m.segments.iter().map(|s| s.speaker.as_deref().unwrap()).collect();
        assert_eq!(who, ["s1", speakers::YOU, speakers::YOU]);
        assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
        assert_eq!(m.speakers["s1"].name.as_deref(), Some("Ana"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn turning_the_mic_off_drops_mic_names_even_with_no_mic_lines_left() {
        let (root, store) = scratch("off-nolines");
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        // the transcript was switched back to lines without mic voices (e.g. `transcript use live`)
        store.replace_transcript(&id, &[line(0.0, Track::Call, "s1"), line(1.0, Track::You, speakers::YOU)]).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia"))].into()).unwrap();
        for _ in 0..2 {
            // the second run is a retry: same result, no error
            set_separate_mic(&store, &id, false).unwrap();
            let m = store.load(&id).unwrap();
            assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
            assert_eq!(m.speakers["s1"].name.as_deref(), Some("Ana"));
            assert!(!m.meta.separate_mic);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_run_with_the_mic_gone_changes_nothing() {
        let (root, store) = scratch("fail-gone");
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        let segs = [line(0.0, Track::Call, "s1"), line(1.0, Track::You, "m1")];
        store.replace_transcript(&id, &segs).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia"))].into()).unwrap();
        std::fs::remove_file(store.dir(&id).join("mic.wav")).unwrap();
        // models "present" (only their existence is checked before decoding); system.wav is empty,
        // so decoding the call fails
        let mut cfg = Config::default();
        for (field, name) in [(&mut cfg.diarization.segmentation_model, "seg.onnx"), (&mut cfg.diarization.embedding_model, "emb.onnx")] {
            *field = root.join(name);
            std::fs::write(&*field, b"").unwrap();
        }
        assert!(separate_speakers(&store, &cfg, &id).is_err());
        let m = store.load(&id).unwrap();
        assert!(m.meta.separate_mic, "choice changed by a failed run");
        assert_eq!(m.speakers["m1"].name.as_deref(), Some("Bia"));
        assert_eq!(m.segments, segs);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Make the next atomic write of `file` (e.g. "meta.json") fail: its temp path is a directory.
    fn break_write(store: &Store, id: &str, file: &str) -> std::path::PathBuf {
        let tmp = store.dir(id).join(file).with_extension("tmp");
        std::fs::create_dir(&tmp).unwrap();
        tmp
    }

    /// A meeting with the mic separated, a named call voice and a named mic voice, and the result
    /// of a run that turns the mic off (mic lines back to You, mic voice gone).
    fn fallback_fixture(store: &Store) -> (String, Vec<Segment>, std::collections::BTreeMap<String, SpeakerInfo>) {
        let id = meeting_with(store, false, true);
        set_separate_mic(store, &id, true).unwrap();
        store.replace_transcript(&id, &[line(0.0, Track::Call, "s1"), line(1.0, Track::You, "m1")]).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia"))].into()).unwrap();
        let after = vec![line(0.0, Track::Call, "s1"), line(1.0, Track::You, speakers::YOU)];
        let roster = speakers::roster(&after, &store.speakers(&id));
        (id, after, roster)
    }

    #[test]
    fn a_failed_publish_never_drops_names_while_the_mic_says_on() {
        let (root, store) = scratch("publish");
        // the choice can't be written: nothing changes
        let (id, after, roster) = fallback_fixture(&store);
        let before = store.load(&id).unwrap();
        let tmp = break_write(&store, &id, "meta.json");
        assert!(publish_speakers(&store, &id, &after, &roster, true).is_err());
        let m = store.load(&id).unwrap();
        assert!(m.meta.separate_mic);
        assert_eq!((m.segments, m.speakers), (before.segments, before.speakers));
        std::fs::remove_dir(&tmp).unwrap();

        // the speaker list can't be written: the mic is off, the names are still there
        let (id, after, roster) = fallback_fixture(&store);
        let tmp = break_write(&store, &id, "speakers.json");
        assert!(publish_speakers(&store, &id, &after, &roster, true).is_err());
        let m = store.load(&id).unwrap();
        assert!(!m.meta.separate_mic);
        assert_eq!(m.speakers["m1"].name.as_deref(), Some("Bia"));
        // running again finishes it
        std::fs::remove_dir(&tmp).unwrap();
        publish_speakers(&store, &id, &after, &roster, false).unwrap();
        let m = store.load(&id).unwrap();
        assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
        assert_eq!(m.segments, after);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_turn_off_keeps_names_and_a_retry_finishes_it() {
        let (root, store) = scratch("off-fail");
        let (id, _, _) = fallback_fixture(&store);
        let tmp = break_write(&store, &id, "speakers.json");
        assert!(set_separate_mic(&store, &id, false).is_err());
        let m = store.load(&id).unwrap();
        assert!(!m.meta.separate_mic, "the choice is written first");
        assert_eq!(m.speakers["m1"].name.as_deref(), Some("Bia"), "names survive the failure");
        std::fs::remove_dir(&tmp).unwrap();
        set_separate_mic(&store, &id, false).unwrap();
        let m = store.load(&id).unwrap();
        assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
        assert!(m.segments.iter().all(|s| s.speaker.as_deref() != Some("m1")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn set_separate_mic_saves_the_flag_and_counts_read_per_track() {
        let (root, store) = scratch("flag");
        let id = meeting_with(&store, false, true);
        assert!(!store.load(&id).unwrap().meta.separate_mic);
        set_separate_mic(&store, &id, true).unwrap();
        assert!(store.load(&id).unwrap().meta.separate_mic);
        set_separate_mic(&store, &id, false).unwrap();
        assert!(!store.load(&id).unwrap().meta.separate_mic);
        assert_eq!(voice_counts(1, None), "1 voice on the call");
        assert_eq!(voice_counts(2, Some(3)), "2 voices on the call, 3 on the mic");
        assert_eq!(voice_counts(0, Some(1)), "0 voices on the call, 1 on the mic");
        std::fs::remove_dir_all(&root).unwrap();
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
        let g = queue_graph(&store, &id, &[Step::Diarize, Step::Speakers], |_| {}).unwrap().graph;
        record_outcome(&store, &id, Step::Diarize, &Outcome::Skipped("models missing".into())).unwrap();
        assert!(matches!(speakers_step(&store, &id, Some(g)).unwrap(), Outcome::Skipped(_)));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #53 re-review S5: a re-run dropped by its `merge` leaves the published turns as they
    /// were, whether its `diarize` finishes before or after the drop, and a late `diarize` of a
    /// dropped run records nothing, even after an immediate retry queued a new graph. Only a
    /// current run's `speakers` publishes its turns.
    #[test]
    fn a_dropped_rerun_never_publishes_or_records_late() {
        let (store, root) = temp_store("run-scope");
        let id = store.create(&StartInfo::default()).unwrap().id;
        let dir = store.dir(&id);
        let prior = b"[ ]";
        store.write_atomic(&id, TURNS_FILE, prior).unwrap();
        let skip = Outcome::Skipped("no speech".into());
        let done = Outcome::Done(None);
        let turns = |g| dir.join(turns_file(Some(g)));

        // Diarization finishes before the skip.
        let g1 = queue_rerun(&store, &Config::default(), &id).unwrap().graph;
        store.write_atomic(&id, &turns_file(Some(g1)), b"[]").unwrap();
        assert!(record_run_outcome(&store, &id, Step::Diarize, &done, g1).unwrap().is_some());
        assert!(record_run_outcome(&store, &id, Step::Merge, &skip, g1).unwrap().unwrap().queued.is_empty());
        assert_eq!(std::fs::read(dir.join(TURNS_FILE)).unwrap(), prior);
        assert!(!turns(g1).exists(), "the dropped run's turns are removed");

        // Diarization finishes after the skip, and after an immediate retry.
        let g2 = queue_rerun(&store, &Config::default(), &id).unwrap().graph;
        assert!(g2 > g1);
        record_run_outcome(&store, &id, Step::Merge, &skip, g2).unwrap();
        let g3 = queue_rerun(&store, &Config::default(), &id).unwrap().graph;
        store.write_atomic(&id, &turns_file(Some(g2)), b"[]").unwrap();
        assert!(record_run_outcome(&store, &id, Step::Diarize, &done, g2).unwrap().is_none(), "a late outcome is not recorded");
        let m = store.load(&id).unwrap().meta;
        assert!(m.queued.iter().any(|q| q == "diarize") && !m.steps_done.iter().any(|s| s == "diarize"), "the retry's diarize is untouched");
        assert_eq!(std::fs::read(dir.join(TURNS_FILE)).unwrap(), prior);
        assert!(!turns(g2).exists());

        // The current run publishes its turns with its `speakers` outcome.
        store.write_atomic(&id, &turns_file(Some(g3)), b"[]").unwrap();
        record_run_outcome(&store, &id, Step::Diarize, &done, g3).unwrap().unwrap();
        record_run_outcome(&store, &id, Step::Merge, &done, g3).unwrap().unwrap();
        assert_eq!(std::fs::read(dir.join(TURNS_FILE)).unwrap(), prior, "not before speakers");
        record_run_outcome(&store, &id, Step::Speakers, &done, g3).unwrap().unwrap();
        assert_eq!(std::fs::read(dir.join(TURNS_FILE)).unwrap(), b"[]");
        assert!(!turns(g3).exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    /// #54 re-review S9: diarization skipped in a graph (models missing), then the Speakers tab
    /// or `fofoca-cli diarize` runs it by hand once the models are there. Its fresh turns are
    /// used, and the old skip is cleared.
    #[test]
    fn a_manual_speaker_run_clears_the_graphs_skip() {
        let (store, root) = temp_store("manual-speakers");
        let id = store.create(&StartInfo::default()).unwrap().id;
        let text = "an invented line".to_string();
        store.append_segment(&id, &Segment { start: 0.0, end: 3.0, words: approx_words(0.0, 3.0, &text), text, track: Track::Call, speaker: None }).unwrap();
        let g = queue_graph(&store, &id, &[Step::Diarize, Step::Speakers], |m| m.finished = true).unwrap().graph;
        record_run_outcome(&store, &id, Step::Diarize, &Outcome::Skipped("models missing".into()), g).unwrap().unwrap();
        assert!(matches!(speakers_step(&store, &id, Some(g)).unwrap(), Outcome::Skipped(_)), "the graph's own speakers still skip");

        // What `separate_speakers` does after a successful diarization, then its speakers step.
        let turns = Turns { call: vec![diarize::Turn { start: 0.0, end: 3.0, speaker: 1 }], ..Default::default() };
        store.write_atomic(&id, TURNS_FILE, &serde_json::to_vec(&turns).unwrap()).unwrap();
        mark_done(&store, &id, Step::Diarize.id()).unwrap();
        assert!(!store.load(&id).unwrap().meta.skipped.iter().any(|s| s == "diarize"), "the skip is reconciled");
        assert_eq!(speakers_step(&store, &id, None).unwrap(), Outcome::Done(None));
        assert_eq!(store.speakers(&id).len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// Spec 027 in the graph: the `screenshots` step reads the setting as it is when it runs. Off,
    /// or with no folder to read, it is done without a notice, and it never holds retention.
    #[test]
    fn the_screenshot_step_follows_the_setting_and_never_fails_the_graph() {
        let (store, root) = temp_store("shots-step");
        let id = store.create(&StartInfo::default()).unwrap().id;
        queue_graph(&store, &id, &[Step::Screenshots, Step::Retention], |m| m.finished = true).unwrap();
        let cancel = AtomicBool::new(false);
        let models = Models::new();
        let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
        let mut cfg = Config::default();
        cfg.screenshots.enabled = false;
        assert_eq!(run_step(&store, &cfg, &id, Step::Screenshots, &ctx).unwrap(), Outcome::Done(None));
        cfg.screenshots.enabled = true;
        cfg.screenshots.dir = root.join("no-such-folder");
        let outcome = run_step(&store, &cfg, &id, Step::Screenshots, &ctx).unwrap();
        assert!(matches!(outcome, Outcome::Done(_)), "{outcome:?}");
        let m = record_outcome(&store, &id, Step::Screenshots, &outcome).unwrap();
        assert_eq!(m.queued, ["retention"], "retention may run");
        assert!(m.processed, "the scan doesn't hold processed");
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
        let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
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
            let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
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
        real_recording(false);
    }

    /// Spec 025: the same WAV also as `mic.wav`, fake lines on both tracks, the mic separated too.
    #[test]
    #[ignore]
    fn speakers_step_on_a_real_recording_with_the_mic_separated() {
        real_recording(true);
    }

    /// Spec 025 review (S2): the mic is asked for but its audio is gone. The call is still
    /// separated, the mic is turned off and the result says why.
    #[test]
    #[ignore]
    fn speakers_step_when_the_mic_audio_is_gone() {
        let wav = std::env::var("FOFOCA_DIAR_WAV").expect("set FOFOCA_DIAR_WAV");
        let (root, store) = scratch("gone");
        let id = meeting_with(&store, false, true);
        std::fs::copy(&wav, store.dir(&id).join("system.wav")).unwrap();
        store.append_segment(&id, &line(0.0, Track::Call, "x")).unwrap();
        set_separate_mic(&store, &id, true).unwrap();
        std::fs::remove_file(store.dir(&id).join("mic.wav")).unwrap();
        match separate_speakers(&store, &Config::default(), &id).unwrap() {
            StepResult::Done { mic, note, .. } => {
                assert_eq!(mic, None);
                assert!(note.unwrap().contains("no longer stored"));
            }
            StepResult::Skipped(msg) => panic!("skipped: {msg}"),
        }
        assert!(!store.load(&id).unwrap().meta.separate_mic);
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn real_recording(separate_mic: bool) {
        let wav = std::env::var("FOFOCA_DIAR_WAV").expect("set FOFOCA_DIAR_WAV");
        let (root, store) = scratch(if separate_mic { "real-mic" } else { "real" });
        let meta = store.create(&StartInfo { title: "diar".into(), ..Default::default() }).unwrap();
        std::fs::copy(&wav, store.dir(&meta.id).join("system.wav")).unwrap();
        let mut tracks = vec![Track::Call];
        if separate_mic {
            std::fs::copy(&wav, store.dir(&meta.id).join("mic.wav")).unwrap();
            set_separate_mic(&store, &meta.id, true).unwrap();
            tracks.push(Track::You);
        }
        let secs = audio::read_wav(std::path::Path::new(&wav)).unwrap().len() as f64 / audio::SAMPLE_RATE as f64;
        // a fake live transcript: one 5 s line after another, on each track
        for track in tracks {
            let mut t = 0.0;
            while t < secs {
                let end = (t + 5.0).min(secs);
                let text = "palavra ".repeat(10);
                let seg = Segment { start: t, end, words: approx_words(t, end, &text), text, track, speaker: None };
                store.append_segment(&meta.id, &seg).unwrap();
                t = end;
            }
        }
        let before = store.load(&meta.id).unwrap().segments.len();
        let cfg = Config::default();
        match separate_speakers(&store, &cfg, &meta.id).unwrap() {
            StepResult::Done { call, mic, took_s, .. } => {
                let m = store.load(&meta.id).unwrap();
                eprintln!("{} in {took_s:.1}s; {before} lines -> {}", voice_counts(call, mic), m.segments.len());
                for s in &m.segments {
                    eprintln!("{:6.1}-{:6.1} {:?}", s.start, s.end, s.speaker);
                }
                assert!(call >= 2, "a multi-speaker file has more than one voice");
                assert!(m.segments.iter().all(|s| s.speaker.is_some()));
                assert!(m.meta.steps_done.contains(&STEP_SPEAKERS.to_string()));
                assert_eq!(store.live_transcript(&meta.id).unwrap().len(), before);
                if separate_mic {
                    // the same audio on both tracks finds the same number of voices on each
                    assert_eq!(mic, Some(call));
                    assert!(m.segments.iter().all(|s| s.speaker.as_deref() != Some(speakers::YOU)));
                    assert!(m.segments.iter().filter(|s| s.track == Track::You).all(|s| s.speaker.as_deref().unwrap().starts_with('m')));
                } else {
                    assert_eq!(mic, None);
                }
            }
            StepResult::Skipped(msg) => panic!("skipped: {msg}"),
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
