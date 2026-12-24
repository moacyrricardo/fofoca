//! Audio capture through PipeWire's `pw-record` (raw s16le, 16 kHz, mono on stdout).
//!
//! Two captures run per meeting: the default source (microphone) and the default sink's monitor
//! (everything the computer plays — the call).

use anyhow::{Context, Result};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use crate::audio::{bytes_to_samples, rms};
use crate::timing::TrackClock;

#[derive(Clone, Copy, Debug)]
pub enum Source {
    Microphone,
    SystemAudio,
}

/// Samples captured so far but not yet consumed, plus a live level for the UI meters, and the
/// track's anchor clock (spec 021): every kept read is timed in meeting time since `t0`.
pub struct TrackBuffer {
    pub samples: Mutex<Vec<i16>>,
    level_bits: AtomicU32,
    /// While set (Pause, spec 010), captured audio is dropped; the level meter still moves.
    discard: AtomicBool,
    /// Meeting time 0: the session's start.
    t0: Instant,
    /// Anchors of the kept reads. Locked before `samples`, so a read and a pause can't interleave.
    clock: Mutex<TrackClock>,
    /// The reader has stopped (Stop, or the capture process ended).
    ended: AtomicBool,
}

impl Default for TrackBuffer {
    fn default() -> Self {
        TrackBuffer::new(Instant::now())
    }
}

impl TrackBuffer {
    pub fn new(t0: Instant) -> TrackBuffer {
        TrackBuffer { samples: Mutex::default(), level_bits: AtomicU32::default(), discard: AtomicBool::default(), t0, clock: Mutex::default(), ended: AtomicBool::default() }
    }
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }
    fn set_level(&self, v: f32) {
        self.level_bits.store(v.to_bits(), Ordering::Relaxed)
    }
    /// Pause (`true`) or resume: the clock records the pause's start, and its end at the next
    /// kept read (spec 021 §1).
    pub fn set_discard(&self, on: bool) {
        let mut clock = self.clock.lock().unwrap();
        if self.discard.swap(on, Ordering::SeqCst) != on {
            if on { clock.pause() } else { clock.resume() }
        }
    }
    pub fn discarding(&self) -> bool {
        self.discard.load(Ordering::SeqCst)
    }
    /// Append captured samples unless paused, timed now.
    pub fn push(&self, s: &[i16]) {
        self.push_at(s, self.t0.elapsed().as_secs_f64());
    }
    /// Append captured samples unless paused; the read completed at meeting time `t`.
    pub fn push_at(&self, s: &[i16], t: f64) {
        self.set_level(rms(s));
        let mut clock = self.clock.lock().unwrap();
        if !self.discarding() {
            self.samples.lock().unwrap().extend_from_slice(s);
            clock.read(t, s.len() as u64);
        }
    }
    /// A copy of the anchor clock.
    pub fn clock(&self) -> TrackClock {
        self.clock.lock().unwrap().clone()
    }
    /// The reader stopped: the last kept read becomes the last anchor.
    pub fn end(&self) {
        self.clock.lock().unwrap().stop();
        self.ended.store(true, Ordering::SeqCst);
        self.set_level(0.0);
    }
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
    pub fn len(&self) -> usize {
        self.samples.lock().unwrap().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Copy up to `n` samples from the front without consuming them.
    pub fn peek(&self, n: usize) -> Vec<i16> {
        let s = self.samples.lock().unwrap();
        s[..n.min(s.len())].to_vec()
    }
    /// Remove and return up to `n` samples from the front.
    pub fn take(&self, n: usize) -> Vec<i16> {
        let mut s = self.samples.lock().unwrap();
        let n = n.min(s.len());
        s.drain(..n).collect()
    }
}

/// Stops a capture from another thread (e.g. the UI's Stop button while the session worker is
/// busy swapping models). Recording must end the moment the user asks.
#[derive(Clone)]
pub struct CaptureStopper {
    child: Arc<Mutex<Child>>,
    stopped: Arc<AtomicBool>,
}

impl CaptureStopper {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        let mut c = self.child.lock().unwrap();
        let _ = c.kill();
        let _ = c.wait();
    }
}

pub struct Capture {
    child: Arc<Mutex<Child>>,
    reader: Option<JoinHandle<()>>,
    stopped: Arc<AtomicBool>,
    pub buffer: Arc<TrackBuffer>,
}

impl Capture {
    /// Start capturing; reads are timed in meeting time since `t0` (spec 021).
    pub fn start(source: Source, t0: Instant) -> Result<Capture> {
        let mut cmd = Command::new("pw-record");
        cmd.args(["--container", "raw", "--format", "s16", "--rate", "16000", "--channels", "1"]);
        if let Source::SystemAudio = source {
            cmd.args(["-P", "{ stream.capture.sink=true }"]);
        }
        cmd.args(["--latency", "100ms", "-"]).stdout(Stdio::piped()).stderr(Stdio::null());
        crate::proc::die_with_parent(&mut cmd);
        let mut child = cmd.spawn().context("starting pw-record (is PipeWire installed?)")?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let buffer = Arc::new(TrackBuffer::new(t0));
        let stopped = Arc::new(AtomicBool::new(false));
        let (buf, stop) = (buffer.clone(), stopped.clone());
        let reader = std::thread::Builder::new()
            .name(format!("capture-{source:?}"))
            .spawn(move || {
                let mut bytes = [0u8; 3200]; // 0.1 s
                let mut carry = None;
                while !stop.load(Ordering::Relaxed) {
                    match stdout.read(&mut bytes) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let s = bytes_to_samples(&bytes[..n], &mut carry);
                            buf.push(&s);
                        }
                    }
                }
                buf.end();
            })?;
        Ok(Capture { child: Arc::new(Mutex::new(child)), reader: Some(reader), stopped, buffer })
    }

    pub fn stopper(&self) -> CaptureStopper {
        CaptureStopper { child: self.child.clone(), stopped: self.stopped.clone() }
    }

    /// Stop recording. Samples already captured stay in the buffer.
    pub fn stop(&mut self) {
        self.stopper().stop();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_buffer_drops_audio_but_keeps_the_meter() {
        let b = TrackBuffer::default();
        b.push(&[1000; 160]);
        b.set_discard(true);
        b.push(&[3000; 160]);
        assert_eq!(b.len(), 160, "audio during a pause is not kept");
        assert!(b.level() > 0.05, "the meter still shows the mic is live");
        b.set_discard(false);
        b.push(&[1000; 160]);
        assert_eq!(b.len(), 320);
    }

    #[test]
    fn kept_reads_are_anchored_and_a_pause_is_one_gap() {
        let b = TrackBuffer::default();
        for i in 1..=100 {
            b.push_at(&[0; 1600], i as f64 / 10.0);
        }
        b.set_discard(true);
        for i in 101..=400 {
            b.push_at(&[0; 1600], i as f64 / 10.0); // dropped: 30 s of pause
        }
        b.set_discard(false);
        for i in 401..=500 {
            b.push_at(&[0; 1600], i as f64 / 10.0);
        }
        b.end();
        assert!(b.ended());
        let c = b.clock();
        assert_eq!(c.samples(), 200 * 1600);
        let gaps = crate::timing::TimeMap::from_anchors(c.anchors(), 16_000).gaps();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert!((gaps[0].end - gaps[0].start - 30.0).abs() < 0.11, "{gaps:?}");
        assert_eq!(c.anchors().last(), Some(&(50.0, 200 * 1600)), "the last kept read is the last anchor");
    }
}
