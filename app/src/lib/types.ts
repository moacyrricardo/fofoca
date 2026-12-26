// Mirrors fofoca-core's serialized types.

export type Track = "you" | "call";
export type ModelState = "off" | "loading" | "ready" | "busy";

export interface Word { start: number; end: number; text: string; p: number }
export interface Segment { start: number; end: number; text: string; track: Track; words: Word[]; speaker?: string | null }
export interface SpeakerInfo { name?: string | null }
export interface Summary { kind: "partial" | "final"; at_s: number; text: string; model: string; gen_tokens_per_s: number }
export interface MeetingMeta { id: string; title: string; started_at: string; duration_s: number; ended_at?: string | null; finished: boolean; attendees?: string[]; labels?: string[]; calendar_uid?: string; pauses?: Pause[]; steps_done?: string[]; queued?: string[]; skipped?: string[]; processed?: boolean; keep_audio?: boolean | null; audio_deleted_at?: string | null; imported_from?: string | null; separate_mic?: boolean }
export interface Pause { at_s: number; from: string; to: string | null }
export interface Meeting { meta: MeetingMeta; segments: Segment[]; summaries: Summary[]; speakers?: Record<string, SpeakerInfo>; notes?: Notes | null }
/** Grounded notes (spec 005): every item cites transcript line start times (s). */
export interface NoteItem { text: string; refs: number[] }
export interface NoteAction { text: string; owner: string | null; due: string | null; refs: number[] }
export interface NoteFlag { section: string; text: string; reason: string; refs: number[] }
export interface Notes { summary: NoteItem[]; decisions: NoteItem[]; action_items: NoteAction[]; flagged: NoteFlag[]; model: string; gen_tokens_per_s: number }

export interface Status {
  elapsed_s: number; backlog_s: number; mic_level: number; call_level: number; asr: ModelState; llm: ModelState; paused?: boolean;
}

export type SessionEvent =
  | { type: "started"; meeting: MeetingMeta }
  | ({ type: "status" } & Status)
  | { type: "segment"; segment: Segment }
  | { type: "paused"; at_s: number }
  | { type: "resumed"; at_s: number }
  | { type: "stopping" }
  | { type: "step"; step: "transcribing" | "tracks" | "speakers" | "summarizing" | "saving" }
  | { type: "summary"; summary: Summary }
  | { type: "finished"; meeting: MeetingMeta }
  | { type: "discarded"; meeting_id: string }
  | { type: "notice"; message: string }
  | { type: "error"; message: string };

export interface CalendarEvent {
  uid: string; title: string; start: string; end: string; all_day: boolean;
  call_link: string | null; attendees: string[]; calendar: string; labels: string[];
}
export interface LabelCount { label: string; count: number }
export interface CalendarSource { id: string; kind: "link" | "file"; label: string; location: string; default_labels?: string[] }
export interface CalendarSettings { sources: CalendarSource[]; only_with_call_link: boolean; notify_before: boolean; auto_record: boolean }
export interface Upcoming { events: CalendarEvent[]; errors: string[] }

/** Processing steps of a meeting (spec 028, D3), and their states. */
export type StepId = "convert" | "screenshots" | "track_call" | "track_you" | "merge" | "diarize" | "speakers" | "notes" | "retention";
export type StepState = "waiting" | "running" | "done" | "skipped" | "failed";
export interface StepView { id: StepId; state: StepState; progress: number; resource: "gpu" | "cpu" | "disk"; message?: string | null }
/** Emitted on every state change of a meeting's steps (spec 028, D10). */
export interface ProcessingEvent { meeting_id: string; steps: StepView[]; error?: string | null }
/** The quit dialog's question: the recording, if one runs, and meetings still being processed. */
export interface QuitRequest { meeting_id: string | null; processing: number }
export interface AudioConfig { keep: "always" | "after_processing" | "days"; keep_days: number }
export interface StorageView { audio: AudioConfig; audio_bytes: number; meetings_with_audio: number }

/** One action item with its meeting (spec 016); filtered by the meeting's labels. */
export interface TaskItem { meeting_id: string; meeting_title: string; started_at: string; labels: string[]; text: string; owner: string | null; due: string | null; refs: number[] }

/** Settings → Processing (spec 015). */
export type Device = "gpu" | "cpu";
export type Layout = "swap" | "gpu_transcript" | "gpu_summary" | "cpu" | "gpu_both";
export type Updates = "fast" | "balanced" | "light" | "custom";
export interface Workflow {
  live_transcript: boolean; live_summary: boolean; layout: Layout; live_device: Device; updates: Updates;
  summary_every_s: number; transcript_after: boolean; speakers_after: boolean; notes_after: boolean; notes_device: Device;
}
export interface Gpu { device: string; name: string; total_mib: number; free_mib: number }
export interface Footprint { mib: number; measured: boolean }
export interface WorkflowView {
  workflow: Workflow; gpu: Gpu | null; suggested: Layout; recording: boolean;
  whisper: { name: string; footprint: Footprint | null }; llm: { name: string; footprint: Footprint | null };
}
/** Settings → Models (spec 015). */
export type ModelSetting = "whisper" | "vad" | "llm" | "segmentation" | "embedding" | "whisper_server" | "llm_server";
export type ModelTask = "whisper" | "vad" | "llm" | "speakers";
export interface ModelEntry { id: string; name: string; note: string; bytes: number; present: boolean; downloading: boolean }
export interface TaskRow { task: ModelTask; paths: string[]; found: boolean; current: string | null; entries: ModelEntry[] }
export interface EngineRow { setting: ModelSetting; path: string; found: boolean }
export interface ModelsView { dir: string; tasks: TaskRow[]; engines: EngineRow[] }
export interface DownloadEvent { id: string; done: number; total: number; state: "running" | "done" | "failed" | "cancelled"; error?: string | null }

/** Meeting export (spec 023). */
export type TranscriptFormat = "markdown" | "srt" | "both";
export interface ExportOptions { transcript: TranscriptFormat | null; notes: boolean; tasks: boolean; audio: boolean; screenshots: boolean; zip: boolean; dest: string }
export type FilePart = "transcript_md" | "transcript_srt" | "notes" | "tasks" | "audio" | "screenshot";
export interface PlannedFile { part: FilePart; path: string; bytes: number }
export interface ExportParts { transcript_lines: number; notes: "checked" | "summary" | null; tasks: number; audio_tracks: number; audio_deleted_at: string | null; imported: boolean; screenshots_kept: number }
export interface ExportPlan { dest: string; dest_display: string; folder_name: string; folder: string; zip: string | null; files: PlannedFile[]; parts: ExportParts }
export interface ExportEvent {
  meeting_id: string; state: "running" | "done" | "failed" | "cancelled"; step: "writing" | "copying" | "zipping" | null;
  file: string; done: number; total: number; folder: string | null; zip: string | null; error: string | null;
  /** Kept screenshots left out because they changed since review (spec 027 D16). */
  skipped_screenshots: number;
  /** Why no screenshot was exported: ownership couldn't be established (spec 027 D13). */
  screenshots_unconfirmed: string | null;
}

/** Meeting screenshots (spec 027). */
export type ShotPlace = "before" | "during" | "after";
export type ShotSource = "name" | "png" | "created" | "modified";
export type ShotChoice = "keep" | "leave_out";
/** Auto-triage (phase 2); always null in phase 1. */
export interface ShotSuggestion { keep: boolean; reason: string; model: string; at: string }
export interface ShotItem { id: number; url: string; taken_at: string; at_s: number; place: ShotPlace; source: ShotSource; choice: ShotChoice | null; suggestion: ShotSuggestion | null; /** Replaced since first seen and not chosen again (D16): only the review grid shows it. */ replaced?: boolean; /** The listed bytes' sha256; empty when never fingerprinted (never shown as kept, D16). Draft edits carry it (D7). */ sha256: string }
/** How the scan went (D15): an incomplete one changed nothing. */
export type ShotScan = { state: "complete" } | { state: "incomplete"; reason: string } | { state: "off" };
export interface ShotView { revision: number; items: ShotItem[]; reviewed: boolean; pending: number; enabled: boolean; scan: ShotScan }
export interface ShotSettings { enabled: boolean; dir: string; default_dir: string; exists: boolean; count: number; newest: string | null }

export interface ConfigView {
  path: string;
  meetings_dir: string;
  /** Where the export dialog starts (spec 023), and whether that's the remembered folder. */
  export_dir: string;
  export_dir_remembered: boolean;
  whisper_model: string;
  llm_model: string;
  config: {
    language: string;
    chunk_seconds: number;
    workflow?: Workflow;
    min_chunk_seconds?: number;
    whisper: { server: string; model: string; device: number; threads: number; vad_model: string | null };
    llm: { server: string; model: string; device: string; context: number; threads: number };
  };
}
