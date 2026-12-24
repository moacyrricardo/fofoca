// Replay (spec 014): the pure parts — clock sync, line/word lookup, lane geometry. No imports
// besides types, so `npm test` can run this file under plain Node.

import type { Segment } from "./types";
import type { Gap, TimeMap } from "./timemap";

/** How far the mic element may drift from the call element (the master clock) before it's reset. */
export const DRIFT_S = 0.15;
/** At most one corrective seek per this many seconds. Every seek of the follower makes WebKitGTK
 *  re-pick which of the two elements is the desktop's "now playing" MPRIS player, unregistering one
 *  D-Bus name and registering the other; a burst of them is what gnome-shell choked on. */
export const RESYNC_COOLDOWN_S = 3;

/** The time to set on the follower element, or null to leave it: it's close enough to the master,
 *  either element is still seeking or buffering (`busy`, so its currentTime is stale), or the last
 *  corrective seek was under `RESYNC_COOLDOWN_S` ago (`sinceLastSeek`, in seconds). */
export function resync(master: number, follower: number, sinceLastSeek = Infinity, busy = false,
  tolerance = DRIFT_S): number | null {
  if (busy || sinceLastSeek < RESYNC_COOLDOWN_S) return null;
  return Math.abs(master - follower) > tolerance ? master : null;
}

// ---- Spec 021: both tracks on the meeting-time timeline

export type TrackId = "call" | "mic";
/** What the player does to an element: set its position, pause it (silence in a gap), play it. */
export type ReplayAction =
  | { kind: "seek"; track: TrackId; to: number }
  | { kind: "pause"; track: TrackId }
  | { kind: "play"; track: TrackId };
/** A track taking the clock at a gap edge isn't moved when it's already this close to its target. */
export const HANDOVER_S = 0.08;

type MapLike = Pick<TimeMap, "toFile" | "toMeeting" | "gaps" | "gapAt" | "start">;

/** The gap whose file edge lies in `(prevFile, nowFile]`, or null: a gap has no length in the file,
 *  so an element plays straight across it and only this edge check sees it. */
export function crossedGap(map: Pick<TimeMap, "gaps">, prevFile: number, nowFile: number): Gap | null {
  if (!(nowFile > prevFile)) return null;
  return map.gaps().find((g) => prevFile < g.file && g.file <= nowFile) ?? null;
}

/** The replay clock (spec 021 §3): `time` is meeting time, read from the master element through
 *  its map. The call is master unless it's in a gap or absent. Each step, before any re-sync, it
 *  checks whether an element crossed a gap edge: that element pauses at the edge (silence) and,
 *  if it was master, the clock goes to the other track at the gap's start; it resumes when `time`
 *  reaches the gap's end. When both lack audio, only that shared time is skipped. Re-sync keeps
 *  014's safeguards (busy, cooldown, `DRIFT_S`) with a mapped target; a handover at an edge isn't a
 *  correction: it happens whatever the cooldown, and counts as a seek. Pure: the player applies
 *  the returned actions. */
export class ReplayClock {
  time = 0;
  master: TrackId;
  /** When the follower was last moved (caller's clock, s): by a correction, a handover or a seek. */
  lastSeek = -Infinity;
  private waiting: Partial<Record<TrackId, { until: number; file: number }>> = {};
  private prev: Partial<Record<TrackId, number>> = {};

  constructor(private maps: Partial<Record<TrackId, MapLike>>) {
    this.master = maps.call ? "call" : "mic";
  }

  tracks(): TrackId[] {
    return (["call", "mic"] as TrackId[]).filter((t) => this.maps[t]);
  }

  /** Tracks that should be playing: not waiting out a gap. */
  active(): TrackId[] {
    return this.tracks().filter((t) => !this.waiting[t]);
  }

  private wait(t: TrackId, g: Gap, acts: ReplayAction[]) {
    this.waiting[t] = { until: g.end, file: g.file };
    this.prev[t] = g.file;
    acts.push({ kind: "pause", track: t }, { kind: "seek", track: t, to: g.file });
  }

  /** Where track `k` is at meeting time `t`: a file position, or the gap it waits out (`null` when
   *  neither). Before its first anchor a track has no audio yet: that span is a gap ending at the
   *  first anchor, at file 0, so a late track waits there instead of playing early. */
  private at(k: TrackId, t: number): { file: number } | { gap: Gap } | null {
    const map = this.maps[k]!;
    const first = map.start();
    if (first !== null && t < first) return { gap: { start: 0, end: first, file: map.toFile(first) ?? 0 } };
    const file = map.toFile(t);
    if (file !== null) return { file };
    const gap = map.gapAt(t);
    return gap ? { gap } : null;
  }

  /** Back from a gap at the current time (its edge when `time` is exactly the gap's end). */
  private resume(t: TrackId, acts: ReplayAction[]) {
    const w = this.waiting[t]!;
    delete this.waiting[t];
    const to = Math.max(w.file, this.maps[t]!.toFile(this.time) ?? w.file);
    this.prev[t] = to;
    acts.push({ kind: "seek", track: t, to }, { kind: "play", track: t });
  }

  /** No track has audio here: jump to the earlier gap end, where one has audio again. */
  private settle(acts: ReplayAction[], now: number) {
    if (!this.active().length) {
      const until = Math.min(...this.tracks().map((t) => this.waiting[t]!.until));
      if (Number.isFinite(until)) {
        this.time = until;
        for (const t of this.tracks()) if (this.waiting[t]!.until <= until) this.resume(t, acts);
        this.lastSeek = now;
      }
    }
    const a = this.active();
    if (a.length) this.master = a.includes("call") ? "call" : a[0];
  }

  /** User seek to meeting time `t`: each element to `toFile(t)`, one inside a gap waits there. */
  seek(t: number, now: number): ReplayAction[] {
    const acts: ReplayAction[] = [];
    for (const track of this.tracks()) {
      const p = this.at(track, t);
      if (p && "gap" in p) { this.wait(track, p.gap, acts); continue; }
      const to = Math.max(0, p ? p.file : t);
      if (this.waiting[track]) { delete this.waiting[track]; acts.push({ kind: "play", track }); }
      this.prev[track] = to;
      acts.push({ kind: "seek", track, to });
    }
    this.time = t;
    this.lastSeek = now;
    this.settle(acts, now);
    return acts;
  }

  /** An element reached its end: it waits for good. Returns true when nothing is left to play. */
  ended(track: TrackId): boolean {
    if (!this.maps[track]) return !this.active().length;
    this.waiting[track] = { until: Infinity, file: this.prev[track] ?? 0 };
    const a = this.active();
    if (a.length) this.master = a.includes("call") ? "call" : a[0];
    return !a.length;
  }

  /** One tick: `files` are the elements' positions (s), `now` the caller's clock (s), `busy` when
   *  either element is seeking or buffering (its position is stale). */
  step(files: Partial<Record<TrackId, number>>, now: number, busy = false): ReplayAction[] {
    const acts: ReplayAction[] = [];
    // 1. gap edges crossed since the last tick
    let crossed = false;
    for (const t of this.active()) {
      const cur = files[t];
      if (cur === undefined) continue;
      const prev = this.prev[t];
      const g = prev === undefined ? null : crossedGap(this.maps[t]!, prev, cur);
      if (g) {
        this.wait(t, g, acts);
        if (t === this.master) { this.time = g.start; crossed = true; }
      } else this.prev[t] = cur;
    }
    // 2. the clock
    if (!crossed && !this.waiting[this.master] && files[this.master] !== undefined) {
      this.time = this.maps[this.master]!.toMeeting(files[this.master]!);
    }
    // 3. the master is in a gap: the other track takes the clock from the gap's start
    if (this.waiting[this.master]) {
      const other = this.active()[0];
      if (other) {
        const map = this.maps[other]!;
        const p = this.at(other, this.time);
        if (p && "gap" in p) this.wait(other, p.gap, acts);
        else {
          const to = Math.max(0, p ? p.file : this.time);
          const at = files[other];
          if (at === undefined || Math.abs(at - to) > HANDOVER_S) {
            acts.push({ kind: "seek", track: other, to });
            this.prev[other] = to;
          } else {
            // close enough: no seek, and the clock follows where it really is
            this.time = Math.max(this.time, map.toMeeting(at));
          }
          this.master = other;
          this.lastSeek = now;
        }
      }
    }
    // 4. a gap ended: that track comes back (and the call takes the clock back)
    for (const t of this.tracks()) {
      const w = this.waiting[t];
      if (w && this.time >= w.until - 1e-9) { this.resume(t, acts); this.lastSeek = now; }
    }
    this.settle(acts, now);
    // 5. re-sync the follower: 014's safeguards, the target mapped
    const a = this.active();
    if (a.length === 2) {
      const follower: TrackId = this.master === "call" ? "mic" : "call";
      const p = this.at(follower, this.time);
      if (p && "gap" in p) this.wait(follower, p.gap, acts);
      else if (files[follower] !== undefined && p) {
        const to = resync(Math.max(0, p.file), files[follower]!, now - this.lastSeek, busy);
        if (to !== null) {
          acts.push({ kind: "seek", track: follower, to });
          this.prev[follower] = to;
          this.lastSeek = now;
        }
      }
    }
    return acts;
  }
}

/** Whether an element reaching its end stops replay. With timing (spec 021), only once no track
 *  has audio left, so a mapped tail plays on. Without it, the rule from before 021: the master
 *  (the call, else the mic) ends replay at its own end, and the follower's end alone doesn't. */
export function endStops(clock: ReplayClock, track: TrackId, timed: boolean): boolean {
  return timed ? clock.ended(track) : track === clock.tracks()[0];
}

export const RATES = [1, 1.25, 1.5, 2];
/** 1× → 1.25× → 1.5× → 2× → 1×. */
export function nextRate(r: number): number {
  const i = RATES.indexOf(r);
  return RATES[(i + 1) % RATES.length];
}

/** Index of the line playing at `t`: the last one starting at or before `t` (binary search over
 *  line starts, which are sorted), or -1 before the first line. */
export function lineAt(starts: number[], t: number): number {
  let lo = 0, hi = starts.length - 1, found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (starts[mid] <= t) { found = mid; lo = mid + 1; } else hi = mid - 1;
  }
  return found;
}

export interface TimedWord { start: number; end: number; text: string }

/** A line's words with times: the stored ones when present, else the line's span spread over its
 *  words in proportion to their length (as fofoca-core's `approx_words` does). */
export function wordTimes(seg: Pick<Segment, "start" | "end" | "text" | "words">): TimedWord[] {
  if (seg.words?.length) return seg.words.map((w) => ({ start: w.start, end: w.end, text: w.text.trim() })).filter((w) => w.text);
  const parts = seg.text.split(/\s+/).filter(Boolean);
  const total = parts.reduce((n, p) => n + p.length, 0) || 1;
  const span = Math.max(0, seg.end - seg.start);
  let at = seg.start;
  return parts.map((text) => {
    const start = at;
    at += (span * text.length) / total;
    return { start, end: at, text };
  });
}

/** Index of the word being said at `t`: the last one starting at or before it (-1 before the first). */
export function wordAt(words: TimedWord[], t: number): number {
  return lineAt(words.map((w) => w.start), t);
}

/** Playback can't run past the audio, and the transcript may outlast the audio by a little. */
export function clamp(t: number, duration: number): number {
  return Math.min(Math.max(0, t), Math.max(0, duration));
}

/** Pointer x (px from the lane's left edge) → meeting time. */
export function timeAtX(x: number, width: number, duration: number): number {
  if (width <= 0) return 0;
  return clamp((x / width) * duration, duration);
}

export interface LaneBlock { left: number; width: number; seg: number }
/** Lane blocks as percentages of the lane; lines past the end are cut, empty ones dropped. */
export function laneBlocks(segs: { start: number; end: number }[], duration: number): LaneBlock[] {
  if (duration <= 0) return [];
  const out: LaneBlock[] = [];
  segs.forEach((s, i) => {
    const a = clamp(s.start, duration), b = clamp(s.end, duration);
    if (b > a) out.push({ left: (a / duration) * 100, width: ((b - a) / duration) * 100, seg: i });
  });
  return out;
}
