// Run with `npm test`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { displayIndex, speakerColor, speakerName } from "./format";

const unnamed = (...keys: string[]) => Object.fromEntries(keys.map((k) => [k, {}]));

test("displayIndex numbers call voices first, then mic voices, each by key number", () => {
  const both = unnamed("m1", "s2", "s1");
  assert.deepEqual(["s1", "s2", "m1"].map((k) => displayIndex(k, both)), [1, 2, 3]);
  const room = unnamed("m2", "m1");
  assert.deepEqual(["m1", "m2"].map((k) => displayIndex(k, room)), [1, 2]);
  // by number, not text order (s10 would sort before s2 as text)
  const many = unnamed("s10", "s2", "m11", "m3");
  assert.deepEqual(["s2", "s10", "m3", "m11"].map((k) => displayIndex(k, many)), [1, 2, 3, 4]);
  // "you" is not a voice; a key missing from the roster counts as if it were there
  assert.equal(displayIndex("m1", { you: {}, s1: {} }), 2);
  assert.equal(displayIndex("s3", {}), 1);
});

test("speakerName shows names, else Person N across both tracks, else You / Call", () => {
  const speakers = { s1: { name: "Bruno" }, m1: {}, m2: { name: "" } };
  assert.equal(speakerName({ speaker: "s1", track: "call" }, speakers), "Bruno");
  assert.equal(speakerName({ speaker: "m1", track: "you" }, speakers), "Person 2");
  assert.equal(speakerName({ speaker: "m2", track: "you" }, speakers), "Person 3");
  assert.equal(speakerName({ speaker: "you", track: "you" }, speakers), "You");
  assert.equal(speakerName({ speaker: null, track: "you" }, speakers), "You");
  assert.equal(speakerName({ speaker: null, track: "call" }, speakers), "Call");
});

test("speakerColor follows the same index as Person N", () => {
  const speakers = unnamed("s1", "m1", "m2");
  const call = speakerColor({ speaker: "s1", track: "call" }, speakers);
  const mic1 = speakerColor({ speaker: "m1", track: "you" }, speakers);
  // a room-only meeting: m1 is Person 1 and takes the first colour, like s1 does on a call
  assert.equal(speakerColor({ speaker: "m1", track: "you" }, unnamed("m1")), call);
  assert.notEqual(mic1, call);
  assert.notEqual(speakerColor({ speaker: "m2", track: "you" }, speakers), mic1);
  assert.equal(speakerColor({ speaker: "you", track: "you" }, speakers), "var(--teal)");
  assert.equal(speakerColor({ speaker: null, track: "call" }, speakers), "var(--coral)");
});
