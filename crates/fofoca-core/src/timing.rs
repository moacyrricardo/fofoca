//! The meeting's shared timeline (spec 021).
//!
//! *Meeting time* is seconds of monotonic wall clock since the session started. Each track keeps
//! **anchors**, `(meeting time, samples so far)` pairs taken as its samples arrive, saved in
//! `timing.json` next to the WAVs. A [`TimeMap`] built from them maps a position in that track's
//! file to meeting time and back: a late start is an offset, dropped samples and pauses are gaps
//! (meeting time passes with no samples), drift is a slope. The WAVs stay untouched.
//!
//! Without `timing.json` (meetings recorded before 021, imports) the map is the identity.

use serde::{Deserialize, Serialize};

use crate::audio::SAMPLE_RATE;

/// A read arriving more than this much later than its sample count predicts is a gap (§1).
pub const JUMP_S: f64 = 0.25;
/// A periodic anchor about this often.
pub const PERIOD_S: f64 = 10.0;
/// `timing.json`'s format version.
pub const VERSION: u32 = 1;
pub const FILE: &str = "timing.json";

/// Meeting time passes with no samples over `[start, end)`; `file` is the file position (s) of
/// the first sample after it (the edge belongs to the time after the gap).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gap {
    pub start: f64,
    pub end: f64,
    pub file: f64,
}

/// A piecewise-linear map between one track's file position and meeting time (both seconds).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimeMap {
    /// `(meeting s, file s)`, non-decreasing in both. A gap is two consecutive points with the
    /// same file position; a run of equal file positions keeps only its first and last point.
    pts: Vec<(f64, f64)>,
}

impl TimeMap {
    pub fn identity() -> TimeMap {
        TimeMap { pts: Vec::new() }
    }

    pub fn is_identity(&self) -> bool {
        self.pts.is_empty()
    }

    /// Build from `[meeting s, samples]` anchors. An anchor earlier than its predecessor (in either
    /// coordinate) is clamped to it with a warning, so an old or damaged file can't make the map
    /// go backwards.
    pub fn from_anchors(anchors: &[(f64, u64)], rate: u32) -> TimeMap {
        let rate = rate.max(1) as f64;
        let mut pts: Vec<(f64, f64)> = Vec::with_capacity(anchors.len());
        let mut warned = false;
        for &(m, s) in anchors {
            if !m.is_finite() {
                continue;
            }
            let (mut m, mut f) = (m, s as f64 / rate);
            if let Some(&(pm, pf)) = pts.last() {
                if m < pm || f < pf {
                    if !warned {
                        eprintln!("timing: an anchor goes backwards; clamped to its predecessor");
                        warned = true;
                    }
                    m = m.max(pm);
                    f = f.max(pf);
                }
                if m == pm && f == pf {
                    continue;
                }
                // a run of equal file positions: only its first and last point matter
                let n = pts.len();
                if n >= 2 && pts[n - 2].1 == pf && pf == f {
                    pts[n - 1] = (m, f);
                    continue;
                }
            }
            pts.push((m, f));
        }
        TimeMap { pts }
    }

    /// The meeting time of file position `file_s`. At a gap's file position it's the gap's end
    /// (the sample there is the first one after the gap). Past the last anchor, and before the
    /// first, slope 1.0.
    pub fn to_meeting(&self, file_s: f64) -> f64 {
        let Some(&(m0, f0)) = self.pts.first() else { return file_s };
        if file_s < f0 {
            return m0 - (f0 - file_s);
        }
        let j = self.pts.partition_point(|p| p.1 <= file_s) - 1;
        let (mj, fj) = self.pts[j];
        match self.pts.get(j + 1) {
            None => mj + (file_s - fj),
            Some(&(mk, fk)) => mj + (file_s - fj) * (mk - mj) / (fk - fj),
        }
    }

    /// The file position at meeting time `meeting_s`, or `None` inside a gap (`start <= t < end`).
    /// At a gap's end it's the gap's file position.
    pub fn to_file(&self, meeting_s: f64) -> Option<f64> {
        let Some(&(m0, f0)) = self.pts.first() else { return Some(meeting_s) };
        if meeting_s < m0 {
            return Some(f0 - (m0 - meeting_s));
        }
        let j = self.pts.partition_point(|p| p.0 <= meeting_s) - 1;
        let (mj, fj) = self.pts[j];
        match self.pts.get(j + 1) {
            None => Some(fj + (meeting_s - mj)),
            Some(&(_, fk)) if fk == fj => None,
            Some(&(mk, fk)) => Some(fj + (meeting_s - mj) * (fk - fj) / (mk - mj)),
        }
    }

    /// The file position of the first sample at or after meeting time `meeting_s`.
    pub fn file_at_or_after(&self, meeting_s: f64) -> f64 {
        self.to_file(meeting_s).unwrap_or_else(|| self.gap_at(meeting_s).map_or(meeting_s, |g| g.file))
    }

    pub fn gaps(&self) -> Vec<Gap> {
        self.pts
            .windows(2)
            .filter(|w| w[0].1 == w[1].1 && w[1].0 > w[0].0)
            .map(|w| Gap { start: w[0].0, end: w[1].0, file: w[0].1 })
            .collect()
    }

    /// The gap holding meeting time `t`, if any.
    pub fn gap_at(&self, t: f64) -> Option<Gap> {
        self.gaps().into_iter().find(|g| g.start <= t && t < g.end)
    }

    /// The first gap starting after `t` (strictly).
    pub fn next_gap_after(&self, t: f64) -> Option<Gap> {
        self.gaps().into_iter().find(|g| g.start > t)
    }

    /// The meeting time of the last anchor, `None` for the identity.
    pub fn end(&self) -> Option<f64> {
        self.pts.last().map(|p| p.0)
    }
}

// ------------------------------------------------------------------ timing.json

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct TrackAnchors {
    /// `[meeting_s, samples]`.
    pub anchors: Vec<(f64, u64)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Tracks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic: Option<TrackAnchors>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<TrackAnchors>,
}

/// `timing.json`: no audio, no text.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TimingFile {
    pub version: u32,
    pub sample_rate: u32,
    /// RFC 3339 with milliseconds: the wall-clock time of meeting time 0.
    pub t0: String,
    pub tracks: Tracks,
}

impl TimingFile {
    pub fn maps(&self) -> TrackMaps {
        let map = |t: &Option<TrackAnchors>| t.as_ref().map_or_else(TimeMap::identity, |a| TimeMap::from_anchors(&a.anchors, self.sample_rate));
        TrackMaps { mic: map(&self.tracks.mic), call: map(&self.tracks.call) }
    }

    /// The meeting time of the later-ending track's last anchor.
    pub fn end_s(&self) -> Option<f64> {
        let maps = self.maps();
        match (maps.mic.end(), maps.call.end()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
}

/// One map per track; identity maps for a meeting without `timing.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackMaps {
    pub mic: TimeMap,
    pub call: TimeMap,
}

impl TrackMaps {
    pub fn identity() -> TrackMaps {
        TrackMaps::default()
    }
}

/// Recorded time: the meeting time of the later-ending track's last sample, minus the parts of
/// the pauses (`[from, to)` in meeting time) before it.
pub fn recorded_s(end_s: f64, pauses: &[(f64, f64)]) -> f64 {
    let paused: f64 = pauses.iter().map(|&(a, b)| (b.min(end_s) - a.max(0.0)).max(0.0)).sum();
    (end_s - paused).max(0.0)
}

// ------------------------------------------------------------------ anchor recording

/// Anchor recorder for one track, fed by its reader thread (§1).
#[derive(Clone, Debug)]
pub struct TrackClock {
    rate: f64,
    anchors: Vec<(f64, u64)>,
    /// Samples kept so far.
    samples: u64,
    /// The last kept read: `(meeting s it completed, samples after it)`.
    last: Option<(f64, u64)>,
    /// The lowest `lag` since the last anchor.
    reference: f64,
    last_anchor_at: f64,
    /// The next kept read is the first after a resume: it records the pause's end.
    resumed: bool,
}

impl Default for TrackClock {
    fn default() -> Self {
        TrackClock::new(SAMPLE_RATE)
    }
}

impl TrackClock {
    pub fn new(rate: u32) -> TrackClock {
        TrackClock { rate: rate as f64, anchors: Vec::new(), samples: 0, last: None, reference: f64::INFINITY, last_anchor_at: 0.0, resumed: false }
    }

    fn anchor(&mut self, a: (f64, u64)) {
        let a = match self.anchors.last() {
            Some(&(m, s)) => (a.0.max(m), a.1.max(s)),
            None => a,
        };
        if self.anchors.last() != Some(&a) {
            self.anchors.push(a);
        }
    }

    /// A read of `n` kept samples completed at meeting time `t`.
    pub fn read(&mut self, t: f64, n: u64) {
        if n == 0 {
            return;
        }
        let dur = n as f64 / self.rate;
        let after = self.samples + n;
        let lag = t - after as f64 / self.rate;
        match self.last {
            None => {
                // the first sample: when this read's first sample was captured
                self.anchor(((t - dur).max(0.0), 0));
                self.reference = lag;
                self.last_anchor_at = t;
                self.resumed = false;
            }
            Some((t_prev, s)) if self.resumed => {
                self.anchor(((t - dur).max(t_prev), s));
                self.anchor((t, after));
                self.reference = lag;
                self.last_anchor_at = t;
                self.resumed = false;
            }
            Some((t_prev, s)) if lag > self.reference + JUMP_S => {
                // a jump: this read's samples go after the gap, ending at its arrival
                self.anchor((t_prev, s));
                self.anchor(((t - dur).max(t_prev), s));
                self.anchor((t, after));
                self.reference = lag;
                self.last_anchor_at = t;
            }
            Some(_) => {
                self.reference = self.reference.min(lag);
                if t - self.last_anchor_at >= PERIOD_S {
                    self.anchor((t, after));
                    self.reference = lag;
                    self.last_anchor_at = t;
                }
            }
        }
        self.samples = after;
        self.last = Some((t, after));
    }

    /// Pause: the last kept read is the gap's start. Discarded reads aren't fed to the clock.
    pub fn pause(&mut self) {
        if let Some(l) = self.last {
            self.anchor(l);
        }
    }

    /// Resume: the next kept read records the gap's end.
    pub fn resume(&mut self) {
        if self.last.is_some() {
            self.resumed = true;
        }
    }

    /// The capture stopped: the last kept read is the last anchor.
    pub fn stop(&mut self) {
        if let Some(l) = self.last {
            self.anchor(l);
        }
    }

    pub fn anchors(&self) -> &[(f64, u64)] {
        &self.anchors
    }

    /// The anchors plus the last read, for a map that reaches the present (the live loop).
    pub fn live_anchors(&self) -> Vec<(f64, u64)> {
        let mut a = self.anchors.clone();
        if let Some(l) = self.last {
            if a.last().is_none_or(|p| p.0 < l.0 && p.1 < l.1) {
                a.push(l);
            }
        }
        a
    }

    /// Meeting time of the last kept read: how far this track's audio is known.
    pub fn known_until(&self) -> Option<f64> {
        self.last.map(|l| l.0)
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }
}

// ------------------------------------------------------------------ the live grid (§2)

/// One track as the live loop sees it: its map, the samples not taken yet, and the file position
/// (in samples) of the first of them.
pub struct TrackView<'a> {
    pub map: &'a TimeMap,
    pub samples: &'a [i16],
    pub first: u64,
}

/// The track's audio for meeting time `[a, a + len / rate)`: chunk position `x` is meeting time
/// `a + x`. Zeros where the track has a gap or no sample, in memory only.
pub fn gridded(v: &TrackView, a: f64, len: usize, rate: u32) -> Vec<i16> {
    let r = rate as f64;
    (0..len)
        .map(|x| {
            let Some(f) = v.map.to_file(a + x as f64 / r) else { return 0 };
            let i = (f * r).round() as i64 - v.first as i64;
            if i >= 0 { v.samples.get(i as usize).copied().unwrap_or(0) } else { 0 }
        })
        .collect()
}

/// Stretches where **both** maps are in a gap (a pause, overlapping drops): `[start, end)`, end at
/// the earlier gap end, where one track has audio again.
fn shared_gaps(maps: [&TimeMap; 2]) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for g in maps[0].gaps() {
        for h in maps[1].gaps() {
            let (a, b) = (g.start.max(h.start), g.end.min(h.end));
            if b > a {
                out.push((a, b));
            }
        }
    }
    out.sort_by(|x, y| x.0.total_cmp(&y.0));
    out
}

/// Move a chunk start out of time both tracks lack, so no chunk holds a pause.
pub fn skip_shared_gaps(maps: [&TimeMap; 2], mut a: f64) -> f64 {
    let shared = shared_gaps(maps);
    while let Some(&(_, end)) = shared.iter().find(|&&(s, e)| s <= a && a < e) {
        a = end;
    }
    a
}

/// Where the first stretch both tracks lack begins after `a`: a chunk ends there.
pub fn shared_gap_after(maps: [&TimeMap; 2], a: f64) -> Option<f64> {
    shared_gaps(maps).into_iter().find(|&(s, _)| s > a).map(|(s, _)| s)
}

/// Where the next chunk starts, and the shared gap that ends it. Cuts are whole samples, so a cut
/// can stop a fraction of a sample before a shared gap; from there no whole sample fits before the
/// gap and nothing could ever be cut. Such a cursor snaps to the gap's start and skips it.
pub fn chunk_start(maps: [&TimeMap; 2], a: f64, rate: u32) -> (f64, Option<f64>) {
    let mut a = skip_shared_gaps(maps, a);
    loop {
        match shared_gap_after(maps, a) {
            Some(s) if (s - a) * (rate as f64) < 1.0 => a = skip_shared_gaps(maps, s),
            limit => return (a, limit),
        }
    }
}

/// Samples to cut now before the shared gap at `limit`, once both clocks have passed its start:
/// all the whole samples left, even under the minimum chunk, since nothing more can join the chunk.
/// Each pause becomes such a gap once resumed, so no pause depends on a flush. 0 when there's no
/// such gap yet.
pub fn cut_before_gap(known: [Option<f64>; 2], ended: [bool; 2], a: f64, limit: Option<f64>, rate: u32) -> usize {
    match (limit, chunk_end(known, ended, false)) {
        (Some(limit), Some(e)) if e >= limit => ((limit - a).max(0.0) * rate as f64).floor() as usize,
        _ => 0,
    }
}

/// How far a chunk may reach: until both tracks' clocks have passed it (`known`: the meeting time
/// of each track's last read), or a track has stopped (`ended`), when the other one decides.
/// `take_all` (stop, pause flush) runs to the later track, the shorter one padded with zeros.
pub fn chunk_end(known: [Option<f64>; 2], ended: [bool; 2], take_all: bool) -> Option<f64> {
    if take_all || (ended[0] && ended[1]) {
        return known.into_iter().flatten().reduce(f64::max);
    }
    let running: Vec<Option<f64>> = known.iter().zip(ended).filter(|(_, e)| !e).map(|(k, _)| *k).collect();
    running.into_iter().try_fold(f64::INFINITY, |m, k| k.map(|k| m.min(k))).filter(|m| m.is_finite())
}

/// How many of a track's untaken samples a chunk ending at meeting time `b` uses up: those its map
/// places before `b`.
pub fn taken_through(map: &TimeMap, b: f64, first: u64, available: usize, rate: u32) -> usize {
    let upto = (map.file_at_or_after(b) * rate as f64).round() as i64 - first as i64;
    upto.clamp(0, available as i64) as usize
}

// ------------------------------------------------------------------ report (fofoca-cli timing)

/// Per-track numbers from the anchors (§5): drift shows in the rate, a loss in the gaps.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackReport {
    /// Meeting time of the first sample.
    pub start_s: f64,
    /// Meeting time of the last anchor.
    pub end_s: f64,
    pub samples: u64,
    /// Samples per meeting second, fitted through the anchors with the gaps taken out.
    pub rate: f64,
    /// `(rate − nominal) / nominal`, in %.
    pub deviation_pct: f64,
    /// The largest distance (s) of any anchor from the fitted line.
    pub residual_s: f64,
    /// `(start, length)` of every gap.
    pub gaps: Vec<(f64, f64)>,
    pub lost_s: f64,
}

impl TrackReport {
    /// `samples ÷ rate + lost − wall span` (s): ≈ 0 when the map accounts for the track.
    pub fn balance_s(&self) -> f64 {
        self.samples as f64 / self.rate + self.lost_s - (self.end_s - self.start_s)
    }
}

pub fn report(anchors: &[(f64, u64)], nominal: u32) -> Option<TrackReport> {
    let map = TimeMap::from_anchors(anchors, nominal);
    let pts = &map.pts;
    let (first, last) = (*pts.first()?, *pts.last()?);
    let gaps = map.gaps();
    let lost_s: f64 = gaps.iter().map(|g| g.end - g.start).sum();
    // gaps taken out: contracted time c = meeting time − gaps before it
    let mut cut = 0.0;
    let mut xs = Vec::with_capacity(pts.len());
    for (i, &(m, f)) in pts.iter().enumerate() {
        if i > 0 && pts[i - 1].1 == f {
            cut += m - pts[i - 1].0;
            continue; // a gap's end is its start, contracted
        }
        xs.push((m - cut, f * nominal as f64));
    }
    let n = xs.len() as f64;
    let (rate, intercept) = if xs.len() >= 2 {
        let (mx, my) = (xs.iter().map(|p| p.0).sum::<f64>() / n, xs.iter().map(|p| p.1).sum::<f64>() / n);
        let sxx: f64 = xs.iter().map(|p| (p.0 - mx).powi(2)).sum();
        let sxy: f64 = xs.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
        if sxx > 0.0 { (sxy / sxx, my - sxy / sxx * mx) } else { (nominal as f64, 0.0) }
    } else {
        (nominal as f64, 0.0)
    };
    let residual_s = xs.iter().map(|&(c, s)| (c - (s - intercept) / rate).abs()).fold(0.0, f64::max);
    Some(TrackReport {
        start_s: first.0,
        end_s: last.0,
        samples: (last.1 * nominal as f64).round() as u64,
        rate,
        deviation_pct: (rate - nominal as f64) / nominal as f64 * 100.0,
        residual_s,
        gaps: gaps.iter().map(|g| (g.start, g.end - g.start)).collect(),
        lost_s,
    })
}

/// The report as text, numbers only (`fofoca-cli timing`, `timing-probe`).
pub fn report_text(track: &str, r: &TrackReport) -> String {
    let mut out = format!(
        "{track}: start {:.3} s, end {:.3} s, {} samples\n  rate {:.2} /s ({:+.4} %), residual {:.3} s, balance {:+.3} s\n  gaps {} (lost {:.3} s)\n",
        r.start_s, r.end_s, r.samples, r.rate, r.deviation_pct, r.residual_s, r.balance_s(), r.gaps.len(), r.lost_s
    );
    for (at, len) in &r.gaps {
        out.push_str(&format!("    at {at:.3} s, {len:.3} s\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: u32 = 16_000;
    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol
    }
    fn edge_map() -> TimeMap {
        TimeMap::from_anchors(&[(60.0, 960_000), (63.0, 960_000), (63.1, 961_600)], R)
    }

    #[test]
    fn identity_map() {
        let m = TimeMap::identity();
        assert_eq!(m.to_meeting(12.5), 12.5);
        assert_eq!(m.to_file(12.5), Some(12.5));
        assert!(m.gaps().is_empty());
        assert_eq!(m.end(), None);
    }

    #[test]
    fn constant_offset() {
        let m = TimeMap::from_anchors(&[(0.085, 0), (10.085, 160_000)], R);
        assert!(close(m.to_meeting(0.0), 0.085, 1e-9));
        assert!(close(m.to_meeting(5.0), 5.085, 1e-9));
        assert!(close(m.to_file(5.085).unwrap(), 5.0, 1e-9));
        assert!(close(m.to_meeting(20.0), 20.085, 1e-9), "slope 1 past the last anchor");
    }

    #[test]
    fn dropped_block_is_a_gap() {
        let m = TimeMap::from_anchors(&[(0.0, 0), (60.0, 960_000), (63.0, 960_000), (73.0, 1_120_000)], R);
        assert_eq!(m.to_file(61.0), None);
        assert!(close(m.to_file(59.0).unwrap(), 59.0, 1e-9));
        assert!(close(m.to_file(65.0).unwrap(), 62.0, 1e-9));
        assert_eq!(m.gaps(), vec![Gap { start: 60.0, end: 63.0, file: 60.0 }]);
        assert!(close(m.file_at_or_after(61.0), 60.0, 1e-9));
    }

    #[test]
    fn boundary_ownership_both_directions() {
        let m = edge_map();
        assert!(close(m.to_meeting(60.05), 63.05, 1e-9), "not 61.55, inside the gap");
        assert!(close(m.to_meeting(60.0), 63.0, 1e-9));
        assert_eq!(m.to_file(61.55), None);
        assert!(close(m.to_file(63.0).unwrap(), 60.0, 1e-9));
        assert!(close(m.to_file(63.05).unwrap(), 60.05, 1e-9));
        assert!(close(m.to_meeting(59.99), 59.99, 1e-9));
    }

    #[test]
    fn pause_gap() {
        let m = TimeMap::from_anchors(&[(0.0, 0), (240.0, 3_840_000), (270.0, 3_840_000), (300.0, 4_320_000)], R);
        assert_eq!(m.to_file(255.0), None);
        assert!(close(m.to_meeting(240.0), 270.0, 1e-9));
        assert!(close(m.to_meeting(250.0), 280.0, 1e-9));
    }

    #[test]
    fn linear_drift() {
        // 0.13 % slow: 15 979.2 samples per meeting second
        let m = TimeMap::from_anchors(&[(0.0, 0), (600.0, 9_587_520)], R);
        assert!(close(m.to_meeting(9_587_520.0 / 16_000.0), 600.0, 1e-9));
        assert!(close(m.to_file(300.0).unwrap() * 16_000.0, 4_793_760.0, 1e-3));
    }

    #[test]
    fn round_trip_outside_gaps() {
        let m = TimeMap::from_anchors(&[(0.1, 0), (60.0, 958_000), (63.0, 958_000), (120.0, 1_870_000)], R);
        for i in 0..1200 {
            let t = i as f64 * 0.1 + 0.1;
            if let Some(f) = m.to_file(t) {
                assert!(close(m.to_meeting(f), t, 1e-6), "t {t}");
            } else {
                assert!((60.0..63.0).contains(&t));
            }
        }
    }

    #[test]
    fn extrapolation_past_the_last_anchor() {
        let m = TimeMap::from_anchors(&[(1.0, 0), (11.0, 160_000)], R);
        assert!(close(m.to_meeting(15.0), 16.0, 1e-9));
        assert!(close(m.to_file(16.0).unwrap(), 15.0, 1e-9));
    }

    #[test]
    fn backward_anchor_is_clamped_and_the_map_stays_monotone() {
        let m = TimeMap::from_anchors(&[(0.0, 0), (10.0, 160_000), (9.0, 176_000), (20.0, 320_000)], R);
        let mut prev = f64::NEG_INFINITY;
        for i in 0..=2000 {
            let v = m.to_meeting(i as f64 * 0.01);
            assert!(v >= prev, "to_meeting went backwards at {i}");
            prev = v;
        }
    }

    /// Steady 100 ms reads from `from` to `to` (meeting s) at `rate` samples/s.
    fn steady(c: &mut TrackClock, from: f64, to: f64, rate: f64) {
        let mut made = (from * rate).round() as u64;
        let steps = ((to - from) * 10.0).round() as u64;
        for i in 1..=steps {
            let t = ((from * 10.0).round() + i as f64) / 10.0;
            let now = (t * rate).round() as u64;
            c.read(t, now - made);
            made = now;
        }
    }

    #[test]
    fn steady_reads_give_only_periodic_anchors() {
        let mut c = TrackClock::new(R);
        steady(&mut c, 0.0, 60.0, 16_000.0);
        let a = c.anchors();
        assert_eq!(a[0], (0.0, 0));
        assert!(a.windows(2).all(|w| w[1].0 - w[0].0 >= PERIOD_S - 0.11), "{a:?}");
        assert!(TimeMap::from_anchors(a, R).gaps().is_empty());
    }

    #[test]
    fn a_stall_gives_the_three_anchor_gap_edge() {
        let mut c = TrackClock::new(R);
        steady(&mut c, 0.0, 60.0, 16_000.0);
        let s = c.samples();
        c.read(62.1, 1600); // 2 s with nothing, then one 100 ms read
        let a = c.anchors();
        let n = a.len();
        assert_eq!(&a[n - 3..], &[(60.0, s), (62.0, s), (62.1, s + 1600)]);
        let m = TimeMap::from_anchors(a, R);
        assert_eq!(m.gaps().len(), 1);
        assert!(close(m.to_meeting(s as f64 / 16_000.0 + 0.05), 62.05, 1e-6), "the stalled read's samples after the gap");
    }

    #[test]
    fn spec_example_jump() {
        let mut c = TrackClock::new(R);
        steady(&mut c, 0.0, 60.0, 16_000.0);
        assert_eq!(c.samples(), 960_000);
        c.read(63.1, 1600);
        let a = c.anchors();
        assert_eq!(&a[a.len() - 3..], &[(60.0, 960_000), (63.0, 960_000), (63.1, 961_600)]);
    }

    #[test]
    fn a_pause_is_one_gap_with_no_anchors_inside() {
        let mut c = TrackClock::new(R);
        steady(&mut c, 0.0, 40.0, 16_000.0);
        c.pause();
        // 30 s of discarded 100 ms reads: never fed to the clock
        c.resume();
        let mut made = c.samples();
        let mut t = 70.0;
        while t < 90.0 - 1e-9 {
            t += 0.1;
            made += 1600;
            c.read(t, 1600);
        }
        let m = TimeMap::from_anchors(c.anchors(), R);
        let g = m.gaps();
        assert_eq!(g.len(), 1, "{g:?}");
        assert!(close(g[0].end - g[0].start, 30.0, 0.1), "{g:?}");
        assert!(c.anchors().iter().all(|a| a.0 <= 40.0 + 1e-9 || a.0 >= 70.0 - 1e-9));
        assert_eq!(c.samples(), made);
    }

    #[test]
    fn catch_up_cannot_reverse_the_map() {
        let mut c = TrackClock::new(R);
        steady(&mut c, 0.0, 10.0, 16_000.0);
        // delayed to 10.50, then three buffered reads right behind it
        for t in [10.50, 10.51, 10.52, 10.53] {
            c.read(t, 1600);
        }
        steady_from(&mut c, 10.53, 10.9);
        let a = c.anchors().to_vec();
        assert!(a.windows(2).all(|w| w[1].0 >= w[0].0 && w[1].1 >= w[0].1), "{a:?}");
        let m = TimeMap::from_anchors(&a, R);
        let mut prev = f64::NEG_INFINITY;
        for i in 0..(c.samples() / 16) {
            let v = m.to_meeting(i as f64 * 16.0 / 16_000.0);
            assert!(v >= prev);
            prev = v;
        }
        // a real 2 s stall right after: one gap, measured from the lowered reference
        let gaps_before = m.gaps().len();
        let (t_prev, s) = (c.known_until().unwrap(), c.samples());
        c.read(t_prev + 2.1, 1600);
        let m = TimeMap::from_anchors(c.anchors(), R);
        assert_eq!(m.gaps().len(), gaps_before + 1);
        let g = *m.gaps().last().unwrap();
        assert!(close(g.start, t_prev, 1e-9) && close(g.end, t_prev + 2.0, 1e-9), "{g:?}");
        assert!(close(g.file * 16_000.0, s as f64, 1e-6));
    }

    /// 100 ms reads after the catch-up: back on the 16 kHz schedule, one per 0.1 s.
    fn steady_from(c: &mut TrackClock, from: f64, to: f64) {
        let mut t = from;
        while t < to - 1e-9 {
            t += 0.1;
            c.read(t, 1600);
        }
    }

    #[test]
    fn timing_file_round_trips() {
        let f = TimingFile {
            version: VERSION,
            sample_rate: R,
            t0: "2026-12-10T14:00:00.000-03:00".into(),
            tracks: Tracks { mic: Some(TrackAnchors { anchors: vec![(0.084, 0), (10.09, 160_000)] }), call: Some(TrackAnchors { anchors: vec![(0.169, 0)] }) },
        };
        let s = serde_json::to_string(&f).unwrap();
        assert!(s.contains(r#""anchors":[[0.084,0],[10.09,160000]]"#), "{s}");
        assert_eq!(serde_json::from_str::<TimingFile>(&s).unwrap(), f);
        assert_eq!(f.end_s(), Some(10.09));
    }

    #[test]
    fn report_text_is_numbers_only() {
        let r = report(&[(0.1, 0), (60.0, 958_400), (63.0, 958_400), (120.0, 1_870_400)], R).unwrap();
        let t = report_text("mic", &r);
        assert!(t.starts_with("mic: start 0.100 s"), "{t}");
        assert!(t.contains("gaps 1 (lost 3.000 s)") && t.contains("at 60.000 s, 3.000 s"), "{t}");
    }

    #[test]
    fn recorded_time_leaves_the_pauses_out() {
        assert_eq!(recorded_s(100.0, &[(10.0, 40.0)]), 70.0);
        assert_eq!(recorded_s(100.0, &[(90.0, 130.0)]), 90.0, "a pause open at the end counts up to the last sample");
    }

    #[test]
    fn a_pause_on_both_tracks_is_skipped_by_the_grid() {
        let mic = TimeMap::from_anchors(&[(0.0, 0), (100.05, 1_600_800), (130.0, 1_600_800), (140.0, 1_760_800)], R);
        let call = TimeMap::from_anchors(&[(0.085, 0), (100.02, 1_598_960), (130.1, 1_598_960), (140.0, 1_757_360)], R);
        assert_eq!(shared_gap_after([&mic, &call], 90.0), Some(100.05));
        assert_eq!(skip_shared_gaps([&mic, &call], 100.05), 130.0, "to the earlier gap end");
        assert_eq!(skip_shared_gaps([&mic, &call], 99.0), 99.0);
        // overlapping drops: only the shared part
        let a = TimeMap::from_anchors(&[(0.0, 0), (10.0, 160_000), (15.0, 160_000), (40.0, 560_000)], R);
        let b = TimeMap::from_anchors(&[(0.0, 0), (12.0, 192_000), (18.0, 192_000), (40.0, 544_000)], R);
        assert_eq!(shared_gap_after([&a, &b], 0.0), Some(12.0));
        assert_eq!(skip_shared_gaps([&a, &b], 12.0), 15.0);
    }

    #[test]
    fn a_cursor_a_fraction_of_a_sample_before_a_pause_skips_it() {
        // the pause flush cut at 10.0 s; the pause starts 0.5 sample later, at 10.000031 s
        let before_resume = [(0.0, 0), (10.000031, 160_000)];
        let mic = TimeMap::from_anchors(&before_resume, R);
        let call = TimeMap::from_anchors(&before_resume, R);
        assert_eq!(chunk_start([&mic, &call], 10.0, R), (10.0, None), "no gap yet: wait");
        // after resume (the flush was late, the resumed audio is already there)
        let mic = TimeMap::from_anchors(&[(0.0, 0), (10.000031, 160_000), (40.0, 160_000), (50.0, 320_000)], R);
        let call = TimeMap::from_anchors(&[(0.0, 0), (10.000045, 160_000), (40.0, 160_000), (50.0, 320_000)], R);
        assert_eq!(chunk_start([&mic, &call], 10.0, R), (40.0, None), "snapped to the edge and skipped");
        // a whole sample or more before the gap: cut up to it as before
        assert_eq!(chunk_start([&mic, &call], 9.9, R), (9.9, Some(10.000045)));
        assert_eq!(chunk_start([&mic, &call], 41.0, R), (41.0, None));
    }

    /// Cut the way `next_chunk` does when it's under the minimum and there's no flush: only before
    /// confirmed shared gaps. Returns the cuts as meeting-time intervals.
    fn cuts_before_gaps(maps: [&TimeMap; 2], known: f64) -> Vec<(f64, f64)> {
        let (mut a, mut out) = (0.0, vec![]);
        loop {
            let (start, limit) = chunk_start(maps, a, R);
            let n = cut_before_gap([Some(known), Some(known)], [false, false], start, limit, R);
            if n == 0 {
                return out;
            }
            a = start + n as f64 / R as f64;
            out.push((start, a));
        }
    }

    #[test]
    fn a_short_interval_before_a_shared_drop_is_cut_below_the_minimum() {
        // 5 s of audio, a 2 s drop on both tracks, then 40 s more
        let m = TimeMap::from_anchors(&[(0.0, 0), (5.0, 80_000), (7.0, 80_000), (47.0, 720_000)], R);
        let c = TimeMap::from_anchors(&[(0.0, 0), (5.0, 80_000), (7.0, 80_000), (47.0, 720_000)], R);
        assert_eq!(cuts_before_gaps([&m, &c], 47.0), vec![(0.0, 5.0)], "the 5 s go now, under the 8 s minimum");
        assert_eq!(chunk_start([&m, &c], 5.0, R), (7.0, None), "then the drop is skipped and the rest goes on");
        // not yet confirmed: one clock hasn't reached the drop
        assert_eq!(cut_before_gap([Some(4.0), Some(47.0)], [false, false], 0.0, Some(5.0), R), 0);
    }

    #[test]
    fn two_queued_pauses_before_stop_are_each_cut_at() {
        // pauses at 10–20 s and 22–30 s, both resumed before the worker got to them (one flush flag)
        let anchors = [(0.0, 0), (10.0, 160_000), (20.0, 160_000), (22.0, 192_000), (30.0, 192_000), (40.0, 352_000)];
        let (m, c) = (TimeMap::from_anchors(&anchors, R), TimeMap::from_anchors(&anchors, R));
        assert_eq!(cuts_before_gaps([&m, &c], 40.0), vec![(0.0, 10.0), (20.0, 22.0)], "no pause lost, the 2 s one too");
        assert_eq!(chunk_start([&m, &c], 22.0, R), (30.0, None));
    }

    #[test]
    fn the_chunk_end_waits_for_both_clocks_unless_one_stopped() {
        assert_eq!(chunk_end([Some(10.0), Some(9.5)], [false, false], false), Some(9.5));
        assert_eq!(chunk_end([Some(10.0), None], [false, false], false), None, "a track with no sample yet");
        assert_eq!(chunk_end([Some(10.0), Some(9.5)], [false, true], false), Some(10.0), "the call stopped");
        assert_eq!(chunk_end([Some(104.0), Some(100.0)], [true, true], false), Some(104.0), "the tail of the later track");
        assert_eq!(chunk_end([Some(10.0), Some(9.5)], [false, false], true), Some(10.0));
    }

    #[test]
    fn gridded_audio_puts_each_sample_at_its_meeting_time() {
        let map = TimeMap::from_anchors(&[(0.0, 0), (1.0, 16_000), (2.0, 16_000), (4.0, 48_000)], R);
        let samples: Vec<i16> = (0..48_000).map(|i| (i / 16_000 + 1) as i16).collect(); // 1, 2, 3 per file second
        let g = gridded(&TrackView { map: &map, samples: &samples, first: 0 }, 0.0, 64_000, R);
        assert_eq!((g[8_000], g[24_000], g[40_000], g[56_000]), (1, 0, 2, 3), "zeros in the gap");
        // samples already taken (first > 0) still land right
        let g = gridded(&TrackView { map: &map, samples: &samples[16_000..], first: 16_000 }, 2.0, 32_000, R);
        assert_eq!((g[100], g[20_000]), (2, 3));
        assert_eq!(taken_through(&map, 1.5, 0, 48_000, R), 16_000, "b in a gap: up to its edge");
        assert_eq!(taken_through(&map, 3.0, 16_000, 32_000, R), 16_000);
    }

    /// Acceptance on a real meeting recorded with this build (spec 021): set `FOFOCA_TIMING_DIR` to
    /// its folder. Read in place; prints numbers only. Identity: each track's last anchor equals
    /// its WAV's sample count. Gaps ≥ 0.25 s, balance within 0.3 s, residual under 0.1 s.
    #[test]
    #[ignore]
    fn real_meeting_timing_matches_its_wavs() {
        let dir = std::path::PathBuf::from(std::env::var("FOFOCA_TIMING_DIR").expect("FOFOCA_TIMING_DIR"));
        let t: TimingFile = serde_json::from_slice(&std::fs::read(dir.join(FILE)).unwrap()).unwrap();
        for (name, wav, track) in [("mic", "mic.wav", &t.tracks.mic), ("call", "system.wav", &t.tracks.call)] {
            let Some(a) = track else { continue };
            let r = report(&a.anchors, t.sample_rate).unwrap();
            print!("{}", report_text(name, &r));
            let samples = hound::WavReader::open(dir.join(wav)).unwrap().duration() as u64;
            assert_eq!(r.samples, samples, "{name}: anchors vs WAV samples");
            assert!(r.gaps.iter().all(|g| g.1 >= JUMP_S), "{name}: a gap under {JUMP_S} s");
            assert!(r.balance_s().abs() <= 0.3, "{name}: balance {}", r.balance_s());
            assert!(r.residual_s < 0.1, "{name}: residual {}", r.residual_s);
        }
    }

    // ------------------------------------------------------------ the combined case (§6)

    /// One synthetic track: device clock `rate` samples per meeting second, first sample at
    /// `start`; `drops` lose audio (no reads, samples gone), `pauses` discard it.
    struct Synth {
        start: f64,
        rate: f64,
        drops: Vec<(f64, f64)>,
        pauses: Vec<(f64, f64)>,
    }

    impl Synth {
        fn holes(&self) -> Vec<(f64, f64)> {
            let mut h: Vec<(f64, f64)> = self.drops.iter().chain(&self.pauses).copied().collect();
            h.sort_by(|a, b| a.0.total_cmp(&b.0));
            h
        }
        /// Samples kept by meeting time `t`.
        fn kept(&self, t: f64) -> f64 {
            let lost: f64 = self.holes().iter().map(|&(a, l)| (t.min(a + l) - a).max(0.0)).sum();
            ((t - self.start - lost).max(0.0) * self.rate).floor()
        }
        /// The true meeting time of file position `f` (s at 16 kHz).
        fn truth(&self, f: f64) -> f64 {
            let mut t = self.start + f * 16_000.0 / self.rate;
            for (a, l) in self.holes() {
                if a <= t {
                    t += l;
                }
            }
            t
        }
        fn in_hole(&self, t: f64) -> bool {
            self.holes().iter().any(|&(a, l)| t >= a && t < a + l)
        }
        fn record(&self, end: f64) -> TrackClock {
            let mut c = TrackClock::new(R);
            let mut made = 0.0;
            let mut paused = false;
            let steps = ((end - self.start) * 10.0).round() as u64;
            for i in 1..=steps {
                let t = self.start + i as f64 / 10.0;
                let in_pause = self.pauses.iter().any(|&(a, l)| t > a && t <= a + l);
                if in_pause && !paused {
                    c.pause();
                    paused = true;
                } else if !in_pause && paused {
                    c.resume();
                    paused = false;
                }
                if in_pause || self.drops.iter().any(|&(a, l)| t > a && t <= a + l) {
                    continue;
                }
                let now = self.kept(t);
                let jitter = ((i * 7919) % 20) as f64 / 1000.0;
                c.read(t + jitter, (now - made) as u64);
                made = now;
            }
            c.stop();
            c
        }
    }

    fn combined() -> (Synth, Synth, TrackClock, TrackClock) {
        let pauses = vec![(240.0, 30.0), (720.0, 60.0)];
        let mic = Synth { start: 0.0, rate: 15_979.2, drops: vec![(120.0, 3.0), (540.0, 7.0)], pauses: pauses.clone() };
        let call = Synth { start: 0.085, rate: 16_000.0, drops: vec![], pauses };
        let end = 1290.0; // 20 minutes recorded + 1.5 paused
        let (mc, cc) = (mic.record(end), call.record(end));
        (mic, call, mc, cc)
    }

    #[test]
    fn combined_case_maps_within_a_tenth_of_a_second() {
        let (mic, call, mc, cc) = combined();
        for (synth, clock) in [(&mic, &mc), (&call, &cc)] {
            let map = TimeMap::from_anchors(clock.anchors(), R);
            let samples = clock.samples() as f64 / 16_000.0;
            let mut f = 0.05;
            while f < samples - 0.2 {
                let truth = synth.truth(f);
                assert!(close(map.to_meeting(f), truth, 0.1), "to_meeting({f}) = {} vs {truth}", map.to_meeting(f));
                if let Some(back) = map.to_file(truth) {
                    assert!(close(back, f, 0.1), "to_file({truth}) = {back} vs {f}");
                }
                f += 0.5;
            }
        }
        // without the map, the drift alone would be 1.56 s off by the end
        let last = mc.samples() as f64 / 16_000.0;
        assert!(mic.truth(last) - last - 10.0 - 90.0 > 1.5);
    }

    #[test]
    fn combined_case_report_finds_the_rate_and_the_four_gaps() {
        let (mic, _call, mc, cc) = combined();
        let r = report(mc.anchors(), R).unwrap();
        assert!(((r.rate - mic.rate) / mic.rate).abs() < 1e-4, "rate {}", r.rate);
        assert_eq!(r.gaps.len(), 4, "{:?}", r.gaps);
        for ((a, l), (ta, tl)) in r.gaps.iter().zip([(120.0, 3.0), (240.0, 30.0), (540.0, 7.0), (720.0, 60.0)]) {
            assert!(close(*a, ta, 0.15) && close(*l, tl, 0.15), "gap {a} {l} vs {ta} {tl}");
        }
        assert!(r.residual_s < 0.1, "residual {}", r.residual_s);
        assert!(r.balance_s().abs() < 0.3, "balance {}", r.balance_s());
        let c = report(cc.anchors(), R).unwrap();
        assert!(close(c.start_s, 0.085, 0.03));
        assert_eq!(c.gaps.len(), 2);
    }

    #[test]
    fn combined_case_lines_merge_in_true_order_and_duration_leaves_pauses_out() {
        use crate::model::{Segment, Track};
        let (mic, call, mc, cc) = combined();
        let (mm, cm) = (TimeMap::from_anchors(mc.anchors(), R), TimeMap::from_anchors(cc.anchors(), R));
        // alternating turns every 4 s of true time, skipping the holes
        let (mut you, mut them, mut truth) = (Vec::new(), Vec::new(), Vec::new());
        let file_of = |s: &Synth, t: f64| {
            // invert truth() by bisection on file position
            let (mut lo, mut hi) = (0.0, 1300.0);
            for _ in 0..60 {
                let mid = (lo + hi) / 2.0;
                if s.truth(mid) < t { lo = mid } else { hi = mid }
            }
            lo
        };
        let mut t = 2.0;
        let mut k = 0;
        while t < 1280.0 {
            let (synth, map, track) = if k % 2 == 0 { (&mic, &mm, Track::You) } else { (&call, &cm, Track::Call) };
            if !synth.in_hole(t) && !synth.in_hole(t + 1.0) {
                let (fa, fb) = (file_of(synth, t), file_of(synth, t + 1.0));
                let seg = Segment { start: map.to_meeting(fa), end: map.to_meeting(fb), text: format!("{k}"), track, words: vec![], speaker: None };
                truth.push(format!("{k}"));
                if track == Track::You { you.push(seg) } else { them.push(seg) }
            }
            t += 2.0;
            k += 1;
        }
        let merged = crate::pipeline::merge_tracks(you.clone(), them.clone());
        assert_eq!(merged.iter().map(|s| s.text.clone()).collect::<Vec<_>>(), truth);
        // the same lines in file time misorder past the first drop
        let unmapped = |v: &[Segment], s: &Synth| v.iter().map(|x| Segment { start: file_of(s, x.start), ..x.clone() }).collect::<Vec<_>>();
        let raw = crate::pipeline::merge_tracks(unmapped(&you, &mic), unmapped(&them, &call));
        assert_ne!(raw.iter().map(|s| s.text.clone()).collect::<Vec<_>>(), truth);
        // duration_s: recorded time, the pauses left out
        let end = mm.end().unwrap().max(cm.end().unwrap());
        assert!(close(recorded_s(end, &[(240.0, 270.0), (720.0, 780.0)]), 1200.0, 0.2));
        // replay's targets: both tracks within 0.08 s of the truth, except in the mic's drops
        let mut t = 1.0;
        while t < 1280.0 {
            for (s, map) in [(&mic, &mm), (&call, &cm)] {
                match map.to_file(t) {
                    // outside a hole the target is the sample really captured at t
                    Some(f) if !s.in_hole(t) => assert!(close(s.truth(f), t, 0.08), "target {f} for {t} is {}", s.truth(f)),
                    Some(_) => assert!(!s.in_hole(t - 0.15) || !s.in_hole(t + 0.15), "{t}: a target deep inside a hole"),
                    // paused: only inside a hole (give or take one read at its edges)
                    None => assert!(s.in_hole(t) || s.in_hole(t - 0.15) || s.in_hole(t + 0.15), "{t} not in a hole"),
                }
            }
            t += 0.7;
        }
    }
}
