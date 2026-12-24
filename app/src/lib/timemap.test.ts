// Run with `npm test`. Spec 021: the TypeScript mirror of fofoca-core's TimeMap.
import { test } from "node:test";
import assert from "node:assert/strict";
import { TimeMap } from "./timemap";

const near = (a: number | null, b: number, tol = 1e-9) => assert.ok(a !== null && Math.abs(a - b) <= tol, `${a} vs ${b}`);

test("no timing is the identity", () => {
  const m = new TimeMap(null);
  assert.equal(m.toMeeting(12.5), 12.5);
  assert.equal(m.toFile(12.5), 12.5);
  assert.deepEqual(m.gaps(), []);
  assert.equal(m.end(), null);
});

test("boundary ownership in both directions", () => {
  const m = new TimeMap([[60.0, 960000], [63.0, 960000], [63.1, 961600]]);
  near(m.toMeeting(60.05), 63.05); // not 61.55, inside the gap
  near(m.toMeeting(60.0), 63.0);
  assert.equal(m.toFile(61.55), null);
  near(m.toFile(63.0), 60.0);
  near(m.toFile(63.05), 60.05);
  near(m.toMeeting(59.99), 59.99);
  assert.deepEqual(m.gaps(), [{ start: 60, end: 63, file: 60 }]);
});

test("offset, drift, extrapolation and a backward anchor", () => {
  const off = new TimeMap([[0.085, 0], [10.085, 160000]]);
  near(off.toMeeting(5), 5.085);
  near(off.toMeeting(20), 20.085);
  const drift = new TimeMap([[0, 0], [600, 9587520]]);
  near(drift.toFile(300)! * 16000, 4793760, 1e-3);
  const back = new TimeMap([[0, 0], [10, 160000], [9, 176000], [20, 320000]]);
  let prev = -Infinity;
  for (let f = 0; f <= 20; f += 0.01) {
    const v = back.toMeeting(f);
    assert.ok(v >= prev);
    prev = v;
  }
});

test("round trip outside gaps", () => {
  const m = new TimeMap([[0.1, 0], [60, 958000], [63, 958000], [120, 1870000]]);
  for (let t = 0.1; t < 120; t += 0.37) {
    const f = m.toFile(t);
    if (f === null) assert.ok(t >= 60 && t < 63);
    else near(m.toMeeting(f), t, 1e-6);
  }
});
