// Run with `npm test`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { applyEvent, canStartRecording, isActive, processingTitle, quitText, resourceChip, rowStatus } from "./processing";
import type { ProcessingEvent, StepState, StepView } from "./types";

const step = (id: StepView["id"], state: StepState, progress = 0, resource: StepView["resource"] = "gpu"): StepView => ({ id, state, progress, resource });
const ev = (steps: StepView[]): ProcessingEvent => ({ meeting_id: "m", steps });

test("list row: queued, parallel running steps with progress, failed with Retry, nothing once done", () => {
  assert.deepEqual(rowStatus(ev([step("track_call", "waiting"), step("diarize", "waiting", 0, "cpu")]))?.parts.map((p) => p.text), ["Queued"]);
  const running = rowStatus(ev([step("track_call", "running", 0.42), step("diarize", "running", 0, "cpu"), step("notes", "waiting")]));
  assert.equal(running?.kind, "running");
  assert.deepEqual(running?.parts.map((p) => [p.text, p.resource]), [["Transcribe the call track 42%", "gpu"], ["Separate speakers", "cpu"]]);
  const failed = rowStatus(ev([step("speakers", "done", 1, "cpu"), step("notes", "failed"), step("retention", "waiting", 0, "disk")]));
  assert.equal(failed?.kind, "failed");
  assert.equal(failed?.retry, "notes");
  assert.equal(rowStatus(ev([step("notes", "skipped"), step("retention", "done", 1, "disk")])), null);
  assert.equal(rowStatus(undefined), null);
});

test("events: the newest per meeting, with a transition only when it changes", () => {
  const all: Record<string, ProcessingEvent> = {};
  assert.equal(applyEvent(all, ev([step("notes", "running")])), "none");
  assert.equal(applyEvent(all, ev([step("notes", "failed")])), "failed");
  assert.equal(applyEvent(all, ev([step("notes", "failed")])), "none", "said once");
  assert.equal(applyEvent(all, ev([step("notes", "running")])), "none");
  assert.equal(applyEvent(all, ev([step("notes", "done", 1)])), "finished");
  assert.equal(isActive(all.m), false);
});

test("processing screen: titles, chips, and buttons enabled while processing", () => {
  const e = ev([step("track_call", "running", 0.2), step("retention", "waiting", 0, "disk")]);
  assert.equal(processingTitle(undefined, true), "Saving your meeting");
  assert.equal(processingTitle(e, false), "Processing your meeting");
  assert.equal(processingTitle(ev([step("retention", "done", 1, "disk")]), false), "Your meeting is ready");
  assert.equal(processingTitle(ev([step("notes", "failed")]), false), "A step needs a retry");
  assert.deepEqual(e.steps.map(resourceChip), ["GPU", "disk"]);
  assert.equal(canStartRecording(false), true, "New recording while the last one is processing");
  assert.equal(canStartRecording(true), false);
});

test("back to back: the second recording's steps queue next to the first's", () => {
  const all: Record<string, ProcessingEvent> = {};
  applyEvent(all, { meeting_id: "first", steps: [step("track_call", "done", 1), step("diarize", "waiting", 0, "cpu")] });
  applyEvent(all, { meeting_id: "second", steps: [step("track_call", "waiting"), step("diarize", "waiting", 0, "cpu")] });
  assert.deepEqual(Object.values(all).filter(isActive).map((e) => e.meeting_id), ["first", "second"]);
  assert.equal(rowStatus(all.second)?.kind, "queued");
});

test("quit dialog says what continues next time", () => {
  assert.deepEqual(quitText({ meeting_id: null, processing: 2 }), { question: "Quit fo-foca?", later: "2 meetings are still being processed — they continue the next time fo-foca opens." });
  assert.equal(quitText({ meeting_id: "m", processing: 0 }).later, null);
  assert.match(quitText({ meeting_id: "m", processing: 1 }).later!, /^One meeting is/);
});
