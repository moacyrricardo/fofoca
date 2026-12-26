// Backend bridge. Inside Tauri it calls the Rust commands; in a plain browser (`npm run dev`
// without Tauri) it falls back to a scripted fake so the UI can be developed and screenshotted.

import type { ShotChoice, ShotSettings, ShotView, AudioConfig, DownloadEvent, ExportEvent, ExportOptions, ExportPlan, TaskItem, ModelSetting, ModelsView, Workflow, WorkflowView, ProcessingEvent, QuitRequest, StorageView, CalendarSettings, CalendarSource, ConfigView, LabelCount, Meeting, MeetingMeta, SessionEvent, Upcoming } from "./types";
import * as fake from "./fake";
import type { TrackUrls } from "./player.svelte";

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** True in a plain browser, where the fake backend is used (UI development / screenshots). */
export const preview = !inTauri;

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (!inTauri) return fake.call<T>(cmd, args);
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(cmd, args);
}

export const api = {
  config: () => call<ConfigView>("get_config"),
  meetings: () => call<MeetingMeta[]>("list_meetings"),
  meeting: (id: string) => call<Meeting>("get_meeting", { id }),
  tasks: () => call<TaskItem[]>("list_tasks"),
  renameSpeaker: (id: string, speaker: string, name: string) => call<Meeting>("rename_speaker", { id, speaker, name }),
  retranscribe: (id: string) => call<void>("retranscribe", { id }),
  /** Spec 028: run a failed step again, first. */
  retryStep: (id: string, step: string) => call<void>("retry_step", { id, step }),
  /** Every meeting being processed now. */
  processingState: () => call<ProcessingEvent[]>("processing_state"),
  /** Quit without waiting; processing continues at the next start. */
  quitNow: () => call<void>("quit_now"),
  /** `separateMic` saves whether the mic track is separated too (spec 025); omitted, the stored choice is used. */
  separateSpeakers: (id: string, separateMic?: boolean) => call<Meeting>("separate_speakers", { id, separateMic: separateMic ?? null }),
  writeNotes: (id: string) => call<Meeting>("write_notes", { id }),
  setKeepAudio: (id: string, keep: boolean) => call<Meeting>("set_keep_audio", { id, keep }),
  deleteAudio: (id: string) => call<Meeting>("delete_audio", { id }),
  /** Playable URLs of the meeting's audio files that still exist (spec 014). */
  audioTracks: async (id: string): Promise<TrackUrls> => {
    if (!inTauri) return fake.audioTracks(id);
    // Loopback http:// URLs — WebKitGTK's GStreamer can't stream from asset:// (spec 014 fix).
    return call<TrackUrls>("audio_tracks", { id });
  },
  storage: () => call<StorageView>("storage"),
  workflowView: () => call<WorkflowView>("workflow_view"),
  probeHardware: () => call<WorkflowView>("probe_hardware"),
  setWorkflow: (workflow: Workflow) => call<WorkflowView>("set_workflow", { workflow }),
  modelsView: () => call<ModelsView>("models_view"),
  setModelPath: (setting: ModelSetting, path: string) => call<ModelsView>("set_model_path", { setting, path }),
  useModel: (id: string) => call<ModelsView>("use_model", { id }),
  pickModelFile: (setting: ModelSetting) => call<string | null>("pick_model_file", { setting }),
  downloadModel: (id: string) => call<void>("download_model", { id }),
  cancelDownload: (id: string) => call<void>("cancel_download", { id }),
  pickRecording: () => call<string | null>("pick_recording"),
  importRecording: (path: string, title: string | null = null, labels: string[] = []) => call<MeetingMeta>("import_recording", { path, title, labels }),
  setAudioPolicy: (audio: AudioConfig) => call<StorageView>("set_audio_policy", { audio }),
  /** Native folder picker (the export dialog, spec 023; the screenshots folder, spec 027). */
  pickFolder: (start: string | null, title: string | null = null) => call<string | null>("pick_folder", { start, title }),
  /** Meeting export (spec 023). */
  exportPlan: (id: string, options: ExportOptions) => call<ExportPlan>("export_plan", { id, options }),
  exportMeeting: (id: string, options: ExportOptions) => call<void>("export_meeting", { id, options }),
  cancelExport: () => call<void>("cancel_export"),
  openExportFolder: (path: string) => call<void>("open_export_folder", { path }),
  /** Meeting screenshots (spec 027): the list re-scans the folder first. */
  meetingScreenshots: (id: string) => call<ShotView>("meeting_screenshots", { id }),
  /** One picture's choice, against the revision last loaded (D14): "stale: …" when it changed. */
  setScreenshotChoice: (id: string, item: number, choice: ShotChoice | null, revision: number) => call<ShotView>("set_screenshot_choice", { id, item, choice, revision }),
  /** Done (D7 A2): the review draft in one write. */
  applyScreenshotReview: (id: string, revision: number, drafts: { item: number; sha256: string; choice: ShotChoice | null }[]) => call<ShotView>("apply_screenshot_review", { id, revision, drafts }),
  screenshotSettings: () => call<ShotSettings>("screenshot_settings"),
  setScreenshotSettings: (enabled: boolean, dir: string) => call<ShotSettings>("set_screenshot_settings", { enabled, dir }),
  activeSession: () => call<MeetingMeta | null>("active_session"),
  start: (title: string, attendees: string[] = [], labels: string[] = [], calendarUid: string | null = null) =>
    call<MeetingMeta>("start_session", { title, attendees, labels, calendarUid }),
  knownLabels: () => call<LabelCount[]>("known_labels"),
  setMeetingLabels: (id: string, labels: string[]) => call<MeetingMeta>("set_meeting_labels", { id, labels }),
  summarize: () => call<void>("summarize_now"),
  stop: (summarize: boolean) => call<void>("stop_session", { summarize }),
  stopAndQuit: (meetingId: string) => call<void>("stop_and_quit", { meetingId }),
  discard: () => call<void>("discard_session"),
  pause: () => call<void>("pause_session"),
  resume: () => call<void>("resume_session"),
  calendars: () => call<CalendarSettings>("calendar_settings"),
  addCalendar: (input: string) => call<CalendarSource>("add_calendar", { input }),
  removeCalendar: (id: string) => call<void>("remove_calendar", { id }),
  setCalendarDefaultLabels: (id: string, labels: string[]) => call<CalendarSettings>("set_calendar_default_labels", { id, labels }),
  setCalendarOptions: (o: { onlyWithCallLink: boolean; notifyBefore: boolean; autoRecord: boolean }) =>
    call<CalendarSettings>("set_calendar_options", o),
  notify: (title: string, body: string) => call<void>("notify", { title, body }),
  upcoming: (force = false) => call<Upcoming>("upcoming_events", { force }),
};

export async function onSession(cb: (e: SessionEvent) => void): Promise<() => void> {
  if (!inTauri) return fake.onSession(cb);
  const { listen } = await import("@tauri-apps/api/event");
  return listen<SessionEvent>("session", (e) => cb(e.payload));
}

export async function onQuitRequested(cb: (q: QuitRequest) => void): Promise<() => void> {
  if (!inTauri) return fake.onQuitRequested(cb);
  const { listen } = await import("@tauri-apps/api/event");
  return listen<QuitRequest>("quit-requested", (e) => cb(e.payload));
}

/** Model download progress (spec 015). */
export async function onDownload(cb: (e: DownloadEvent) => void): Promise<() => void> {
  if (!inTauri) return fake.onDownload(cb);
  const { listen } = await import("@tauri-apps/api/event");
  return listen<DownloadEvent>("download", (e) => cb(e.payload));
}

/** Meeting export progress (spec 023). */
export async function onExport(cb: (e: ExportEvent) => void): Promise<() => void> {
  if (!inTauri) return fake.onExport(cb);
  const { listen } = await import("@tauri-apps/api/event");
  return listen<ExportEvent>("export", (e) => cb(e.payload));
}

/** Processing steps of every meeting (spec 028): after-call work, imports, re-runs. */
export async function onProcessing(cb: (e: ProcessingEvent) => void): Promise<() => void> {
  if (!inTauri) return fake.onProcessing(cb);
  const { listen } = await import("@tauri-apps/api/event");
  return listen<ProcessingEvent>("processing", (e) => cb(e.payload));
}
export const previewHooks = fake.previewHooks;
