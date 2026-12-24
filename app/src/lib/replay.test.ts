// Run with `npm test`: esbuild (shipped with Vite) bundles this file, Node's test runner runs it.
import { test } from "node:test";
import assert from "node:assert/strict";
import { clamp, crossedGap, endStops, laneBlocks, lineAt, nextRate, ReplayClock, RESYNC_COOLDOWN_S, resync, timeAtX, wordAt, wordTimes } from "./replay";
import type { ReplayAction, TrackId } from "./replay";
import { TimeMap } from "./timemap";

test("resync only corrects drift beyond the tolerance", () => {
  assert.equal(resync(10, 10.1), null);
  assert.equal(resync(10, 9.88), null);
  assert.equal(resync(10, 10.2), 10);
  assert.equal(resync(10, 9.5), 10);
});

test("resync waits out the cooldown and a seeking or buffering element", () => {
  assert.equal(resync(10, 9, RESYNC_COOLDOWN_S - 0.1), null); // seeked moments ago
  assert.equal(resync(10, 9, RESYNC_COOLDOWN_S), 10);
  assert.equal(resync(10, 9, Infinity, true), null); // currentTime is stale while seeking
});

test("speed cycles 1 → 1.25 → 1.5 → 2 → 1", () => {
  assert.deepEqual([1, 1.25, 1.5, 2].map(nextRate), [1.25, 1.5, 2, 1]);
  assert.equal(nextRate(3), 1); // unknown rate starts over
});

test("lineAt finds the last line starting at or before t", () => {
  const starts = [0, 8, 16, 24];
  assert.equal(lineAt(starts, -1), -1);
  assert.equal(lineAt(starts, 0), 0);
  assert.equal(lineAt(starts, 7.9), 0);
  assert.equal(lineAt(starts, 8), 1);
  assert.equal(lineAt(starts, 100), 3);
  assert.equal(lineAt([], 5), -1);
  assert.equal(lineAt([2], 1), -1);
});

test("wordTimes uses stored words, else spreads the line by word length", () => {
  const stored = wordTimes({ start: 0, end: 2, text: "oi tudo", words: [{ start: 0, end: 0.5, text: " oi", p: 1 }, { start: 0.5, end: 2, text: " tudo", p: 1 }] });
  assert.deepEqual(stored, [{ start: 0, end: 0.5, text: "oi" }, { start: 0.5, end: 2, text: "tudo" }]);
  const approx = wordTimes({ start: 10, end: 16, text: "ab abcd", words: [] });
  assert.deepEqual(approx.map((w) => w.text), ["ab", "abcd"]);
  assert.equal(approx[0].start, 10);
  assert.equal(approx[1].start, 12);
  assert.equal(approx[1].end, 16);
  assert.deepEqual(wordTimes({ start: 0, end: 1, text: "  ", words: [] }), []);
});

test("wordAt picks the word being said", () => {
  const w = wordTimes({ start: 10, end: 16, text: "ab abcd", words: [] });
  assert.equal(wordAt(w, 9), -1);
  assert.equal(wordAt(w, 11), 0);
  assert.equal(wordAt(w, 12.5), 1);
});

test("lane geometry", () => {
  assert.equal(clamp(-3, 60), 0);
  assert.equal(clamp(70, 60), 60);
  assert.equal(timeAtX(50, 200, 80), 20);
  assert.equal(timeAtX(-10, 200, 80), 0);
  assert.equal(timeAtX(500, 200, 80), 80);
  assert.equal(timeAtX(10, 0, 80), 0);
  assert.deepEqual(laneBlocks([{ start: 0, end: 10 }, { start: 30, end: 50 }, { start: 45, end: 45 }], 40), [
    { left: 0, width: 25, seg: 0 },
    { left: 75, width: 25, seg: 1 },
  ]);
  assert.deepEqual(laneBlocks([{ start: 0, end: 1 }], 0), []);
});

// ---- spec 021: the replay clock on meeting time, driven by simulated elements

/** Two elements advancing `dt` per tick while playing; the clock's actions applied to them. */
class Sim {
  pos: Partial<Record<TrackId, number>> = {};
  playing = new Set<TrackId>();
  now = 100;
  log: { time: number; master: TrackId; acts: ReplayAction[] }[] = [];
  constructor(public clock: ReplayClock) {}
  apply(acts: ReplayAction[]) {
    for (const a of acts) {
      if (a.kind === "seek") this.pos[a.track] = a.to;
      else if (a.kind === "pause") this.playing.delete(a.track);
      else this.playing.add(a.track);
    }
  }
  seek(t: number) {
    const acts = this.clock.seek(t, this.now);
    for (const k of this.clock.tracks()) this.pos[k] ??= 0;
    this.apply(acts);
    this.playing = new Set(this.clock.active());
    return acts;
  }
  tick(dt = 0.02, busy = false) {
    this.now += dt;
    for (const k of this.playing) this.pos[k]! += dt;
    const acts = this.clock.step({ ...this.pos }, this.now, busy);
    this.apply(acts);
    this.log.push({ time: this.clock.time, master: this.clock.master, acts });
    return acts;
  }
  runUntil(t: number, dt = 0.02) {
    while (this.clock.time < t) this.tick(dt);
  }
}

const ID: [number, number][] = [[0, 0], [100, 1600000]];
/** Anchors of a track with gaps `[start, end)` (meeting s), samples at 16 kHz elsewhere. */
function withGaps(...gaps: [number, number][]): [number, number][] {
  const out: [number, number][] = [[0, 0]];
  let samples = 0, t = 0;
  for (const [a, b] of gaps) {
    samples += (a - t) * 16000;
    out.push([a, samples], [b, samples]);
    t = b;
  }
  out.push([100, samples + (100 - t) * 16000]);
  return out;
}
const clockOf = (call: [number, number][], mic: [number, number][]) => new ReplayClock({ call: new TimeMap(call), mic: new TimeMap(mic) });
const seeksOf = (s: Sim, track: TrackId) => s.log.flatMap((l) => l.acts.filter((a) => a.kind === "seek" && a.track === track));

test("crossedGap: an edge exactly on a tick, and no gap crossed", () => {
  const m = new TimeMap(withGaps([10, 15]));
  assert.deepEqual(crossedGap(m, 9.98, 10.0), { start: 10, end: 15, file: 10 });
  assert.equal(crossedGap(m, 10.0, 10.02), null); // resumed at the edge: not crossed again
  assert.equal(crossedGap(m, 5, 9.99), null);
  assert.equal(crossedGap(m, 10.02, 9.0), null); // backwards (a seek)
});

test("uninterrupted playback across a call gap", () => {
  const s = new Sim(clockOf(withGaps([10, 15]), ID));
  s.seek(9.99);
  assert.equal(s.clock.master, "call");
  s.tick(); // call file 10.01 crosses its edge
  assert.equal(s.clock.master, "mic");
  assert.ok(s.clock.time >= 10.0 && s.clock.time <= 10.02, `${s.clock.time}`);
  assert.ok(!s.playing.has("call"));
  let prev = s.clock.time;
  while (s.clock.time < 14.99) {
    s.tick();
    assert.ok(s.clock.time - prev <= 0.02 + 1e-9 && s.clock.time >= prev, `step ${prev} → ${s.clock.time}`);
    prev = s.clock.time;
  }
  assert.deepEqual(seeksOf(s, "mic"), [], "the mic is never re-synced past its speech");
  s.runUntil(15.05);
  assert.equal(s.clock.master, "call");
  assert.ok(s.playing.has("call"));
  const resumed = seeksOf(s, "call").at(-1);
  assert.ok(resumed?.kind === "seek" && resumed.to >= 10.0 && resumed.to < 10.02, `the call resumes at its edge: ${JSON.stringify(resumed)}`);
  assert.ok(s.clock.time >= 15.05 && s.clock.time < 15.08, `${s.clock.time}`);
});

test("seek into a call gap: the mic is master, the call waits", () => {
  const s = new Sim(clockOf(withGaps([10, 15]), ID));
  const acts = s.seek(12);
  assert.equal(s.clock.master, "mic");
  assert.deepEqual(s.clock.active(), ["mic"]);
  assert.ok(acts.some((a) => a.kind === "pause" && a.track === "call"));
  assert.equal(s.pos.mic, 12);
  s.runUntil(15.01);
  assert.equal(s.clock.master, "call");
});

test("the follower is paused in its gap and resumes at the mapped position", () => {
  const s = new Sim(clockOf(ID, withGaps([20, 21])));
  s.seek(19.9);
  s.runUntil(20.5);
  assert.ok(!s.playing.has("mic"), "the mic is paused: silence");
  assert.equal(s.clock.master, "call");
  s.runUntil(21.05);
  assert.ok(s.playing.has("mic"));
  assert.ok(Math.abs(s.pos.mic! - (s.clock.time - 1)) < 0.05, "mic file = meeting time − its 1 s gap");
});

test("a pause (both tracks in a gap) is skipped whole", () => {
  const s = new Sim(clockOf(withGaps([60, 90]), withGaps([60, 90])));
  s.seek(59.9);
  s.runUntil(60.2);
  assert.ok(s.log.some((l) => Math.abs(l.time - 90) < 1e-6), "jumps 60 → 90");
  assert.ok(!s.log.some((l) => l.time > 60.001 && l.time < 89.999));
  assert.deepEqual(new Set(s.clock.active()), new Set(["call", "mic"]));
  // a seek into the pause lands at its end
  s.seek(75);
  assert.ok(Math.abs(s.clock.time - 90) < 1e-9);
});

test("overlapping gaps: the call missing [10, 15), the mic [12, 18)", () => {
  const s = new Sim(clockOf(withGaps([10, 15]), withGaps([12, 18])));
  s.seek(9.9);
  const masterAt = (t: number) => { s.runUntil(t); return s.clock.master; };
  assert.equal(masterAt(11), "mic", "the mic plays 10–12");
  s.runUntil(12.1);
  assert.ok(s.log.some((l) => Math.abs(l.time - 15) < 1e-6) && !s.log.some((l) => l.time > 12.001 && l.time < 14.999), "12 → 15");
  assert.equal(masterAt(16), "call");
  assert.ok(!s.playing.has("mic"), "the call alone 15–18");
  s.runUntil(18.05);
  assert.deepEqual(new Set(s.clock.active()), new Set(["call", "mic"]));
});

test("overlapping gaps: the mic missing [10, 15), the call [12, 18)", () => {
  const s = new Sim(clockOf(withGaps([12, 18]), withGaps([10, 15])));
  s.seek(9.9);
  s.runUntil(11);
  assert.equal(s.clock.master, "call");
  assert.ok(!s.playing.has("mic"), "the call plays 10–12");
  s.runUntil(12.1);
  assert.ok(s.log.some((l) => Math.abs(l.time - 15) < 1e-6) && !s.log.some((l) => l.time > 12.001 && l.time < 14.999), "12 → 15");
  s.runUntil(16);
  assert.equal(s.clock.master, "mic", "the mic is master 15–18");
  s.runUntil(18.05);
  assert.equal(s.clock.master, "call", "the call takes the clock back at 18");
});

test("re-sync safeguards with a mapped target", () => {
  // the mic starts 0.5 s late: its target is meeting time − 0.5
  const late: [number, number][] = [[0.5, 0], [100.5, 1600000]];
  const fresh = () => {
    const s = new Sim(clockOf(ID, late));
    s.seek(30);
    s.now += 10; // well past the seek's cooldown
    return s;
  };
  let s = fresh();
  s.pos.mic! += 0.2;
  assert.deepEqual(s.tick(0.02, true), [], "busy: no seek");
  s = fresh();
  s.pos.mic! += 0.1;
  assert.deepEqual(s.tick(), [], "0.1 s is under the threshold");
  s = fresh();
  s.pos.mic! += 0.2;
  const acts = s.tick();
  assert.equal(acts.length, 1);
  assert.ok(acts[0].kind === "seek" && Math.abs(acts[0].to - 29.52) < 1e-6, JSON.stringify(acts));
  // 1 s after a user seek: none; after 3 s: one
  s = new Sim(clockOf(ID, late));
  s.seek(30);
  s.now += 1;
  s.pos.mic! += 0.2;
  assert.deepEqual(s.tick(), []);
  s.now += RESYNC_COOLDOWN_S;
  assert.equal(s.tick().length, 1);
});

test("an edge transfer 1 s after a user seek still happens, and the next correction waits 3 s from it", () => {
  const s = new Sim(clockOf(withGaps([10, 15]), ID));
  s.seek(9.0);
  s.now += 0.95;
  s.pos.mic! -= 0.2; // drifted: the handover must still be at the edge
  s.tick(0.05); // call 9.05 → cooldown says no correction
  for (let i = 0; i < 5; i++) s.tick(0.2); // call crosses 10 at ~1 s after the seek
  const handover = s.log.findIndex((l) => l.master === "mic");
  assert.ok(handover >= 0, "the clock went to the mic at the edge");
  assert.ok(s.log[handover].acts.some((a) => a.kind === "seek" && a.track === "mic"), "the mic is moved to the gap's start");
  const at = s.clock.lastSeek;
  // back to both tracks after 15 s, then a drift: no correction before 3 s from the last move
  s.runUntil(15.1);
  const moved = s.clock.lastSeek;
  assert.ok(moved >= at);
  s.pos.mic! += 0.3;
  assert.deepEqual(s.tick(0.02).filter((a) => a.kind === "seek"), []);
  s.now = moved + RESYNC_COOLDOWN_S;
  assert.equal(s.tick(0.02).filter((a) => a.kind === "seek").length, 1);
});

test("highlight lookups at meeting times", () => {
  // lines in meeting time; the call lost 10–15, so call file 12 is meeting 17
  const starts = [0, 9, 16, 20];
  const call = new TimeMap(withGaps([10, 15]));
  assert.equal(lineAt(starts, call.toMeeting(12)), 2);
  assert.equal(lineAt(starts, call.toMeeting(9.5)), 1);
});

test("legacy replay ends with the master; a mapped tail plays on (spec 021)", () => {
  // no timing: identity maps. A 100 s call and a 104 s mic end at the call's end, as before 021
  const legacy = () => new ReplayClock({ call: new TimeMap(undefined), mic: new TimeMap(undefined) });
  assert.equal(endStops(legacy(), "call", false), true, "call (master) ends at 100: stop");
  // a 104 s call and a 100 s mic: the mic's end alone doesn't stop, the call's does
  const c = legacy();
  assert.equal(endStops(c, "mic", false), false);
  assert.equal(endStops(c, "call", false), true);
  // mic only: its end stops
  assert.equal(endStops(new ReplayClock({ mic: new TimeMap(undefined) }), "mic", false), true);
  // timed: the call ends at 100 but the mic's anchors run to 104, so its tail plays on
  const timed = new ReplayClock({ call: new TimeMap([[0, 0], [100, 1600000]]), mic: new TimeMap([[0, 0], [104, 1664000]]) });
  assert.equal(endStops(timed, "call", true), false, "mic tail still to play");
  assert.equal(endStops(timed, "mic", true), true);
});

test("a track that starts late waits for its first anchor: initial play and rewind (spec 021)", () => {
  // the mic's first sample is at meeting 2 s; the call starts at 0
  const s = new Sim(clockOf([[0, 0], [100, 1600000]], [[2, 0], [100, 1568000]]));
  s.seek(0); // initial play goes through the same waiting logic
  assert.deepEqual([...s.playing], ["call"], "the mic doesn't play before its first anchor");
  s.runUntil(1);
  assert.equal(s.pos.mic, 0, "at meeting 1 s the mic hasn't played anything");
  assert.ok(!s.playing.has("mic"));
  s.runUntil(2.1);
  assert.ok(s.playing.has("mic"), "the mic starts at its first anchor");
  assert.ok(Math.abs(s.pos.mic! - (s.clock.time - 2)) <= 0.03, `mic at file ${s.pos.mic} for meeting ${s.clock.time}`);
  // rewind after playing on
  s.runUntil(5);
  s.seek(0);
  assert.equal(s.pos.mic, 0);
  assert.ok(!s.playing.has("mic"), "rewound before its first anchor: the mic waits again");
  s.runUntil(1);
  assert.equal(s.pos.mic, 0);
  s.runUntil(2.1);
  assert.ok(s.playing.has("mic") && s.pos.mic! <= 0.13, "and resumes at file 0 when that point is reached");
});
