// Run with `npm test`: esbuild (shipped with Vite) bundles this file, Node's test runner runs it.
import { test } from "node:test";
import assert from "node:assert/strict";
import { Requests, startTracks, type Playable, type Resumable } from "./playback";

/** A promise settled from outside. */
function deferred() {
  let resolve!: () => void, reject!: (e: unknown) => void;
  const promise = new Promise<void>((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

/** A context whose resume() waits until the test settles it. */
function slowContext() {
  const d = deferred();
  const ctx: Resumable = { resume: () => d.promise };
  return { ctx, ...d };
}

/** A track that counts play() calls; `fail` makes play() reject. */
function track(fail?: unknown) {
  const t = { plays: 0, play: () => { t.plays++; return fail === undefined ? Promise.resolve() : Promise.reject(fail); } };
  return t satisfies Playable;
}

test("a current request resumes, then plays the tracks it captured", async () => {
  const r = new Requests(), id = r.start();
  const a = track(), b = track();
  const out = await startTracks({ resume: async () => {} }, [a, b], () => r.isCurrent(id));
  assert.deepEqual(out, { kind: "started" });
  assert.deepEqual([a.plays, b.plays], [1, 1]);
});

test("delayed resume success after leaving for another meeting: stale, no track is played", async () => {
  const r = new Requests(), slow = slowContext();
  const oldTrack = track(), newTrack = track();
  const id = r.start();
  const pending = startTracks(slow.ctx, [oldTrack], () => r.isCurrent(id));
  r.cancel(); // unload (leaving the page), then the next meeting is loaded with its own track
  slow.resolve();
  assert.deepEqual(await pending, { kind: "stale" });
  assert.deepEqual([oldTrack.plays, newTrack.plays], [0, 0]);
});

test("delayed resume failure after navigation: stale, the error isn't reported", async () => {
  const r = new Requests(), slow = slowContext();
  const id = r.start();
  const pending = startTracks(slow.ctx, [track()], () => r.isCurrent(id));
  r.cancel();
  slow.reject(new Error("context closed"));
  assert.deepEqual(await pending, { kind: "stale" });
});

test("tracks failing after a pause: stale", async () => {
  const r = new Requests(), d = deferred();
  const id = r.start();
  let plays = 0;
  // once play() is in flight, pause() cancels the request and aborts the pending play()
  const t: Playable = { play: () => { plays++; setTimeout(() => { r.cancel(); d.reject(new Error("AbortError")); }); return d.promise; } };
  assert.deepEqual(await startTracks(null, [t], () => r.isCurrent(id)), { kind: "stale" });
  assert.equal(plays, 1);
});

test("tracks failing while still current: failed, with the error", async () => {
  const r = new Requests(), id = r.start(), err = new Error("NotSupportedError");
  const out = await startTracks(null, [track(err)], () => r.isCurrent(id));
  assert.deepEqual(out, { kind: "failed", error: err });
});

test("a later play supersedes an earlier one still waiting", async () => {
  const r = new Requests(), slow = slowContext();
  const first = track();
  const id1 = r.start();
  const pending = startTracks(slow.ctx, [first], () => r.isCurrent(id1));
  const id2 = r.start();
  assert.equal(r.isCurrent(id1), false);
  assert.equal(r.isCurrent(id2), true);
  slow.resolve();
  assert.deepEqual(await pending, { kind: "stale" });
  assert.equal(first.plays, 0);
});
