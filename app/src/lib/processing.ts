// Processing screen and meeting list (spec 028, D10): step states → what the UI shows.
// Type-only imports, so `npm test` can run it under plain Node.

import type { ProcessingEvent, StepState, StepView } from "./types";

export const STEP_INFO: Record<string, { title: string; detail: string }> = {
  convert: { title: "Convert the file", detail: "to the audio fo-foca transcribes" },
  screenshots: { title: "Match the screenshots", detail: "taken during the call" },
  track_call: { title: "Transcribe the call track", detail: "everyone on the call · Whisper" },
  track_you: { title: "Transcribe your mic track", detail: "you · Whisper" },
  merge: { title: "Merge the two tracks", detail: "one transcript, in time order" },
  diarize: { title: "Separate speakers", detail: "voices on the call, and on your mic when you asked · runs on the processor" },
  speakers: { title: "Name the lines", detail: "who said each line" },
  notes: { title: "Write checked notes", detail: "summary, decisions and tasks — each checked against what was said" },
  retention: { title: "Keep or delete the audio", detail: "as set in Settings → Storage" },
};

export const stepTitle = (id: string) => STEP_INFO[id]?.title ?? id;

export const STATE_LABEL: Record<StepState, string> = { waiting: "waiting", running: "running", done: "done", skipped: "skipped", failed: "failed" };

/** The chip next to a step. */
export const resourceChip = (s: StepView) => (s.resource === "disk" ? "disk" : s.resource.toUpperCase());

/** Every step is done or skipped. */
export const isFinished = (e: ProcessingEvent) => e.steps.every((s) => s.state === "done" || s.state === "skipped");

/** Something is still to happen (queued, running, or failed and waiting for a Retry). */
export const isActive = (e: ProcessingEvent | undefined): e is ProcessingEvent => !!e && !isFinished(e);

export const failedStep = (e: ProcessingEvent | undefined) => e?.steps.find((s) => s.state === "failed");

/** Progress text for a running step, when it's known and not trivial. */
export const percent = (s: StepView) => (s.state === "running" && s.progress > 0 && s.progress < 1 ? `${Math.round(s.progress * 100)}%` : "");

export interface RowStatus {
  kind: "queued" | "running" | "failed";
  /** One chip each. */
  parts: { text: string; resource: StepView["resource"] }[];
  /** The step a Retry runs. */
  retry: StepView["id"] | null;
}

/** What the meeting list row shows for a meeting being processed; null when it isn't. */
export function rowStatus(e: ProcessingEvent | undefined): RowStatus | null {
  if (!isActive(e)) return null;
  const failed = failedStep(e);
  if (failed) return { kind: "failed", parts: [{ text: `${stepTitle(failed.id)} failed`, resource: failed.resource }], retry: failed.id };
  const running = e.steps.filter((s) => s.state === "running");
  if (!running.length) return { kind: "queued", parts: [{ text: "Queued", resource: "disk" }], retry: null };
  return { kind: "running", parts: running.map((s) => ({ text: [stepTitle(s.id), percent(s)].filter(Boolean).join(" "), resource: s.resource })), retry: null };
}

export type Transition = "none" | "finished" | "failed";

/** Keep the newest event per meeting and say what just happened to it (for a toast). */
export function applyEvent(all: Record<string, ProcessingEvent>, e: ProcessingEvent): Transition {
  const before = all[e.meeting_id];
  all[e.meeting_id] = e;
  if (isFinished(e) && !(before && isFinished(before))) return "finished";
  if (failedStep(e) && !failedStep(before)) return "failed";
  return "none";
}

/** Heading of the processing screen. */
export function processingTitle(e: ProcessingEvent | undefined, stopping: boolean): string {
  if (!e) return stopping ? "Saving your meeting" : "Processing your meeting";
  if (isFinished(e)) return "Your meeting is ready";
  if (failedStep(e)) return "A step needs a retry";
  return "Processing your meeting";
}

/** New recording is enabled while processing (D9); only a running recording blocks it. */
export const canStartRecording = (recording: boolean) => !recording;

/** The quit dialog's text (D9). */
export function quitText(q: { meeting_id: string | null; processing: number }): { question: string; later: string | null } {
  const n = q.processing;
  const later = n ? `${n === 1 ? "One meeting is" : `${n} meetings are`} still being processed — ${n === 1 ? "it continues" : "they continue"} the next time fo-foca opens.` : null;
  return { question: q.meeting_id ? "A recording is running. Stop and save it, or keep recording?" : "Quit fo-foca?", later };
}
