// Spec 021: one track's map between its file position and meeting time, mirroring fofoca-core's
// `timing::TimeMap`. No imports, so `npm test` runs it under plain Node.
//
// Meeting time is wall-clock seconds since the recording started; a track's anchors are
// `[meeting s, samples so far]`. A gap (dropped samples, a pause) is two consecutive anchors with
// the same sample count: meeting time passes with no samples, `[start, end)`. The sample at a gap's
// file position belongs to the time after it.

/** Raw anchors per track, as `audio_tracks` returns them; `null` for a meeting without timing.json. */
export interface TrackTiming { mic?: [number, number][]; call?: [number, number][] }

export const SAMPLE_RATE = 16000;

export interface Gap { start: number; end: number; file: number }

export class TimeMap {
  /** `[meeting s, file s]`, non-decreasing in both; a run of equal file positions keeps its ends. */
  private pts: [number, number][] = [];

  /** Identity without anchors. A backward anchor is clamped to its predecessor. */
  constructor(anchors?: [number, number][] | null, rate = SAMPLE_RATE) {
    for (const [m0, s] of anchors ?? []) {
      if (!Number.isFinite(m0)) continue;
      let m = m0, f = s / rate;
      const last = this.pts.at(-1);
      if (last) {
        m = Math.max(m, last[0]);
        f = Math.max(f, last[1]);
        if (m === last[0] && f === last[1]) continue;
        const n = this.pts.length;
        if (n >= 2 && this.pts[n - 2][1] === last[1] && last[1] === f) {
          this.pts[n - 1] = [m, f];
          continue;
        }
      }
      this.pts.push([m, f]);
    }
  }

  get identity(): boolean {
    return this.pts.length === 0;
  }

  /** Index of the last point whose coordinate `k` is ≤ v (−1 if none). */
  private last(k: 0 | 1, v: number): number {
    let lo = 0, hi = this.pts.length - 1, found = -1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (this.pts[mid][k] <= v) { found = mid; lo = mid + 1; } else hi = mid - 1;
    }
    return found;
  }

  /** Meeting time of file position `f`: a gap's end at its file position, slope 1 outside. */
  toMeeting(f: number): number {
    if (!this.pts.length) return f;
    const [m0, f0] = this.pts[0];
    if (f < f0) return m0 - (f0 - f);
    const j = this.last(1, f);
    const [mj, fj] = this.pts[j];
    const next = this.pts[j + 1];
    if (!next) return mj + (f - fj);
    return mj + ((f - fj) * (next[0] - mj)) / (next[1] - fj);
  }

  /** File position at meeting time `t`, or `null` inside a gap; a gap's file position at its end. */
  toFile(t: number): number | null {
    if (!this.pts.length) return t;
    const [m0, f0] = this.pts[0];
    if (t < m0) return f0 - (m0 - t);
    const j = this.last(0, t);
    const [mj, fj] = this.pts[j];
    const next = this.pts[j + 1];
    if (!next) return fj + (t - mj);
    if (next[1] === fj) return null;
    return fj + ((t - mj) * (next[1] - fj)) / (next[0] - mj);
  }

  gaps(): Gap[] {
    const out: Gap[] = [];
    for (let i = 1; i < this.pts.length; i++) {
      const [a, b] = [this.pts[i - 1], this.pts[i]];
      if (a[1] === b[1] && b[0] > a[0]) out.push({ start: a[0], end: b[0], file: a[1] });
    }
    return out;
  }

  /** The gap holding meeting time `t`. */
  gapAt(t: number): Gap | null {
    return this.gaps().find((g) => g.start <= t && t < g.end) ?? null;
  }

  /** Meeting time of the first anchor (the track's first sample), `null` for the identity. */
  start(): number | null {
    return this.pts[0]?.[0] ?? null;
  }

  /** Meeting time of the last anchor, `null` for the identity. */
  end(): number | null {
    return this.pts.at(-1)?.[0] ?? null;
  }
}
