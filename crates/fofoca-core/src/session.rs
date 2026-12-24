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
use crate::llm::{Completion, LlmClient};
use crate::notes;
use crate::model::{MeetingMeta, Pause, Segment, StartInfo, Summary, SummaryKind, Word};
use crate::pipeline::{self, StepResult};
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
    /// Capture stopped; post-call work may still be queued behind model loading.
    Stopping,
    /// A post-call step started: `transcribing`, `summarizing`, `saving`.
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

/// Capture controls carry the wall-clock time (RFC 3339) read when they were pressed, before
/// they're queued: the worker may handle them much later (busy transcribing or summarizing), and
/// the meeting's times must not move with it (spec 027 D4).
enum Command {
    Summarize,
    /// `at_s`: the meeting time it was pressed (spec 021: meeting time includes pauses).
    Pause { at: String, at_s: f64 },
    Resume { at: String, at_s: f64 },
    Stop { summarize: bool, at: String },
    Discard,
}

/// Write the end of a recording into its meta: `ended_at` is Stop's press time, and a pause still
/// open at Stop is closed at that same time, so the last stretch stays a pause (spec 027 D4).
pub fn close_meeting(m: &mut MeetingMeta, duration_s: f64, ended_at: &str, processed: bool) {
    m.duration_s = duration_s;
    m.ended_at = Some(ended_at.to_string());
    for p in m.pauses.iter_mut().filter(|p| p.to.is_none()) {
        p.to = Some(ended_at.to_string());
    }
    m.finished = true;
    m.processed = processed;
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
    /// Meeting time 0 (spec 021): taken before either capture starts.
    t0: Instant,
    /// Pauses in meeting time, `[from, to)`; `to` is `None` while paused.
    pauses: Mutex<Vec<(f64, Option<f64>)>>,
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
    /// `shots` is read when the stop scan runs, not now (spec 027 D5).
    pub fn start(cfg: Config, store: Store, info: &StartInfo, on_event: EventSink, shots: crate::screenshots::SettingsSource) -> Result<Session> {
        // Spec 027 D17: the meeting counts as "recording now" exactly while this lock is held.
        let (meeting, recording) = store.create_recording(info)?;
        // Spec 021: meeting time is the monotonic clock since here, for both tracks.
        let t0 = Instant::now();
        let t0_wall = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
        let mic = Capture::start(Source::Microphone, t0)?;
        let sys = Capture::start(Source::SystemAudio, t0)?;
        on_event(SessionEvent::Started { meeting: meeting.clone() });

        let shared = Arc::new(Shared {
            asr: Mutex::new(ModelState::Off),
            llm: Mutex::new(ModelState::Off),
            running: AtomicBool::new(true),
            paused: Mutex::new((None, Duration::ZERO)),
            t0,
            pauses: Mutex::new(Vec::new()),
        });
        let (tx, rx) = mpsc::channel();
        let stoppers = [mic.stopper(), sys.stopper()];
        let buffers = [mic.buffer.clone(), sys.buffer.clone()];
        let ticker = spawn_ticker(shared.clone(), mic.buffer.clone(), sys.buffer.clone(), on_event.clone());
        let mut worker = Worker {
            dir: store.dir(&meeting.id),
            cfg,
            shots,
            recording: Some(recording),
            store,
            meeting: meeting.clone(),
            emit: on_event.clone(),
            shared: shared.clone(),
            mic,
            sys,
            asr: None,
            llm: None,
            segments: Vec::new(),
            speakers: Default::default(),
            post_ok: true,
            offset_s: 0.0,
            pause_checked_at: 0,
            last_summary_at: 0.0,
            stopped_at: None,
            t0_wall,
            timing_saved_at: Instant::now(),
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
        let at = chrono::Local::now().to_rfc3339();
        {
            let mut p = self.shared.paused.lock().unwrap();
            if p.0.is_some() {
                return;
            }
            p.0 = Some(Instant::now());
        }
        let at_s = self.shared.t0.elapsed().as_secs_f64();
        self.shared.pauses.lock().unwrap().push((at_s, None));
        for b in &self.buffers {
            b.set_discard(true);
        }
        let _ = self.tx.send(Command::Pause { at, at_s });
    }

    pub fn resume(&self) {
        let at = chrono::Local::now().to_rfc3339();
        {
            let mut p = self.shared.paused.lock().unwrap();
            let Some(since) = p.0.take() else { return };
            p.1 += since.elapsed();
        }
        let at_s = self.shared.t0.elapsed().as_secs_f64();
        if let Some(p) = self.shared.pauses.lock().unwrap().last_mut().filter(|p| p.1.is_none()) {
            p.1 = Some(at_s);
        }
        for b in &self.buffers {
            b.set_discard(false);
        }
        let _ = self.tx.send(Command::Resume { at, at_s });
    }

    pub fn is_paused(&self) -> bool {
        self.shared.is_paused()
    }

    /// Ask for a "summary so far" (swaps Whisper out and the LLM in, then back).
    pub fn summarize(&self) {
        let _ = self.tx.send(Command::Summarize);
    }

    /// Stop recording. Returns immediately; the session finishes transcription, writes the final
    /// summary if `summarize` (and enough was said), and emits `Finished`.
    pub fn stop(&self, summarize: bool) {
        let at = chrono::Local::now().to_rfc3339();
        self.stop_capture();
        (self.emit)(SessionEvent::Stopping);
        let _ = self.tx.send(Command::Stop { summarize, at });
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
    Finished,
    Discarded,
}

struct Worker {
    cfg: Config,
    /// The screenshot setting, read live at the stop scan (spec 027 D5).
    shots: crate::screenshots::SettingsSource,
    /// `recording.lock`, held until `finished` and `ended_at` are written (spec 027 D17). A crash
    /// releases it with the process.
    recording: Option<crate::lockfile::FileLock>,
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
    /// Every post-call step that needs the audio succeeded (spec 011).
    post_ok: bool,
    /// Named voices once speakers are separated (spec 003).
    speakers: std::collections::BTreeMap<String, crate::model::SpeakerInfo>,
    /// Meeting time (s) at which the next chunk starts.
    offset_s: f64,
    /// Buffer length when we last looked for a pause to cut at (avoid rescanning every 100 ms).
    pause_checked_at: usize,
    /// Meeting time of the last "summary so far" (for the automatic cadence, spec 015).
    last_summary_at: f64,
    /// Wall-clock time Stop was pressed (carried by the command): the meeting's `ended_at`
    /// (spec 027 D4).
    stopped_at: Option<String>,
    /// Wall-clock time of meeting time 0, RFC 3339 with ms, for `timing.json` (spec 021).
    t0_wall: String,
    /// When `timing.json` was last written: every ~60 s, and at stop.
    timing_saved_at: Instant,
}

impl Worker {
    fn run(&mut self, rx: Receiver<Command>) {
        let result = self.run_inner(rx);
        self.asr = None;
        self.llm = None;
        self.set(Kind::Whisper, ModelState::Off);
        self.shared.running.store(false, Ordering::Relaxed);
        let discarded = match result {
            Ok(Outcome::Discarded) => true,
            Ok(Outcome::Finished) => false,
            Err(e) => {
                self.post_ok = false;
                self.error(format!("{e:#}"));
                false
            }
        };
        if discarded {
            if let Err(e) = std::fs::remove_dir_all(&self.dir) {
                self.error(format!("could not delete the discarded recording: {e}"));
            }
            (self.emit)(SessionEvent::Discarded { meeting_id: self.meeting.id.clone() });
            return;
        }
        let duration = self.recorded_duration();
        let processed = self.post_ok;
        let ended_at = self.stopped_at.clone().unwrap_or_else(|| chrono::Local::now().to_rfc3339());
        match self.store.update_meta(&self.meeting.id, |m| close_meeting(m, duration, &ended_at, processed)) {
            Ok(m) => self.meeting = m,
            Err(_) => {
                close_meeting(&mut self.meeting, duration, &ended_at, processed);
                let _ = self.store.save_meta(&self.meeting);
            }
        }
        // Finished is on disk: other meetings' scans now use its real window (D17).
        self.recording = None;
        // Spec 027: match the screenshots taken during the call (the after-margin and later
        // files come with the re-scan when the meeting is opened).
        if let Err(e) = crate::screenshots::scan_at_stop(&self.store, self.shots.as_ref(), &self.meeting.id, chrono::Local::now().fixed_offset()) {
            self.error(format!("matching screenshots: {e:#}"));
        }
        // Spec 011: with "delete after processing", the audio goes now.
        if !processed {
            (self.emit)(SessionEvent::Finished { meeting: self.meeting.clone() });
            return;
        }
        match crate::retention::apply(&self.store, &self.cfg.audio, chrono::Local::now().fixed_offset(), Some(&self.meeting.id), false) {
            Ok(freed) if !freed.is_empty() => {
                self.notice("Audio deleted after processing, as set in Settings — the transcript and notes are kept.");
                if let Ok(m) = self.store.load(&self.meeting.id) {
                    self.meeting = m.meta;
                }
            }
            Ok(_) => {}
            Err(e) => self.error(format!("deleting audio: {e:#}")),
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
        let mut final_summary = true;
        let mut pending_summary = false;
        let mut flush = false;
        let min_chunk = (pace.min_chunk_s * SAMPLE_RATE) as usize;

        loop {
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    Command::Summarize => pending_summary = true,
                    Command::Pause { at, at_s } => {
                        // Capture is already discarding; what's buffered goes before the pause.
                        flush = true;
                        let pause = Pause { at_s, from: at, to: None };
                        self.update_meta(|m| m.pauses.push(pause));
                        (self.emit)(SessionEvent::Paused { at_s });
                    }
                    Command::Resume { at, at_s } => {
                        self.update_meta(|m| {
                            if let Some(p) = m.pauses.last_mut().filter(|p| p.to.is_none()) {
                                p.to = Some(at);
                            }
                        });
                        (self.emit)(SessionEvent::Resumed { at_s });
                    }
                    Command::Discard => {
                        self.mic.stop();
                        self.sys.stop();
                        let _ = mic_wav.finish();
                        let _ = sys_wav.finish();
                        return Ok(Outcome::Discarded);
                    }
                    Command::Stop { summarize, at } if !stopping => {
                        stopping = true;
                        self.stopped_at = Some(at);
                        final_summary = summarize;
                        self.mic.stop();
                        self.sys.stop();
                        (self.emit)(SessionEvent::Step { step: "transcribing".into() });
                    }
                    Command::Stop { .. } => {}
                }
            }

            if self.timing_saved_at.elapsed() >= TIMING_EVERY {
                self.save_timing();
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
                self.summarize(SummaryKind::Partial);
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        mic_wav.finish()?;
        sys_wav.finish()?;
        // the captures have stopped: their last reads are the last anchors
        self.save_timing();
        if !live || self.cfg.workflow.transcript_after {
            (self.emit)(SessionEvent::Step { step: pipeline::STEP_TRACKS.into() });
            let client = self.asr.as_ref().map(|(_, client)| client);
            let hooks = pipeline::Hooks { progress: &|_, _| {}, yield_gpu: &|| false };
            match pipeline::transcribe_tracks(&self.store, &self.cfg, &self.meeting.id, client, &hooks) {
                Ok(pipeline::TrackResult::Done(_)) => self.segments = self.store.load(&self.meeting.id)?.segments,
                Ok(pipeline::TrackResult::Skipped(reason)) => {
                    self.post_ok = false;
                    self.notice(&reason);
                }
                Err(e) => {
                    self.post_ok = false;
                    self.error(format!("Per-track transcription failed — the live transcript is kept: {e:#}"));
                }
            }
        }
        // Whisper isn't needed any more; free the GPU before the CPU and summary steps.
        self.asr = None;
        self.set(Kind::Whisper, ModelState::Off);
        if !self.cfg.workflow.speakers_after {
            // turned off in Settings (spec 015)
        } else if !self.segments.is_empty() {
            (self.emit)(SessionEvent::Step { step: pipeline::STEP_SPEAKERS.into() });
            match pipeline::separate_speakers(&self.store, &self.cfg, &self.meeting.id) {
                Ok(StepResult::Done { .. }) => match self.store.load(&self.meeting.id) {
                    Ok(m) => {
                        self.segments = m.segments;
                        self.speakers = m.speakers;
                    }
                    Err(e) => self.error(format!("reloading the transcript: {e:#}")),
                },
                Ok(StepResult::Skipped(msg)) => {
                    self.post_ok = false;
                    self.notice(&msg);
                }
                Err(e) => {
                    self.post_ok = false;
                    self.error(format!("speaker separation failed (the transcript is kept as is): {e:#}"));
                }
            }
        }
        if !final_summary || !self.cfg.workflow.notes_after {
            // the user stopped without a summary, or turned notes off in Settings
        } else if self.word_count() >= MIN_WORDS_TO_SUMMARIZE {
            (self.emit)(SessionEvent::Step { step: "summarizing".into() });
            self.summarize(SummaryKind::Final);
        } else {
            self.notice("Too little was said for a summary — the transcript is saved.");
        }
        (self.emit)(SessionEvent::Step { step: "saving".into() });
        Ok(Outcome::Finished)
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
        let Some((_, client)) = &self.asr else { return };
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
                        self.error(format!("saving transcript: {e:#}"));
                    }
                    self.segments.push(seg.clone());
                    (self.emit)(SessionEvent::Segment { segment: seg });
                }
            }
            Err(e) => self.error(format!("transcription failed for {:.0}–{:.0} s: {e:#}", offset, offset + len_s)),
        }
    }

    /// Write `timing.json` from both tracks' anchors (spec 021), atomically.
    fn save_timing(&mut self) {
        self.timing_saved_at = Instant::now();
        let t = timing_file(&self.t0_wall, &self.mic.buffer.clock(), &self.sys.buffer.clock());
        if let Err(e) = self.store.save_timing(&self.meeting.id, &t) {
            self.error(format!("saving timing.json: {e:#}"));
        }
    }

    /// `duration_s`: recorded time, from the tracks' clocks without the pauses (spec 021).
    fn recorded_duration(&self) -> f64 {
        let pauses = self.shared.pauses.lock().unwrap().clone();
        recorded_duration(&[self.mic.buffer.clock(), self.sys.buffer.clock()], &pauses).unwrap_or(self.offset_s)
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

    /// Swap Whisper out, run the LLM, swap Whisper back in (partial only).
    fn summarize(&mut self, kind: SummaryKind) {
        if kind == SummaryKind::Partial && self.word_count() < MIN_WORDS_TO_SUMMARIZE {
            self.notice("Not enough has been said yet to summarize.");
            return;
        }
        // Spec 015: Whisper gives the GPU up only when both models need it and don't share it.
        let swapped = kind == SummaryKind::Final || self.cfg.live_swaps();
        if swapped {
            if let Some((server, _)) = self.asr.take() {
                server.stop();
            }
            self.set(Kind::Whisper, ModelState::Off);
        }
        let device = if kind == SummaryKind::Final { self.cfg.workflow.notes_device } else { self.cfg.live_devices().1 };
        self.set(Kind::Llm, ModelState::Loading);
        let mut grounded = None;
        let mut fallback = None;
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
            let text = prompts::transcript_text(&self.segments, &self.speakers, lang);
            let out = match kind {
                SummaryKind::Partial => client.complete(&prompts::partial(&text, lang), 350),
                // Spec 005: checked notes with citations; plain summary only if extraction fails.
                SummaryKind::Final => match notes::extract(&client, &self.segments, &self.speakers, &self.meeting, &self.cfg) {
                    Ok(n) => {
                        let c = Completion { text: notes::to_markdown(&n, lang), gen_tokens_per_s: n.gen_tokens_per_s };
                        grounded = Some(n);
                        Ok(c)
                    }
                    Err(e) => {
                        fallback = Some(format!("{e:#}"));
                        client.complete(&prompts::final_summary(&text, lang), 700)
                    }
                },
            };
            if kind == SummaryKind::Partial && !swapped {
                keep = Some(server);
            } else {
                server.stop();
            }
            out
        });
        let kept = keep.is_some();
        self.llm = keep.map(|s| (s, device));
        self.set(Kind::Llm, if kept { ModelState::Ready } else { ModelState::Off });
        if let Some(n) = grounded {
            match self.store.save_notes(&self.meeting.id, &n) {
                Ok(()) => {
                    let _ = pipeline::mark_done(&self.store, &self.meeting.id, pipeline::STEP_NOTES);
                }
                Err(e) => { self.post_ok = false; self.error(format!("saving notes: {e:#}")); }
            }
        }
        if kind == SummaryKind::Final && (fallback.is_some() || result.is_err()) {
            self.post_ok = false;
        }
        if let Some(why) = fallback {
            self.notice(&format!("Couldn't write checked notes ({why}); wrote a plain summary instead."));
        }
        match result {
            Ok(c) => {
                let summary = Summary {
                    kind,
                    at_s: self.offset_s,
                    text: c.text,
                    model: self.cfg.llm_name(),
                    gen_tokens_per_s: c.gen_tokens_per_s,
                };
                if let Err(e) = self.store.add_summary(&self.meeting.id, &summary) {
                    self.post_ok = false;
                    self.error(format!("saving summary: {e:#}"));
                }
                (self.emit)(SessionEvent::Summary { summary });
            }
            Err(e) => self.error(format!("summary failed: {e:#}")),
        }
        if kind == SummaryKind::Partial && swapped && self.cfg.workflow.live_transcript {
            self.start_asr();
        }
    }

    fn start_asr(&mut self) {
        self.set(Kind::Whisper, ModelState::Loading);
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

/// How often `timing.json` is rewritten while recording, so a crash keeps most of it.
const TIMING_EVERY: Duration = Duration::from_secs(60);

/// `timing.json` from the two tracks' clocks; a track with no samples yet is left out.
pub(crate) fn timing_file(t0: &str, mic: &crate::timing::TrackClock, call: &crate::timing::TrackClock) -> crate::timing::TimingFile {
    use crate::timing::{TrackAnchors, Tracks};
    let track = |c: &crate::timing::TrackClock| Some(c.live_anchors()).filter(|a| !a.is_empty()).map(|anchors| TrackAnchors { anchors });
    crate::timing::TimingFile { version: crate::timing::VERSION, sample_rate: SAMPLE_RATE, t0: t0.into(), tracks: Tracks { mic: track(mic), call: track(call) } }
}

/// Recorded time: the meeting time of the later-ending track's last sample, minus the pauses
/// (an open one runs to the end). `None` when neither track has a sample.
pub(crate) fn recorded_duration(clocks: &[crate::timing::TrackClock], pauses: &[(f64, Option<f64>)]) -> Option<f64> {
    let end = clocks.iter().filter_map(|c| c.known_until()).reduce(f64::max)?;
    let closed: Vec<(f64, f64)> = pauses.iter().map(|&(a, b)| (a, b.unwrap_or(end))).collect();
    Some(crate::timing::recorded_s(end, &closed))
}

pub(crate) fn tail_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta_at(name: &str, started: &str, pauses: Vec<Pause>) -> MeetingMeta {
        let store_dir = std::env::temp_dir().join(format!("fofoca-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store_dir);
        let store = Store::new(&store_dir).unwrap();
        let mut m = store.create(&StartInfo { started_at: Some(started.into()), ..Default::default() }).unwrap();
        m.pauses = pauses;
        let _ = std::fs::remove_dir_all(&store_dir);
        m
    }

    #[test]
    fn stop_keeps_the_pressed_time_even_when_the_worker_is_late() {
        // Stop pressed at 14:30:00; the worker, busy with a summary, handles it at 14:31:10.
        let (pressed, handled) = ("2026-12-10T14:30:00-03:00", "2026-12-10T14:31:10-03:00");
        let cmd = Command::Stop { summarize: true, at: pressed.into() };
        let Command::Stop { at, .. } = cmd else { unreachable!() };
        let mut m = meta_at("late-worker", "2026-12-10T14:00:00-03:00", vec![]);
        close_meeting(&mut m, 1800.0, &at, true);
        assert_eq!(m.ended_at.as_deref(), Some(pressed));
        assert_ne!(m.ended_at.as_deref(), Some(handled));
        assert!(m.finished && m.processed);
    }

    #[test]
    fn stop_during_a_pause_closes_it_at_the_stop_time() {
        let open = Pause { at_s: 1500.0, from: "2026-12-10T14:25:00-03:00".into(), to: None };
        let mut m = meta_at("stop-in-pause", "2026-12-10T14:00:00-03:00", vec![open]);
        close_meeting(&mut m, 1500.0, "2026-12-10T14:31:00-03:00", false);
        assert_eq!(m.pauses[0].to.as_deref(), Some("2026-12-10T14:31:00-03:00"));
        let w = |s: &str| crate::screenshots::meeting_time(&m, chrono::DateTime::parse_from_rfc3339(s).unwrap());
        assert_eq!(w("2026-12-10T14:28:00-03:00"), None, "inside the last pause: not matched");
        assert_eq!(w("2026-12-10T14:32:00-03:00").map(|p| p.place), Some(crate::screenshots::Place::After), "the after-margin starts at Stop");
    }

    #[test]
    fn duration_is_recorded_time_and_timing_holds_both_tracks() {
        use crate::timing::TrackClock;
        let (mut mic, mut call) = (TrackClock::default(), TrackClock::default());
        fn read(c: &mut [&mut TrackClock; 2], from: u32, to: u32) {
            for i in from..=to {
                let t = i as f64 / 10.0;
                c[0].read(t, 1600);
                c[1].read(t + 0.085, 1600);
            }
        }
        read(&mut [&mut mic, &mut call], 1, 299);
        // paused from 30 to 50 s: no kept reads
        mic.pause();
        call.pause();
        mic.resume();
        call.resume();
        read(&mut [&mut mic, &mut call], 501, 600);
        let d = recorded_duration(&[mic.clone(), call.clone()], &[(30.0, Some(50.0))]).unwrap();
        assert!((d - 40.085).abs() < 1e-6, "{d}");
        assert_eq!(recorded_duration(&[TrackClock::default()], &[]), None);
        let open = recorded_duration(&[mic.clone()], &[(55.0, None)]).unwrap();
        assert!((open - 55.0).abs() < 1e-6, "an open pause runs to the end: {open}");
        let f = timing_file("2026-12-10T14:00:00.000-03:00", &mic, &call);
        assert_eq!(f.tracks.mic.unwrap().anchors[0], (0.0, 0));
        assert!((f.tracks.call.unwrap().anchors[0].0 - 0.085).abs() < 1e-9);
        assert!(timing_file("x", &TrackClock::default(), &call).tracks.mic.is_none());
    }

    #[test]
    fn tail_is_char_safe() {
        assert_eq!(tail_chars("ação", 2), "ão");
        assert_eq!(tail_chars("ab", 10), "ab");
    }

    #[test]
    fn events_serialize_with_type_tag() {
        let e = SessionEvent::Step { step: "saving".into() };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"type":"step","step":"saving"}"#);
    }
}
