// Run with `npm test`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { BUSY, call } from "./fake";
import { switchMic } from "./speakers";
import type { Meeting } from "./types";

const ID = "2026-11-19-140200";

// Spec 025 review (S5): leaving the meeting and opening it again while a speakers run is still out
// lets the tab send a second run. The backend holds the meeting, so the second one is refused
// instead of racing the first and writing an older choice over a newer one.
test("a second speakers run on a meeting is refused until the first one ends", async () => {
  const first = call<Meeting>("separate_speakers", { id: ID, separateMic: false });
  await assert.rejects(call("separate_speakers", { id: ID, separateMic: true }), { message: BUSY });
  await assert.rejects(call("retranscribe", { id: ID }), { message: BUSY });
  assert.equal((await first).meta.separate_mic, false, "the first run's choice stands");

  const again = await call<Meeting>("separate_speakers", { id: ID, separateMic: true });
  assert.equal(again.meta.separate_mic, true, "released once the first run ends");
});

// Spec 025 re-review (S6): ticking the mic switch while a run is out is refused, and the box must
// not stay ticked over a choice that was never saved. One retry after the run ends turns it on.
test("a refused mic switch stays off and one retry turns it on", async () => {
  const id = "2026-11-18-103000";
  const run = (on: boolean) => call<Meeting>("separate_speakers", { id, separateMic: on });
  const reload = () => call<Meeting>("get_meeting", { id });
  const first = call<Meeting>("separate_speakers", { id });

  const box = { checked: true }; // the click flips the box before the handler runs
  const refused = await switchMic(box, false, run, reload);
  assert.equal(refused.error instanceof Error && refused.error.message, BUSY);
  assert.equal(box.checked, false, "a refused switch stays off");
  assert.notEqual(refused.meeting?.meta.separate_mic, true, "nothing was saved");

  await first;
  box.checked = true;
  const retried = await switchMic(box, false, run, reload);
  assert.equal(retried.error, undefined);
  assert.equal(box.checked, true);
  assert.equal(retried.meeting?.meta.separate_mic, true, "one retry turns it on");
});
