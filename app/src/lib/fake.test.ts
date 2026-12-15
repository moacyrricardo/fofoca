// Run with `npm test`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { BUSY, call } from "./fake";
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
