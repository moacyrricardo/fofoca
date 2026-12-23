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
        Self::start_gated(cfg, store, info, on_event, shots, None)
    }

    /// [`Session::start`] whose first model load waits for `gate` (spec 028: background steps
    /// cancelled by this recording give the GPU back first). Capture starts at once either way.
    pub fn start_gated(cfg: Config, store: Store, info: &StartInfo, on_event: EventSink, shots: crate::screenshots::SettingsSource, gate: Option<Gate>) -> Result<Session> {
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
            gate,
            offset_s: 0.0,
            grid_a: 0.0,
            taken: [0, 0],
            pause_checked_at: 0,
            last_summary_at: 0.0,
            stopped_at: None,
            t0_wall,
            timing_saved_at: Instant::now(),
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

    /// Stop recording. Returns immediately; the session finishes the live transcript, queues the
    /// after-call steps (notes only if `summarize`) and emits `Finished`.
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
    /// Stopped; `summarize` is false when the user stopped without a summary.
    Finished { summarize: bool },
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
    /// Waited for before the first model load.
    gate: Option<Gate>,
    /// Meeting time (s) the live transcript has reached; only schedules partial summaries now
    /// (spec 021: the timeline is the tracks' maps).
    offset_s: f64,
    /// Meeting time where the next live chunk starts (spec 021 §2).
    grid_a: f64,
    /// Samples taken from each track's buffer (and written to its WAV) so far: the file position
    /// of the buffer's first sample.
    taken: [u64; 2],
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
        // Recorded time from the tracks' clocks (spec 021).
        let duration = self.recorded_duration();
        // Stop's press time, not the worker's (spec 027 D4).
        let ended_at = self.stopped_at.clone().unwrap_or_else(|| chrono::Local::now().to_rfc3339());
        // Spec 027 D5: the setting as it is at Stop decides whether the scan is queued.
        let screenshots = (self.shots)().enabled;
        let handoff = Handoff { duration_s: duration, ended_at: &ended_at, summarize, capture_failed, live_failed: self.live_failed, screenshots };
        match hand_off(&self.store, &self.cfg, &self.meeting.id, &handoff) {
            Ok(m) => self.meeting = m,
            // No graph was written: the meeting stays unprocessed with its audio, and its empty
            // `queued` tells whoever waits for this `Finished` (a quit) that nothing is queued.
            Err(e) => {
                self.error(format!("saving the meeting: {e:#}"));
                close_meeting(&mut self.meeting, duration, &ended_at, false);
                self.meeting.queued.clear();
                let _ = self.store.save_meta(&self.meeting);
            }
        }
        // Finished is on disk: other meetings' scans now use its real window (027 D17). The stop
        // scan itself is the graph's `screenshots` step, after `Finished` (spec 028).
        self.recording = None;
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
                        summarize_after = summarize;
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
            let n = if live {
                self.next_chunk(chunk, min_chunk, stopping, &mut flush, &mut mic_wav, &mut sys_wav)?
            } else {
                // record only: nothing is mixed, every sample goes to its WAV as it comes
                self.drain(&mut mic_wav, &mut sys_wav)?;
                0
            };
            if n > 0 {
                continue; // drain the backlog before anything else
            }
            if stopping {
                // samples a map placed before the last chunk (late reads) stay in the WAV for 020
                self.drain(&mut mic_wav, &mut sys_wav)?;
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
        // the captures have stopped: their last reads are the last anchors. The after-call steps
        // map through this file (spec 021); a failed write is a failed save, so the meeting is
        // never processed by its graph and keeps its audio
        let t = timing_file(&self.t0_wall, &self.mic.buffer.clock(), &self.sys.buffer.clock());
        save_final_timing(&self.store, &self.meeting.id, &t)?;
        Ok(Outcome::Finished { summarize: summarize_after })
    }

    /// Cut the next live chunk on the meeting-time grid (spec 021 §2): a meeting-time interval
    /// `[a, b)` that each track fills through its own map, zeros where it has a gap. `b` is chosen
    /// as before (`quiet_cut` / `pause_cut` on the gridded audio), once both clocks have passed
    /// it. Each track's samples go to its WAV as they're taken. Returns the chunk's length in
    /// samples, 0 when there's nothing to cut yet.
    fn next_chunk(&mut self, chunk: usize, min_chunk: usize, stopping: bool, flush: &mut bool, mic_wav: &mut WavAppender, sys_wav: &mut WavAppender) -> Result<usize> {
        use crate::timing::{chunk_end, chunk_start, cut_before_gap, gridded, taken_through, TimeMap, TrackView};
        let rate = SAMPLE_RATE as f64;
        let (mc, sc) = (self.mic.buffer.clock(), self.sys.buffer.clock());
        let (mm, sm) = (TimeMap::from_anchors(&mc.live_anchors(), SAMPLE_RATE), TimeMap::from_anchors(&sc.live_anchors(), SAMPLE_RATE));
        let (a, limit) = chunk_start([&mm, &sm], self.grid_a, SAMPLE_RATE);
        self.grid_a = a;
        let known = [mc.known_until(), sc.known_until()];
        let ended = [self.mic.buffer.ended(), self.sys.buffer.ended()];
        let to_gap = cut_before_gap(known, ended, a, limit, SAMPLE_RATE);
        let limit = limit.unwrap_or(f64::INFINITY);
        let span = |take_all| chunk_end(known, ended, take_all).map_or(0, |e| ((e.min(limit) - a).max(0.0) * rate).floor() as usize);
        let grid = |len: usize| {
            let peek = |buf: &TrackBuffer, map: &TimeMap, first: u64| {
                let need = (map.file_at_or_after(a + len as f64 / rate) * rate).round() as i64 - first as i64 + 1;
                let samples = buf.peek(need.max(0) as usize);
                gridded(&TrackView { map, samples: &samples, first }, a, len, SAMPLE_RATE)
            };
            (peek(&self.mic.buffer, &mm, self.taken[0]), peek(&self.sys.buffer, &sm, self.taken[1]))
        };
        let available = span(false);
        let (n, audio) = if available >= chunk {
            let (m, s) = grid(chunk);
            (audio::quiet_cut(&m, &s, chunk, 3 * SAMPLE_RATE as usize), Some((m, s)))
        } else if stopping || *flush {
            *flush = false;
            let n = span(true);
            (n, Some(grid(n)))
        } else if to_gap > 0 {
            // both clocks are past a shared gap: what's before it goes now, even under the minimum
            (to_gap, Some(grid(to_gap)))
        } else if min_chunk > 0 && self.asr.is_some() && available >= min_chunk && available >= self.pause_checked_at + SAMPLE_RATE as usize / 2 {
            // Whisper is idle and there's no backlog: end the chunk at the first natural
            // pause instead of waiting for a full one (spec 010).
            self.pause_checked_at = available;
            let (m, s) = grid(available);
            (audio::pause_cut(&m, &s, min_chunk, chunk).unwrap_or(0), Some((m, s)))
        } else {
            (0, None)
        };
        let Some((mut m, mut s)) = audio.filter(|_| n > 0) else { return Ok(0) };
        m.truncate(n);
        s.truncate(n);
        let b = a + n as f64 / rate;
        for (i, (buf, map, wav)) in [(&self.mic.buffer, &mm, &mut *mic_wav), (&self.sys.buffer, &sm, &mut *sys_wav)].into_iter().enumerate() {
            let k = taken_through(map, b, self.taken[i], buf.len(), SAMPLE_RATE);
            wav.append(&buf.take(k))?;
            self.taken[i] += k as u64;
        }
        self.pause_checked_at = 0;
        self.grid_a = b;
        self.offset_s = b;
        self.transcribe_chunk(&m, &s, a);
        Ok(n)
    }

    /// Everything still buffered goes to the WAVs (record only, and at stop).
    fn drain(&mut self, mic_wav: &mut WavAppender, sys_wav: &mut WavAppender) -> Result<()> {
        for (i, (buf, wav)) in [(&self.mic.buffer, &mut *mic_wav), (&self.sys.buffer, &mut *sys_wav)].into_iter().enumerate() {
            let s = buf.take(usize::MAX);
            wav.append(&s)?;
            self.taken[i] += s.len() as u64;
        }
        let known = [self.mic.buffer.clock().known_until(), self.sys.buffer.clock().known_until()];
        if let Some(end) = known.into_iter().flatten().reduce(f64::max) {
            self.offset_s = self.offset_s.max(end);
        }
        Ok(())
    }

    /// Transcribe one gridded chunk starting at meeting time `a`.
    fn transcribe_chunk(&mut self, mic: &[i16], sys: &[i16], a: f64) {
        let len_s = mic.len().max(sys.len()) as f64 / SAMPLE_RATE as f64;
        let offset = a;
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
                for seg in place_cues(raw, mic, sys, offset) {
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

/// How often `timing.json` is rewritten while recording, so a crash keeps most of it.
const TIMING_EVERY: Duration = Duration::from_secs(60);

/// `timing.json` from the two tracks' clocks; a track with no samples yet is left out.
/// The last `timing.json` write, at Stop (spec 021). The join, speaker turns and replay map
/// through it, and without it they'd use a stale periodic snapshot or identity maps. So the error
/// goes up: `run` keeps the meeting unprocessed, and "delete after processing" keeps the WAVs.
/// When only the rename failed, the data stays in `timing.tmp`.
pub(crate) fn save_final_timing(store: &Store, id: &str, t: &crate::timing::TimingFile) -> Result<()> {
    use anyhow::Context;
    store.save_timing(id, t).context(
        "saving timing.json at Stop — the audio and the live transcript are kept, but the after-call steps didn't run",
    )
}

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

/// Lines from a gridded chunk starting at meeting time `a`: chunk position `x` is meeting time
/// `a + x`, for the line and every word, and You/Call is guessed from the same seconds of both
/// tracks (spec 021 §2).
pub(crate) fn place_cues(raw: Vec<crate::whisper::RawSegment>, mic: &[i16], sys: &[i16], a: f64) -> Vec<Segment> {
    raw.into_iter()
        .map(|r| Segment {
            speaker: None,
            start: a + r.start,
            end: a + r.end,
            track: audio::attribute(mic, sys, r.start, r.end),
            words: r.words.into_iter().map(|w| Word { start: a + w.start, end: a + w.end, ..w }).collect(),
            text: r.text,
        })
        .collect()
}

/// What Stop writes (spec 028, D9): the meeting is finished and its after-call steps queued, in
/// one write. Nothing is processed here: the scheduler starts the steps once the session has
/// emitted `Finished` and given the recording slot back.
/// What the session knows when it hands a stopped meeting over (spec 028, D9).
struct Handoff<'a> {
    duration_s: f64,
    /// Stop's press time (spec 027 D4).
    ended_at: &'a str,
    /// False when the user stopped without a summary.
    summarize: bool,
    /// A WAV write or its finalization failed.
    capture_failed: bool,
    /// Some speech never reached the live transcript.
    live_failed: bool,
    /// Screenshots are on: the stop scan (spec 027) is queued as the `screenshots` step.
    screenshots: bool,
}

fn hand_off(store: &Store, cfg: &Config, id: &str, h: &Handoff) -> Result<MeetingMeta> {
    let mut steps = pipeline::after_call_graph(cfg, h.summarize);
    if h.screenshots {
        steps.insert(0, pipeline::Step::Screenshots);
    }
    // A per-track transcript (`merge`) replaces a live one that lost speech; without it, the gap
    // is the saved transcript and the meeting is never processed by this graph.
    let unreplaced = h.live_failed && !steps.contains(&pipeline::Step::Merge);
    // `finished`, `ended_at` and the open pause closed (spec 027 D4) go in the graph's write.
    pipeline::queue_graph(store, id, &steps, |m| {
        close_meeting(m, h.duration_s, h.ended_at, false);
        if h.capture_failed {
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
    use crate::model::Track;

    /// A Stop pressed at a fixed time.
    fn stopped(duration_s: f64, summarize: bool, capture_failed: bool, live_failed: bool) -> Handoff<'static> {
        Handoff { duration_s, ended_at: "2026-11-20T10:00:42-03:00", summarize, capture_failed, live_failed, screenshots: false }
    }

    fn meta_at(name: &str, started: &str, pauses: Vec<Pause>) -> MeetingMeta {
        let store_dir = std::env::temp_dir().join(format!("fofoca-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store_dir);
        let store = Store::new(&store_dir).unwrap();
        let mut m = store.create(&StartInfo { started_at: Some(started.into()), ..Default::default() }).unwrap();
        m.pauses = pauses;
        let _ = std::fs::remove_dir_all(&store_dir);
        m
    }

    /// A meeting folder whose `timing.json` write fails (`timing.tmp` is a folder), with or
    /// without an earlier periodic snapshot.
    fn failing_timing_store(name: &str, snapshot: Option<&crate::timing::TimingFile>) -> (Store, String, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("fofoca-final-timing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir).unwrap();
        let m = store.create(&StartInfo::default()).unwrap();
        if let Some(t) = snapshot {
            store.save_timing(&m.id, t).unwrap();
        }
        std::fs::create_dir(store.dir(&m.id).join("timing.tmp")).unwrap();
        (store, m.id, dir)
    }

    #[test]
    fn a_failed_final_timing_write_is_an_error_without_a_snapshot() {
        let (mic, call) = (crate::timing::TrackClock::default(), crate::timing::TrackClock::default());
        let (store, id, dir) = failing_timing_store("absent", None);
        let t = timing_file("2026-12-10T14:00:00.000-03:00", &mic, &call);
        assert!(save_final_timing(&store, &id, &t).is_err());
        assert!(store.timing(&id).unwrap().is_none(), "nothing to map through: the steps must not run");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_final_timing_write_is_an_error_over_a_stale_snapshot() {
        use crate::timing::TrackClock;
        let (mut mic, mut call) = (TrackClock::default(), TrackClock::default());
        for c in [&mut mic, &mut call] {
            c.read(0.1, 1600);
        }
        let stale = timing_file("2026-12-10T14:00:00.000-03:00", &mic, &call);
        for c in [&mut mic, &mut call] {
            c.read(70.0, 1600);
        }
        let last = timing_file("2026-12-10T14:00:00.000-03:00", &mic, &call);
        assert_ne!(stale, last, "the final write holds the anchors after the snapshot");
        let (store, id, dir) = failing_timing_store("stale", Some(&stale));
        assert!(save_final_timing(&store, &id, &last).is_err());
        assert_eq!(store.timing(&id).unwrap(), Some(stale), "only the stale snapshot is on disk: the steps must not run");
        let _ = std::fs::remove_dir_all(dir);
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

    // ---- the live grid (spec 021 §2): synthetic tracks and a stub ASR

    use crate::timing::{chunk_end, gridded, TimeMap, TrackView};
    use crate::whisper::RawSegment;
    const SR: f64 = 16_000.0;

    /// `secs` of silence with a burst at file seconds `[from, to)`.
    fn track(secs: f64, bursts: &[(f64, f64)]) -> Vec<i16> {
        let mut v = vec![0i16; (secs * SR) as usize];
        for &(a, b) in bursts {
            v[(a * SR) as usize..(b * SR) as usize].fill(8000);
        }
        v
    }

    /// A stub ASR: one cue (with one word) over each stretch of sound in the mixed chunk.
    fn stub_asr(mix: &[i16]) -> Vec<RawSegment> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < mix.len() {
            if mix[i] == 0 { i += 1; continue; }
            let a = i;
            while i < mix.len() && mix[i] != 0 { i += 1; }
            let (s, e) = (a as f64 / SR, i as f64 / SR);
            out.push(RawSegment { start: s, end: e, text: "invented line".into(), words: crate::whisper::approx_words(s, e, "invented line") });
        }
        out
    }

    fn live_lines(mic: (&TimeMap, &[i16]), call: (&TimeMap, &[i16]), a: f64, secs: f64) -> Vec<Segment> {
        let len = (secs * SR) as usize;
        let gm = gridded(&TrackView { map: mic.0, samples: mic.1, first: 0 }, a, len, 16_000);
        let gs = gridded(&TrackView { map: call.0, samples: call.1, first: 0 }, a, len, 16_000);
        place_cues(stub_asr(&audio::mix(&gm, &gs)), &gm, &gs, a)
    }

    #[test]
    fn live_mic_gap_pairs_both_tracks_by_meeting_time() {
        // the mic loses 5 s at minute 1; the call is continuous
        let mic_map = TimeMap::from_anchors(&[(0.0, 0), (60.0, 960_000), (65.0, 960_000), (120.0, 1_840_000)], 16_000);
        let call_map = TimeMap::from_anchors(&[(0.0, 0), (120.0, 1_920_000)], 16_000);
        // a call burst at meeting 75–76; a mic-only burst at meeting 80–81 (mic file 75–76)
        let mic = track(115.0, &[(75.0, 76.0)]);
        let call = track(120.0, &[(75.0, 76.0)]);
        let lines = live_lines((&mic_map, &mic), (&call_map, &call), 70.0, 30.0);
        let at = |t: f64| lines.iter().find(|l| (l.start - t).abs() < 0.01).map(|l| l.track);
        assert_eq!(at(75.0), Some(Track::Call));
        assert_eq!(at(80.0), Some(Track::You), "the mic-only burst is You, at its meeting time");
        // paired by sample index (before 021): the mic burst is compared with the call's burst
        let (m, c) = (&mic[70 * 16_000..100 * 16_000], &call[70 * 16_000..100 * 16_000]);
        assert_eq!(audio::attribute(m, c, 5.0, 6.0), Track::Call, "the wrong seconds: the mic burst reads as Call");
    }

    #[test]
    fn live_call_gap_keeps_later_cues_at_their_meeting_time() {
        // a chunk starting at 50 s; the call loses 60–65 s; a call burst at meeting 68 s (file 63)
        let call_map = TimeMap::from_anchors(&[(0.0, 0), (60.0, 960_000), (65.0, 960_000), (120.0, 1_840_000)], 16_000);
        let mic_map = TimeMap::from_anchors(&[(0.0, 0), (120.0, 1_920_000)], 16_000);
        let call = track(115.0, &[(63.0, 64.0)]);
        let mic = track(120.0, &[]);
        let lines = live_lines((&mic_map, &mic), (&call_map, &call), 50.0, 30.0);
        assert_eq!(lines.len(), 1);
        let l = &lines[0];
        assert!((l.start - 68.0).abs() < 0.01 && (l.end - 69.0).abs() < 0.01, "{} {}", l.start, l.end);
        assert!(l.words.iter().all(|w| w.start >= 68.0 - 0.01), "words at 68 s and after");
        assert_eq!(l.track, Track::Call);
        // compacted by sample index, the same cue came back at 63 s
        let compacted = place_cues(stub_asr(&call[50 * 16_000..80 * 16_000]), &mic[..30 * 16_000], &call[50 * 16_000..80 * 16_000], 50.0);
        assert!((compacted[0].start - 63.0).abs() < 0.01);
    }

    #[test]
    fn live_mic_tail_is_transcribed_at_its_meeting_times() {
        // the call stops 4 s before the mic; mic speech in its last 4 s
        let mic_map = TimeMap::from_anchors(&[(0.0, 0), (104.0, 1_664_000)], 16_000);
        let call_map = TimeMap::from_anchors(&[(0.0, 0), (100.0, 1_600_000)], 16_000);
        let end = chunk_end([mic_map.end(), call_map.end()], [true, true], false).unwrap();
        assert_eq!(end, 104.0, "the grid runs to the later-ending track");
        let mic = track(104.0, &[(101.0, 103.0)]);
        let call = track(100.0, &[]);
        let lines = live_lines((&mic_map, &mic), (&call_map, &call), 90.0, end - 90.0);
        assert_eq!(lines.len(), 1);
        assert!((lines[0].start - 101.0).abs() < 0.01 && (lines[0].end - 103.0).abs() < 0.01);
        assert_eq!(lines[0].track, Track::You);
    }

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
        let m = hand_off(&store, &Config::default(), &id, &stopped(42.0, false, false, false)).unwrap();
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

        let m = hand_off(&store, &cfg, &id, &stopped(42.0, true, true, false)).unwrap();
        assert_eq!(m.queued, ["retention"]);
        assert!(m.finished && !m.processed, "a failed save is not processed");
        assert_eq!(m.skipped, [pipeline::CAPTURE_FAILED]);
        let m = pipeline::record_outcome(&store, &id, pipeline::Step::Retention, &pipeline::Outcome::Done(None)).unwrap();
        assert!(!m.processed && !crate::retention::should_delete(&m, &policy, now));
        assert!(crate::retention::apply(&store, &policy, now, None, false).unwrap().is_empty());
        assert!(store.dir(&id).join("system.wav").exists());

        // The same graph after a clean save is processed, and the policy applies.
        let m = hand_off(&store, &cfg, &id, &stopped(42.0, true, false, false)).unwrap();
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
        cfg.audio = AudioConfig { keep: crate::config::KeepAudio::AfterProcessing, keep_days: 30 };
        let now = chrono::Local::now().fixed_offset();
        let run = |live_failed: bool| {
            let id = store.create(&StartInfo::default()).unwrap().id;
            for wav in ["mic.wav", "system.wav"] {
                std::fs::write(store.dir(&id).join(wav), audio::wav_bytes(&[300; 16000])).unwrap();
            }
            let m = hand_off(&store, &cfg, &id, &stopped(1.0, true, false, live_failed)).unwrap();
            assert_eq!(m.queued, ["notes", "retention"]);
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let models = pipeline::Models::new();
            let ctx = pipeline::StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
            for step in [Step::Notes, Step::Retention] {
                let o = pipeline::run_step(&store, &cfg, &id, step, &ctx).unwrap();
                pipeline::record_outcome(&store, &id, step, &o).unwrap();
            }
            let m = store.load(&id).unwrap().meta;
            let kept = store.dir(&id).join("system.wav").exists();
            (m.processed, kept, crate::retention::should_delete(&m, &cfg.audio, now))
        };
        assert_eq!(run(true), (false, true, false), "failed live transcript: not processed, audio kept");
        assert_eq!(run(false), (true, false, false), "a genuinely short call: processed, audio deleted");

        // With the per-track transcript in the graph, `merge` replaces the live one: no marker.
        cfg.workflow.transcript_after = true;
        let id = store.create(&StartInfo::default()).unwrap().id;
        assert!(hand_off(&store, &cfg, &id, &stopped(1.0, true, false, true)).unwrap().skipped.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// #53 re-review S4: with only `retention` in the graph, `processed` is settled in the Stop
    /// write itself. A restart before `retention` runs (a fresh store over the same folder)
    /// deletes a successful call's audio by the default policy and keeps it after lost speech
    /// or a failed save.
    #[test]
    fn retention_alone_is_settled_at_stop_and_survives_a_restart() {
        use pipeline::Step;
        let root = std::env::temp_dir().join(format!("fofoca-session-retention-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        cfg.workflow.live_transcript = true;
        (cfg.workflow.transcript_after, cfg.workflow.speakers_after, cfg.workflow.notes_after) = (false, false, false);
        cfg.audio.keep = crate::config::KeepAudio::AfterProcessing; // the policy under test (011)
        let stopped: Vec<(String, bool)> = [(false, false, true), (false, true, false), (true, false, false)]
            .into_iter()
            .map(|(capture_failed, live_failed, processed)| {
                let store = Store::new(&root).unwrap();
                let id = store.create(&StartInfo::default()).unwrap().id;
                std::fs::write(store.dir(&id).join("system.wav"), audio::wav_bytes(&[300; 1600])).unwrap();
                let m = hand_off(&store, &cfg, &id, &stopped(1.0, true, capture_failed, live_failed)).unwrap();
                assert_eq!(m.queued, ["retention"]);
                assert_eq!(m.processed, processed, "settled in the Stop write");
                (id, processed)
            })
            .collect();
        // The app quit before retention ran; this is the next start.
        let store = Store::new(&root).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let models = pipeline::Models::new();
        let ctx = pipeline::StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
        for (id, success) in stopped {
            let m = store.load(&id).unwrap().meta;
            assert_eq!((m.finished, m.queued.clone()), (true, vec!["retention".to_string()]));
            let o = pipeline::run_step(&store, &cfg, &id, Step::Retention, &ctx).unwrap();
            pipeline::record_outcome(&store, &id, Step::Retention, &o).unwrap();
            assert_eq!(store.dir(&id).join("system.wav").exists(), !success, "only a successful call loses its audio");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Spec 027 in the graph: with screenshots on at Stop, the stop scan is queued as the
    /// `screenshots` step (first, it needs nothing), and the scan no longer runs in the session.
    #[test]
    fn stop_queues_the_screenshot_scan_when_screenshots_are_on() {
        let root = std::env::temp_dir().join(format!("fofoca-session-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root).unwrap();
        let id = store.create(&StartInfo::default()).unwrap().id;
        let on = Handoff { screenshots: true, ..stopped(42.0, false, false, false) };
        let m = hand_off(&store, &Config::default(), &id, &on).unwrap();
        assert_eq!(m.queued.first().map(String::as_str), Some("screenshots"));
        assert_eq!(m.ended_at.as_deref(), Some("2026-11-20T10:00:42-03:00"), "ended_at in the same write (027 D4)");
        let off = hand_off(&store, &Config::default(), &id, &stopped(42.0, false, false, false)).unwrap();
        assert!(!off.queued.iter().any(|s| s == "screenshots"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn events_serialize_with_type_tag() {
        let e = SessionEvent::Step { step: "saving".into() };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"type":"step","step":"saving"}"#);
    }
}
