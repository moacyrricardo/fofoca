// Run with `npm test`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { emptyVoicesText, foundVoicesText, micNamed, micToggle, voiceGroups, voicesOf } from "./speakers";
import type { MeetingMeta, Segment } from "./types";

const line = (start: number, speaker: string, track: "you" | "call" = speaker.startsWith("s") ? "call" : "you"): Segment =>
  ({ start, end: start + 5, text: `linha ${start}`, track, words: [], speaker });
const meta: MeetingMeta = { id: "m", title: "t", started_at: "2026-11-19T10:00:00-03:00", duration_s: 60, finished: true, steps_done: ["speakers"] };

test("voicesOf lists voices in Person N order with talk time and samples", () => {
  const vs = voicesOf({ segments: [line(0, "m1"), line(5, "s1"), line(10, "m1")], speakers: { m1: { name: "Carla" }, s1: {} } });
  assert.deepEqual(vs.map((v) => v.key), ["s1", "m1"]);
  assert.equal(vs[1].name, "Carla");
  assert.equal(vs[1].talk, 10);
  assert.equal(vs[1].first?.start, 0);
});

test("voiceGroups: one ungrouped list when the mic is off, call and mic groups when on", () => {
  const vs = voicesOf({ segments: [line(0, "s1"), line(5, "m1"), line(10, "m2")], speakers: { s1: {}, m1: {}, m2: {} } });
  const off = voiceGroups(vs, false);
  assert.equal(off.length, 1);
  assert.equal(off[0].title, null);
  assert.equal(off[0].voices.length, 3);
  const on = voiceGroups(vs, true);
  assert.deepEqual(on.map((g) => g.title), ["🎧 On the call", "🎙 On the mic"]);
  assert.deepEqual(on.map((g) => g.voices.map((v) => v.key)), [["s1"], ["m1", "m2"]]);
  // an in-room meeting: nothing on the call, and the group says so
  const room = voiceGroups(vs.filter((v) => v.key.startsWith("m")), true);
  assert.equal(room[0].voices.length, 0);
  assert.equal(room[0].empty, "No voices on the call track.");
});

test("micNamed asks before turning off only when a mic voice has a name", () => {
  assert.equal(micNamed({ s1: { name: "Bruno" }, m1: {} }), false);
  assert.equal(micNamed({ m1: { name: "  " } }), false);
  assert.equal(micNamed({ m2: { name: "Carla" } }), true);
  assert.equal(micNamed(undefined), false);
});

test("micToggle: hidden without mic audio, disabled like Separate again and while asking", () => {
  assert.deepEqual(micToggle(meta, true, false, false), { shown: true, checked: false, disabled: false, reason: "" });
  assert.equal(micToggle({ ...meta, separate_mic: true }, true, false, false).checked, true);
  assert.equal(micToggle({ ...meta, imported_from: "call.m4a" }, undefined, false, false).shown, false);
  assert.equal(micToggle(meta, false, false, false).shown, false);
  assert.equal(micToggle(meta, undefined, false, false).shown, true); // not known yet
  assert.equal(micToggle(meta, true, true, false).disabled, true);
  assert.equal(micToggle(meta, true, false, true).disabled, true);
});

test("micToggle after the audio is deleted: can't turn on (and says why), can still turn off", () => {
  const gone = { ...meta, audio_deleted_at: "2026-11-20T10:00:00-03:00" };
  for (const hasMic of [undefined, false]) {
    const off = micToggle(gone, hasMic, false, false);
    assert.equal(off.shown, true);
    assert.equal(off.disabled, true);
    assert.match(off.reason, /deleted.*Settings → Storage/);
  }
  const on = micToggle({ ...gone, separate_mic: true }, false, false, false);
  assert.deepEqual([on.shown, on.checked, on.disabled, on.reason], [true, true, false, ""]);
  assert.equal(micToggle({ ...gone, imported_from: "call.m4a" }, undefined, false, false).shown, false);
});

test("empty state suggests the mic only when it's off and can be turned on", () => {
  assert.deepEqual(emptyVoicesText(meta, true), ["No other voices were found on the call track.", "In a room with several people? Separate the voices on the mic too."]);
  assert.equal(emptyVoicesText({ ...meta, separate_mic: true }, true).length, 1);
  assert.equal(emptyVoicesText(meta, false).length, 1);
  assert.equal(emptyVoicesText({ ...meta, audio_deleted_at: "2026-11-20T10:00:00-03:00" }, true).length, 1);
  assert.equal(emptyVoicesText({ steps_done: [] }, false)[0], "Voices on the call haven't been separated for this meeting yet.");
});

test("foundVoicesText names both counts when the mic is separated", () => {
  const speakers = { s1: {}, s2: {}, m1: {}, m2: {}, m3: {} };
  assert.equal(foundVoicesText({ meta: { ...meta, separate_mic: true }, speakers }), "Found 2 voice(s) on the call and 3 on the mic.");
  assert.equal(foundVoicesText({ meta, speakers: { s1: {} } }), "Found 1 voice(s) on the call.");
});
