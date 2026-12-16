//! A live recording session (spec 001; layouts, pacing and record-only from spec 015).
//!
//! ```text
//! pw-record mic ─┐                      ┌─ mic.wav / system.wav
//! pw-record sys ─┴─▶ 30 s chunks ─▶ mix ─▶ whisper-server (GPU) ─▶ segments (You/Call by energy)
//!                                                    ▲  swap (~3 s)
//!                        "summary" ─▶ stop whisper ──┴─▶ llama-server (GPU) ─▶ summary ─▶ restart whisper
//! ```
//!
//! Capture never stops while models swap: audio piles up in the track buffers (the backlog) and
//! is transcribed once Whisper is back. Other layouts (spec 015) run Whisper and/or the summary
//! model on the CPU, or both on the GPU at once, and then nothing is swapped. With the live
//! transcript off ("record only") the audio is only written, and transcribed after the call.
//!
//! At Stop the session finishes the live transcript, writes the WAVs and the meeting's step graph
//! (`meta.queued`, spec 028) and emits `Finished`: the after-call work (per-track transcript,
//! speakers, notes, retention) is the scheduler's, so the next recording never waits for it.

use anyhow::Result;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::audio::{self, WavAppender, SAMPLE_RATE};
use crate::capture::{Capture, CaptureStopper, Source, TrackBuffer};
use crate::config::{Config, Device};
use crate::llm::LlmClient;
use crate::model::{MeetingMeta, Pause, Segment, StartInfo, Summary, SummaryKind, Word};
use crate::pipeline;
use crate::prompts;
use crate::servers::{Kind, ModelServer};
use crate::store::Store;
use crate::whisper::WhisperClient;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    Off,
    Loading,
    Ready,
    Busy,
}

/// Everything the UI needs to follow a session. Serialized with a `type` tag.
#[derive(Serialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    Started { meeting: MeetingMeta },
    Status { elapsed_s: f64, backlog_s: f64, mic_level: f32, call_level: f32, asr: ModelState, llm: ModelState, paused: bool },
    /// Recording paused at meeting time `at_s`: audio from now on is dropped (spec 010).
    Paused { at_s: f64 },
    Resumed { at_s: f64 },
    Segment { segment: Segment },
    /// Capture stopped; the live transcript is being finished.
    Stopping,
    /// A stopping step: `transcribing` (the last live chunks).
    Step { step: String },
    Summary { summary: Summary },
    Finished { meeting: MeetingMeta },
    /// The recording was thrown away: its folder (audio, transcript, summaries) is deleted.
    Discarded { meeting_id: String },
    /// Informational message for the user (not an error).
    Notice { message: String },
    Error { message: String },
}

pub type EventSink = Arc<dyn Fn(SessionEvent) + Send + Sync>;
/// Run once before the session loads its first model.
pub type Gate = Box<dyn FnOnce() + Send>;

enum Command {
    Summarize,
    Pause,
    Resume,
    Stop { summarize: bool },
    Discard,
}

/// Below this many transcribed words a summary would only be invented — don't ask the LLM.
pub const MIN_WORDS_TO_SUMMARIZE: usize = 25;

pub struct Session {
    emit: EventSink,
    tx: Sender<Command>,
    stoppers: [CaptureStopper; 2],
    buffers: [Arc<TrackBuffer>; 2],
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    pub meeting: MeetingMeta,
}

struct Shared {
    asr: Mutex<ModelState>,
    llm: Mutex<ModelState>,
    running: AtomicBool,
    /// When the current pause began, and the total of earlier pauses — the timer excludes both.
    paused: Mutex<(Option<Instant>, Duration)>,
}

impl Shared {
    fn paused_for(&self) -> Duration {
        let p = self.paused.lock().unwrap();
        p.1 + p.0.map(|t| t.elapsed()).unwrap_or_default()
    }
    fn is_paused(&self) -> bool {
        self.paused.lock().unwrap().0.is_some()
    }
}

impl Session {
    /// Create the meeting folder, start both captures immediately and start loading Whisper.
    pub fn start(cfg: Config, store: Store, info: &StartInfo, on_event: EventSink) -> Result<Session> {
        Self::start_gated(cfg, store, info, on_event, None)
    }

    /// [`Session::start`] whose first model load waits for `gate` (spec 028: background steps
    /// cancelled by this recording give the GPU back first). Capture starts at once either way.
    pub fn start_gated(cfg: Config, store: Store, info: &StartInfo, on_event: EventSink, gate: Option<Gate>) -> Result<Session> {
        let meeting = store.create(info)?;
        let mic = Capture::start(Source::Microphone)?;
        let sys = Capture::start(Source::SystemAudio)?;
        on_event(SessionEvent::Started { meeting: meeting.clone() });

        let shared = Arc::new(Shared {
            asr: Mutex::new(ModelState::Off),
            llm: Mutex::new(ModelState::Off),
            running: AtomicBool::new(true),
            paused: Mutex::new((None, Duration::ZERO)),
        });
        let (tx, rx) = mpsc::channel();
        let stoppers = [mic.stopper(), sys.stopper()];
        let buffers = [mic.buffer.clone(), sys.buffer.clone()];
        let ticker = spawn_ticker(shared.clone(), mic.buffer.clone(), sys.buffer.clone(), on_event.clone());
        let mut worker = Worker {
            dir: store.dir(&meeting.id),
            cfg,
            store,
            meeting: meeting.clone(),
            emit: on_event.clone(),
            shared: shared.clone(),
            mic,
            sys,
            asr: None,
            llm: None,
            segments: Vec::new(),
            gate,
            offset_s: 0.0,
            pause_checked_at: 0,
            last_summary_at: 0.0,
            live_failed: false,
        };
        let handle = std::thread::Builder::new().name("session".into()).spawn(move || {
            worker.run(rx);
            let _ = ticker.join();
        })?;
        Ok(Session { emit: on_event, tx, stoppers, buffers, shared, worker: Some(handle), meeting })
    }

    /// Stop keeping audio until `resume` — takes effect immediately, even mid model swap.
    /// What was already captured is transcribed right away.
    pub fn pause(&self) {
        {
            let mut p = self.shared.paused.lock().unwrap();
            if p.0.is_some() {
                return;
            }
            p.0 = Some(Instant::now());
        }
        for b in &self.buffers {
            b.set_discard(true);
        }
        let _ = self.tx.send(Command::Pause);
    }

    pub fn resume(&self) {
        {
            let mut p = self.shared.paused.lock().unwrap();
            let Some(since) = p.0.take() else { return };
            p.1 += since.elapsed();
        }
        for b in &self.buffers {
            b.set_discard(false);
        }
        let _ = self.tx.send(Command::Resume);
    }

    pub fn is_paused(&self) -> bool {
        self.shared.is_paused()
    }

    /// Ask for a "summary so far" (swaps Whisper out and the LLM in, then back).
    pub fn summarize(&self) {
        let _ = self.tx.send(Command::Summarize);
    }

    /// Stop recording. Returns immediately; the session finishes the live transcript, queues the
    /// after-call steps (notes only if `summarize`) and emits `Finished`.
    pub fn stop(&self, summarize: bool) {
        self.stop_capture();
        (self.emit)(SessionEvent::Stopping);
        let _ = self.tx.send(Command::Stop { summarize });
    }

    /// Stop recording and delete everything recorded so far. Emits `Discarded`.
    pub fn discard(&self) {
        self.stop_capture();
        let _ = self.tx.send(Command::Discard);
    }

    fn stop_capture(&self) {
        for s in &self.stoppers {
            s.stop();
        }
    }

    /// Block until the session has fully finished.
    pub fn wait(mut self) {
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn spawn_ticker(
    shared: Arc<Shared>,
    mic: Arc<crate::capture::TrackBuffer>,
    sys: Arc<crate::capture::TrackBuffer>,
    emit: EventSink,
) -> JoinHandle<()> {
    let started = Instant::now();
    std::thread::spawn(move || {
        while shared.running.load(Ordering::Relaxed) {
            let backlog = mic.len().min(sys.len()) as f64 / SAMPLE_RATE as f64;
            emit(SessionEvent::Status {
                elapsed_s: started.elapsed().saturating_sub(shared.paused_for()).as_secs_f64(),
                paused: shared.is_paused(),
                backlog_s: backlog,
                mic_level: mic.level(),
                call_level: sys.level(),
                asr: *shared.asr.lock().unwrap(),
                llm: *shared.llm.lock().unwrap(),
            });
            std::thread::sleep(Duration::from_millis(250));
        }
    })
}

enum Outcome {
    /// Stopped; `summarize` is false when the user stopped without a summary.
    Finished { summarize: bool },
    Discarded,
}

struct Worker {
    cfg: Config,
    store: Store,
    dir: std::path::PathBuf,
    meeting: MeetingMeta,
    emit: EventSink,
    shared: Arc<Shared>,
    mic: Capture,
    sys: Capture,
    asr: Option<(ModelServer, WhisperClient)>,
    /// The summary model, kept loaded between summaries when it doesn't have to make room for
    /// Whisper (spec 015: loading it on the CPU takes ~1 min from disk).
    llm: Option<(ModelServer, Device)>,
    segments: Vec<Segment>,
    /// Waited for before the first model load.
    gate: Option<Gate>,
    /// Meeting time (s) at which the next chunk starts.
    offset_s: f64,
    /// Buffer length when we last looked for a pause to cut at (avoid rescanning every 100 ms).
    pause_checked_at: usize,
    /// Meeting time of the last "summary so far" (for the automatic cadence, spec 015).
    last_summary_at: f64,
    /// Some speech never reached the live transcript (Whisper didn't start, a chunk failed, a
    /// line wasn't saved): without a per-track transcript to replace it, the meeting must not
    /// count as processed (028 review S6).
    live_failed: bool,
}

impl Worker {
    fn run(&mut self, rx: Receiver<Command>) {
        let result = self.run_inner(rx);
        self.asr = None;
        self.llm = None;
        self.set(Kind::Whisper, ModelState::Off);
        self.shared.running.store(false, Ordering::Relaxed);
        let (summarize, capture_failed) = match result {
            Ok(Outcome::Discarded) => {
                if let Err(e) = std::fs::remove_dir_all(&self.dir) {
                    self.error(format!("could not delete the discarded recording: {e}"));
                }
                (self.emit)(SessionEvent::Discarded { meeting_id: self.meeting.id.clone() });
                return;
            }
            Ok(Outcome::Finished { summarize }) => (summarize, false),
            // The recording failed to save (a WAV write, its finalization): what was saved is
            // still processed, but the meeting never counts as processed (028 review S3).
            Err(e) => {
                self.error(format!("{e:#}"));
                (true, true)
            }
        };
        match hand_off(&self.store, &self.cfg, &self.meeting.id, self.offset_s, summarize, capture_failed, self.live_failed) {
            Ok(m) => self.meeting = m,
            // No graph was written: the meeting stays unprocessed with its audio, and its empty
            // `queued` tells whoever waits for this `Finished` (a quit) that nothing is queued.
            Err(e) => {
                self.error(format!("saving the meeting: {e:#}"));
                self.meeting.duration_s = self.offset_s;
                self.meeting.finished = true;
                self.meeting.processed = false;
                self.meeting.queued.clear();
                let _ = self.store.save_meta(&self.meeting);
            }
        }
        (self.emit)(SessionEvent::Finished { meeting: self.meeting.clone() });
    }

    fn run_inner(&mut self, rx: Receiver<Command>) -> Result<Outcome> {
        let mut mic_wav = WavAppender::create(&self.dir.join("mic.wav"))?;
        let mut sys_wav = WavAppender::create(&self.dir.join("system.wav"))?;
        let live = self.cfg.workflow.live_transcript;
        let pace = self.cfg.pace();
        if live {
            self.start_asr();
        }
        let chunk = (pace.chunk_s.max(5) * SAMPLE_RATE) as usize;
        let mut stopping = false;
        let mut summarize_after = true;
        let mut pending_summary = false;
        let mut flush = false;
        let min_chunk = (pace.min_chunk_s * SAMPLE_RATE) as usize;

        loop {
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    Command::Summarize => pending_summary = true,
                    Command::Pause => {
                        // Capture is already discarding; what's buffered goes before the pause.
                        let buffered = self.mic.buffer.len().max(self.sys.buffer.len());
                        let at_s = self.offset_s + buffered as f64 / SAMPLE_RATE as f64;
                        flush = true;
                        let pause = Pause { at_s, from: chrono::Local::now().to_rfc3339(), to: None };
                        self.update_meta(|m| m.pauses.push(pause));
                        (self.emit)(SessionEvent::Paused { at_s });
                    }
                    Command::Resume => {
                        let now = chrono::Local::now().to_rfc3339();
                        self.update_meta(|m| {
                            if let Some(p) = m.pauses.last_mut().filter(|p| p.to.is_none()) {
                                p.to = Some(now);
                            }
                        });
                        (self.emit)(SessionEvent::Resumed { at_s: self.offset_s });
                    }
                    Command::Discard => {
                        self.mic.stop();
                        self.sys.stop();
                        let _ = mic_wav.finish();
                        let _ = sys_wav.finish();
                        return Ok(Outcome::Discarded);
                    }
                    Command::Stop { summarize } if !stopping => {
                        stopping = true;
                        summarize_after = summarize;
                        self.mic.stop();
                        self.sys.stop();
                        (self.emit)(SessionEvent::Step { step: "transcribing".into() });
                    }
                    Command::Stop { .. } => {}
                }
            }

            let available = self.mic.buffer.len().min(self.sys.buffer.len());
            let n = if available >= chunk {
                let (m, s) = (self.mic.buffer.peek(chunk), self.sys.buffer.peek(chunk));
                audio::quiet_cut(&m, &s, chunk, 3 * SAMPLE_RATE as usize)
            } else if stopping || flush {
                flush = false;
                self.mic.buffer.len().max(self.sys.buffer.len())
            } else if min_chunk > 0 && self.asr.is_some() && available >= min_chunk && available >= self.pause_checked_at + SAMPLE_RATE as usize / 2 {
                // Whisper is idle and there's no backlog: end the chunk at the first natural
                // pause instead of waiting for a full one (spec 010).
                self.pause_checked_at = available;
                let (m, s) = (self.mic.buffer.peek(available), self.sys.buffer.peek(available));
                audio::pause_cut(&m, &s, min_chunk, chunk).unwrap_or(0)
            } else {
                0
            };
            if n > 0 {
                let m = self.mic.buffer.take(n);
                let s = self.sys.buffer.take(n);
                mic_wav.append(&m)?;
                sys_wav.append(&s)?;
                self.pause_checked_at = 0;
                if live {
                    self.transcribe_chunk(&m, &s);
                } else {
                    self.offset_s += m.len().max(s.len()) as f64 / SAMPLE_RATE as f64;
                }
                continue; // drain the backlog before anything else
            }
            if stopping {
                break;
            }
            if let Some(every) = pace.summary_every_s {
                // automatic "summary so far" (spec 015) — only once there's something to summarize
                if self.offset_s - self.last_summary_at >= every as f64 && self.word_count() >= MIN_WORDS_TO_SUMMARIZE {
                    pending_summary = true;
                }
            }
            if pending_summary {
                pending_summary = false;
                self.last_summary_at = self.offset_s;
                self.summarize();
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        mic_wav.finish()?;
        sys_wav.finish()?;
        Ok(Outcome::Finished { summarize: summarize_after })
    }

    fn transcribe_chunk(&mut self, mic: &[i16], sys: &[i16]) {
        let len_s = mic.len().max(sys.len()) as f64 / SAMPLE_RATE as f64;
        let offset = self.offset_s;
        self.offset_s += len_s;
        // Skip near-silent chunks: Whisper hallucinates on silence and it costs ~10 s of GPU.
        if audio::rms(mic).max(audio::rms(sys)) < 0.003 {
            return;
        }
        if self.asr.is_none() {
            self.start_asr();
        }
        let Some((_, client)) = &self.asr else {
            self.live_failed = true;
            return;
        };
        self.set(Kind::Whisper, ModelState::Busy);
        let prompt = tail_chars(&self.segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" "), 200);
        let result = client.transcribe(audio::wav_bytes(&audio::mix(mic, sys)), &self.cfg.language, &prompt);
        self.set(Kind::Whisper, ModelState::Ready);
        match result {
            Ok(raw) => {
                for r in raw {
                    let seg = Segment {
                        speaker: None,
                        start: offset + r.start,
                        end: offset + r.end,
                        track: audio::attribute(mic, sys, r.start, r.end),
                        words: r
                            .words
                            .into_iter()
                            .map(|w| Word { start: offset + w.start, end: offset + w.end, ..w })
                            .collect(),
                        text: r.text,
                    };
                    if let Err(e) = self.store.append_segment(&self.meeting.id, &seg) {
                        self.live_failed = true;
                        self.error(format!("saving transcript: {e:#}"));
                    }
                    self.segments.push(seg.clone());
                    (self.emit)(SessionEvent::Segment { segment: seg });
                }
            }
            Err(e) => {
                self.live_failed = true;
                self.error(format!("transcription failed for {:.0}–{:.0} s: {e:#}", offset, offset + len_s));
            }
        }
    }

    /// Change meta.json on disk (re-read first, see `Store::update_meta`) and keep our copy.
    fn update_meta(&mut self, f: impl FnOnce(&mut MeetingMeta)) {
        match self.store.update_meta(&self.meeting.id, f) {
            Ok(m) => self.meeting = m,
            Err(e) => self.error(format!("saving meeting info: {e:#}")),
        }
    }

    fn word_count(&self) -> usize {
        self.segments.iter().map(|s| s.text.split_whitespace().count()).sum()
    }

    fn notice(&self, message: &str) {
        (self.emit)(SessionEvent::Notice { message: message.into() });
    }

    /// "Summary so far": swap Whisper out if it has to, run the LLM, swap Whisper back in. The
    /// final notes are the `notes` step after the call (spec 028).
    fn summarize(&mut self) {
        if self.word_count() < MIN_WORDS_TO_SUMMARIZE {
            self.notice("Not enough has been said yet to summarize.");
            return;
        }
        self.wait_gate();
        // Spec 015: Whisper gives the GPU up only when both models need it and don't share it.
        let swapped = self.cfg.live_swaps();
        if swapped {
            if let Some((server, _)) = self.asr.take() {
                server.stop();
            }
            self.set(Kind::Whisper, ModelState::Off);
        }
        let device = self.cfg.live_devices().1;
        self.set(Kind::Llm, ModelState::Loading);
        let server = match self.llm.take() {
            Some((s, d)) if d == device => Ok(s),
            other => {
                drop(other); // a different device: stop it before loading again
                ModelServer::start(Kind::Llm, &self.cfg, device)
            }
        };
        let mut keep = None;
        let result = server.and_then(|server| {
            self.set(Kind::Llm, ModelState::Busy);
            let lang = self.cfg.language.as_str();
            let client = LlmClient::new(&server.base_url)?;
            let text = prompts::transcript_text(&self.segments, &Default::default(), lang);
            let out = client.complete(&prompts::partial(&text, lang), 350);
            if swapped {
                server.stop();
            } else {
                keep = Some(server);
            }
            out
        });
        let kept = keep.is_some();
        self.llm = keep.map(|s| (s, device));
        self.set(Kind::Llm, if kept { ModelState::Ready } else { ModelState::Off });
        match result {
            Ok(c) => {
                let summary = Summary {
                    kind: SummaryKind::Partial,
                    at_s: self.offset_s,
                    text: c.text,
                    model: self.cfg.llm_name(),
                    gen_tokens_per_s: c.gen_tokens_per_s,
                };
                if let Err(e) = self.store.add_summary(&self.meeting.id, &summary) {
                    self.error(format!("saving summary: {e:#}"));
                }
                (self.emit)(SessionEvent::Summary { summary });
            }
            Err(e) => self.error(format!("summary failed: {e:#}")),
        }
        if swapped && self.cfg.workflow.live_transcript {
            self.start_asr();
        }
    }

    /// Background steps this recording cancelled give their resources back first (spec 028).
    fn wait_gate(&mut self) {
        if let Some(gate) = self.gate.take() {
            gate();
        }
    }

    fn start_asr(&mut self) {
        self.set(Kind::Whisper, ModelState::Loading);
        self.wait_gate();
        match ModelServer::start(Kind::Whisper, &self.cfg, self.cfg.live_devices().0).and_then(|s| {
            let c = WhisperClient::new(&s.base_url)?;
            Ok((s, c))
        }) {
            Ok(pair) => {
                self.asr = Some(pair);
                self.set(Kind::Whisper, ModelState::Ready);
            }
            Err(e) => {
                self.set(Kind::Whisper, ModelState::Off);
                self.error(format!("could not start Whisper (audio is still being recorded): {e:#}"));
            }
        }
    }

    fn set(&self, kind: Kind, state: ModelState) {
        let slot = match kind {
            Kind::Whisper => &self.shared.asr,
            Kind::Llm => &self.shared.llm,
        };
        *slot.lock().unwrap() = state;
    }

    fn error(&self, message: String) {
        (self.emit)(SessionEvent::Error { message });
    }
}

/// What Stop writes (spec 028, D9): the meeting is finished and its after-call steps queued, in
/// one write. Nothing is processed here: the scheduler starts the steps once the session has
/// emitted `Finished` and given the recording slot back.
fn hand_off(store: &Store, cfg: &Config, id: &str, duration_s: f64, summarize: bool, capture_failed: bool, live_failed: bool) -> Result<MeetingMeta> {
    let steps = pipeline::after_call_graph(cfg, summarize);
    // A per-track transcript (`merge`) replaces a live one that lost speech; without it, the gap
    // is the saved transcript and the meeting is never processed by this graph.
    let unreplaced = live_failed && !steps.contains(&pipeline::Step::Merge);
    pipeline::queue_graph(store, id, &steps, |m| {
        m.duration_s = duration_s;
        m.finished = true;
        if capture_failed {
            m.skipped.push(pipeline::CAPTURE_FAILED.into());
        }
        if unreplaced {
            m.skipped.push(pipeline::LIVE_FAILED.into());
        }
    })
}

pub(crate) fn tail_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_is_char_safe() {
        assert_eq!(tail_chars("ação", 2), "ão");
        assert_eq!(tail_chars("ab", 10), "ab");
    }

    #[test]
    fn stop_queues_the_steps_and_processes_nothing() {
        let root = std::env::temp_dir().join(format!("fofoca-session-handoff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root).unwrap();
        let id = store.create(&StartInfo::default()).unwrap().id;
        std::fs::write(store.dir(&id).join("mic.wav"), audio::wav_bytes(&[0; 1600])).unwrap();
        std::fs::write(store.dir(&id).join("system.wav"), audio::wav_bytes(&[0; 1600])).unwrap();
        let before: Vec<_> = std::fs::read_dir(store.dir(&id)).unwrap().map(|e| e.unwrap().file_name()).collect();
        let m = hand_off(&store, &Config::default(), &id, 42.0, false, false, false).unwrap();
        assert!(m.finished && !m.processed && m.queued_at.is_some());
        assert_eq!(m.duration_s, 42.0);
        assert_eq!(m.queued, ["track_call", "track_you", "merge", "diarize", "speakers", "retention"], "no notes: stopped without a summary");
        let after: Vec<_> = std::fs::read_dir(store.dir(&id)).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(before.len(), after.len(), "no step ran: no transcript, turns or notes were written");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 028 review S3: a recording that failed to save, with only `retention` left in its graph
    /// (live transcript on, the three after-call options off), never counts as processed, so
    /// "delete after processing" keeps what was saved.
    #[test]
    fn a_failed_save_never_authorizes_deleting_the_audio() {
        use crate::config::{AudioConfig, KeepAudio};
        let root = std::env::temp_dir().join(format!("fofoca-session-failed-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root).unwrap();
        let id = store.create(&StartInfo::default()).unwrap().id;
        std::fs::write(store.dir(&id).join("system.wav"), audio::wav_bytes(&[0; 1600])).unwrap();
        let mut cfg = Config::default();
        cfg.workflow.live_transcript = true;
        (cfg.workflow.transcript_after, cfg.workflow.speakers_after, cfg.workflow.notes_after) = (false, false, false);
        let policy = AudioConfig { keep: KeepAudio::AfterProcessing, ..Default::default() };
        let now = chrono::Local::now().fixed_offset();

        let m = hand_off(&store, &cfg, &id, 42.0, true, true, false).unwrap();
        assert_eq!(m.queued, ["retention"]);
        assert!(m.finished && !m.processed, "a failed save is not processed");
        assert_eq!(m.skipped, [pipeline::CAPTURE_FAILED]);
        let m = pipeline::record_outcome(&store, &id, pipeline::Step::Retention, &pipeline::Outcome::Done(None)).unwrap();
        assert!(!m.processed && !crate::retention::should_delete(&m, &policy, now));
        assert!(crate::retention::apply(&store, &policy, now, None, false).unwrap().is_empty());
        assert!(store.dir(&id).join("system.wav").exists());

        // The same graph after a clean save is processed, and the policy applies.
        let m = hand_off(&store, &cfg, &id, 42.0, true, false, false).unwrap();
        assert!(m.processed && m.skipped.is_empty() && crate::retention::should_delete(&m, &policy, now));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 028 review S6: live transcript on, after-call transcript and speakers off, notes asked
    /// for, default retention. A live transcription that failed leaves no words; notes then has
    /// "too little to summarize", which counts as done. The failure must still keep the audio,
    /// while a call that really was short is processed and its audio goes.
    #[test]
    fn a_failed_live_transcript_without_a_replacement_keeps_the_audio() {
        use crate::config::AudioConfig;
        use pipeline::Step;
        let root = std::env::temp_dir().join(format!("fofoca-session-live-failed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root).unwrap();
        let mut cfg = Config::default();
        cfg.workflow.live_transcript = true;
        (cfg.workflow.transcript_after, cfg.workflow.speakers_after, cfg.workflow.notes_after) = (false, false, true);
        let now = chrono::Local::now().fixed_offset();
        let run = |live_failed: bool| {
            let id = store.create(&StartInfo::default()).unwrap().id;
            for wav in ["mic.wav", "system.wav"] {
                std::fs::write(store.dir(&id).join(wav), audio::wav_bytes(&[300; 16000])).unwrap();
            }
            let m = hand_off(&store, &cfg, &id, 1.0, true, false, live_failed).unwrap();
            assert_eq!(m.queued, ["notes", "retention"]);
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let models = pipeline::Models::new();
            let ctx = pipeline::StepCtx { cancel: &cancel, progress: &|_| {}, models: &models };
            for step in [Step::Notes, Step::Retention] {
                let o = pipeline::run_step(&store, &cfg, &id, step, &ctx).unwrap();
                pipeline::record_outcome(&store, &id, step, &o).unwrap();
            }
            let m = store.load(&id).unwrap().meta;
            let kept = store.dir(&id).join("system.wav").exists();
            (m.processed, kept, crate::retention::should_delete(&m, &AudioConfig::default(), now))
        };
        assert_eq!(run(true), (false, true, false), "failed live transcript: not processed, audio kept");
        assert_eq!(run(false), (true, false, false), "a genuinely short call: processed, audio deleted");

        // With the per-track transcript in the graph, `merge` replaces the live one: no marker.
        cfg.workflow.transcript_after = true;
        let id = store.create(&StartInfo::default()).unwrap().id;
        assert!(hand_off(&store, &cfg, &id, 1.0, true, false, true).unwrap().skipped.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn events_serialize_with_type_tag() {
        let e = SessionEvent::Step { step: "saving".into() };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"type":"step","step":"saving"}"#);
    }
}
