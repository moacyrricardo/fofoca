// Scripted stand-in for the Rust backend, used only outside Tauri (browser preview).

import { normalizeLabels } from "./format";
import { TimeMap } from "./timemap";
import type { TrackTiming } from "./timemap";
import type { DownloadEvent, ExportEvent, ExportOptions, ExportPlan, ModelsView, PlannedFile, ProcessingEvent, QuitRequest, ShotChoice, ShotItem, ShotSettings, ShotView, StepId, StepView, Workflow, WorkflowView } from "./types";
import type { CalendarEvent, CalendarSettings, ConfigView, Meeting, MeetingMeta, Segment, SessionEvent } from "./types";

const LINES: [string, "you" | "call"][] = [
  ["Bom dia a todos. Conforme deliberado na reunião anterior, apresento o relatório consolidado referente ao terceiro trimestre de 2026.", "you"],
  ["Ressalto, entretanto, que os indicadores de desempenho permanecem aquém das expectativas estabelecidas pela diretoria.", "you"],
  ["Pois é, galera, vou ser sincero, o bagulho tá tenso. O cliente lá de Belo Horizonte deu um perdido na gente e sumiu do mapa.", "call"],
  ["Tipo assim, mandou mensagem no zap dizendo que ia fechar o contrato e depois deu ghost.", "call"],
  ["Fala sério, né? Que mancada.", "call"],
  ["Dito isso, cumpre salientar que o orçamento previsto era de 120 mil reais. Porém, executamos apenas 87.500.", "you"],
  ["A equipe do Rodrigo e da Fernanda fez o deploy da nova feature na sexta-feira, dia 15 de novembro.", "call"],
  ["E o feedback dos usuários foi bem positivo. Enfim, bora fazer acontecer.", "call"],
  ["Vou mandar o follow-up por e-mail ainda hoje, beleza? Se alguém tiver alguma dúvida, me dá um toque.", "you"],
];
const segs: Segment[] = LINES.map(([text, track], i) => ({ start: i * 8, end: i * 8 + 7, text, track, words: [] }));
// after speaker separation (spec 003): two voices on the call
const VOICES = ["s1", "s1", "s2", "s1", "s2", "s1"];
let callIdx = 0;
const separated: Segment[] = segs.map((s) => ({ ...s, speaker: s.track === "you" ? "you" : VOICES[callIdx++ % VOICES.length] }));
const FINAL = `**Resumo**
O relatório do 3º trimestre de 2026 mostra indicadores abaixo das metas da diretoria. O cliente de Belo Horizonte prometeu fechar o contrato e parou de responder. A nova feature foi publicada na sexta, 15 de novembro, com feedback positivo.

**Pontos principais**
- Indicadores abaixo das expectativas da diretoria.
- Cliente de Belo Horizonte sumiu após prometer fechar.
- Orçamento: R$ 87.500 executados de R$ 120 mil previstos.

**Próximos passos**
- Enviar o follow-up por e-mail hoje.`;

const meetings: Meeting[] = [
  { meta: { id: "2026-11-19-140200", title: "Relatório Q3 — revisão com a diretoria", started_at: "2026-11-19T14:02:00-03:00", duration_s: 1104, finished: true, labels: ["trabalho", "diretoria"], attendees: ["Rodrigo Lima", "Fernanda", "Ana"], steps_done: ["speakers"] }, speakers: { s1: { name: "Rodrigo Lima" }, s2: {} }, notes: {
    summary: [
      { text: "O relatório do 3º trimestre de 2026 mostra indicadores abaixo das expectativas da diretoria.", refs: [0, 8] },
      { text: "O cliente de Belo Horizonte prometeu fechar o contrato e sumiu.", refs: [16, 24] },
      { text: "Orçamento previsto de R$ 120 mil; executados R$ 87.500.", refs: [40] },
      { text: "A nova feature foi publicada na sexta, 15 de novembro, com feedback positivo.", refs: [48, 56] },
    ],
    decisions: [],
    action_items: [
      { text: "Enviar o follow-up por e-mail", owner: "Você", due: "2026-11-19", refs: [64] },
      { text: "Retomar o contato com o cliente de Belo Horizonte", owner: "Rodrigo Lima", due: "2026-11-27", refs: [16, 24] },
    ],
    flagged: [{ section: "summary", text: "A diferença no orçamento foi de R$ 26.250.", reason: "26250 isn't said in the cited lines", refs: [40] }],
    model: "Qwen3.5-2B-Q4_K_M", gen_tokens_per_s: 17.2,
  }, segments: separated, summaries: [{ kind: "final", at_s: 72, text: FINAL, model: "Qwen3.5-2B-Q4_K_M", gen_tokens_per_s: 17.2 }] },
  { meta: { id: "2026-11-18-103000", title: "1:1 Fernanda", started_at: "2026-11-18T10:30:00-03:00", duration_s: 1920, finished: true, labels: ["trabalho", "1:1"], calendar_uid: "1" }, segments: segs.slice(0, 3), summaries: [],
    notes: { summary: [], decisions: [], flagged: [], model: "Qwen3.5-2B-Q4_K_M", gen_tokens_per_s: 17.2, action_items: [
      { text: "Revisar os indicadores do trimestre antes da diretoria", owner: "Fernanda", due: "2026-11-21", refs: [8] },
      { text: "Marcar a conversa sobre o orçamento", owner: null, due: null, refs: [0] },
    ] } },
  // No checked notes, no summary, audio deleted: the export dialog's disabled parts (spec 023).
  { meta: { id: "2026-11-17-163000", title: "Conversa rápida 17/11", started_at: "2026-11-17T16:30:00-03:00", duration_s: 300, finished: true, labels: [], audio_deleted_at: "2026-11-18T09:00:00-03:00" }, segments: segs.slice(5, 8), summaries: [] },
];

const config: ConfigView = {
  path: "~/.config/fofoca/config.toml",
  meetings_dir: "~/.local/share/fofoca/meetings",
  export_dir: "/home/you/Documentos/fo-foca",
  export_dir_remembered: false,
  whisper_model: "ggml-large-v3-turbo-q5_0",
  llm_model: "Qwen3.5-2B-Q4_K_M",
  config: {
    language: "pt", chunk_seconds: 30, min_chunk_seconds: 8,
    workflow: { live_transcript: true, live_summary: true, layout: "swap", live_device: "gpu", updates: "balanced", summary_every_s: 300, transcript_after: true, speakers_after: true, notes_after: true, notes_device: "gpu" },
    whisper: { server: "~/.local/share/fofoca/bin/whisper/whisper-server", model: "~/.local/share/fofoca/models/ggml-large-v3-turbo-q5_0.bin", device: 0, threads: 4, vad_model: "~/.local/share/fofoca/models/ggml-silero-v5.1.2.bin" },
    llm: { server: "llama-server", model: "Qwen3.5-2B-Q4_K_M.gguf", device: "Vulkan1", context: 32768, threads: 4 },
  },
};

const at = (h: number, m = 0) => { const d = new Date(); d.setHours(h, m, 0, 0); return d.toISOString(); };
const events: CalendarEvent[] = [
  { uid: "1", title: "Sync semanal — produto", start: at(new Date().getHours() + 1), end: at(new Date().getHours() + 1, 30), all_day: false, call_link: "https://meet.google.com/abc-defg-hij", attendees: ["Rodrigo Lima", "Fernanda", "Ana"], calendar: "Trabalho", labels: ["trabalho"] },
  { uid: "2", title: "Kickoff cliente BH", start: at(new Date().getHours() + 3), end: at(new Date().getHours() + 4), all_day: false, call_link: "https://zoom.us/j/123", attendees: ["Ana"], calendar: "Trabalho", labels: ["trabalho"] },
];
let calSettings: CalendarSettings = { sources: [{ id: "cal-1", kind: "link", label: "Trabalho", location: "calendar.google.com", default_labels: ["trabalho"] }], only_with_call_link: true, notify_before: true, auto_record: false };

let audio: { keep: "always" | "after_processing" | "days"; keep_days: number } = { keep: "days", keep_days: 7 };
let listener: ((e: SessionEvent) => void) | null = null;
let timers: number[] = [];
let live: MeetingMeta | null = null;
const emit = (e: SessionEvent) => listener?.(e);

/** Meetings held by a speakers run: mirrors `Scheduler::hold` (spec 025). A meeting being
 * processed is refused too (see `work` below). */
const busy = new Set<string>();
export const BUSY = "this meeting is already being processed — try again when it finishes";
// ---- Spec 028: a small stand-in for the scheduler. Each meeting's step graph; one model on the
// GPU at a time, one heavy CPU step at a time, nothing GPU or heavy-CPU while a recording runs.
type FakeStep = StepView & { left: number };
const work = new Map<string, FakeStep[]>();
const procListeners: ((e: ProcessingEvent) => void)[] = [];
export function onProcessing(cb: (e: ProcessingEvent) => void): () => void {
  procListeners.push(cb);
  return () => procListeners.splice(procListeners.indexOf(cb), 1);
}
const NEEDS: Record<StepId, StepId[]> = {
  convert: [], screenshots: [], track_call: ["convert"], track_you: ["convert"], diarize: ["convert"], merge: ["convert", "track_call", "track_you"],
  speakers: ["convert", "track_call", "track_you", "merge", "diarize"], notes: ["convert", "track_call", "track_you", "merge", "diarize", "speakers"],
  retention: ["convert", "screenshots", "track_call", "track_you", "merge", "diarize", "speakers", "notes"],
};
/** Ticks (400 ms) each step takes in the preview. */
const TICKS: Record<StepId, number> = { convert: 4, screenshots: 1, track_call: 12, track_you: 8, merge: 1, diarize: 10, speakers: 1, notes: 10, retention: 1 };
let failNotes = false;
const ORDER: StepId[] = ["convert", "screenshots", "track_call", "track_you", "merge", "diarize", "speakers", "notes", "retention"];
function resourceOf(id: StepId): StepView["resource"] {
  const w = config.config.workflow!;
  if (id === "track_call" || id === "track_you") return w.layout === "cpu" || w.layout === "gpu_summary" ? "cpu" : "gpu";
  if (id === "notes") return w.notes_device;
  if (id === "retention" || id === "screenshots") return "disk";
  return "cpu";
}
const heavy = (s: FakeStep) => s.resource === "cpu" && !["merge", "speakers"].includes(s.id);
function graph(kind: "after" | "import" | "rerun", summarize = true): StepId[] {
  const w = config.config.workflow!;
  const ids: StepId[] = [];
  if (kind === "import") ids.push("convert");
  // Spec 027's stop scan, after a recording with screenshots on.
  if (kind === "after" && shotSettings.enabled) ids.push("screenshots");
  if (kind !== "after" || !w.live_transcript || w.transcript_after) ids.push("track_call", ...(kind === "import" ? [] : ["track_you" as const]), "merge");
  if (w.speakers_after) ids.push("diarize", "speakers");
  if (w.notes_after && summarize) ids.push("notes");
  ids.push("retention");
  return ids;
}
function view(id: string): ProcessingEvent {
  const steps = work.get(id)!.map(({ left: _, ...s }) => ({ ...s }));
  return { meeting_id: id, steps, error: steps.find((s) => s.state === "failed")?.message ?? null };
}
const emitProc = (id: string) => { const e = view(id); procListeners.forEach((l) => l(e)); };
function queueFake(id: string, ids: StepId[]) {
  if (work.has(id)) throw new Error("processing already queued for this meeting");
  work.set(id, ids.map((sid) => ({ id: sid, state: "waiting", progress: 0, resource: resourceOf(sid), left: TICKS[sid] })));
  emitProc(id);
  ensureTicker();
}
let ticker: number | undefined;
function ensureTicker() {
  if (ticker === undefined) ticker = window.setInterval(tickFake, 400);
}
function tickFake() {
  const all = [...work.values()].flat();
  for (const [id, steps] of work) {
    let changed = false;
    for (const s of steps) {
      if (s.state !== "running") continue;
      s.left -= 1;
      s.progress = Math.min(1, 1 - s.left / TICKS[s.id]);
      changed = true;
      if (s.left > 0) continue;
      if (s.id === "notes" && failNotes) {
        failNotes = false;
        s.state = "failed"; s.message = "llama-server did not start — see the log";
      } else s.state = "done";
    }
    for (const s of steps) {
      if (s.state !== "waiting") continue;
      if (!NEEDS[s.id].every((n) => !steps.some((x) => x.id === n && x.state !== "done" && x.state !== "skipped"))) continue;
      if (s.resource === "gpu" && (live || all.some((x) => x.state === "running" && x.resource === "gpu"))) continue;
      if (heavy(s) && (live || all.some((x) => x.state === "running" && heavy(x)))) continue;
      s.state = "running"; s.progress = 0; s.left = TICKS[s.id];
      changed = true;
    }
    if (changed) emitProc(id);
    if (steps.every((s) => s.state === "done" || s.state === "skipped")) {
      work.delete(id);
      const m = meetings.find((x) => x.meta.id === id);
      if (m) {
        m.meta = { ...m.meta, finished: true, processed: true, queued: [], steps_done: steps.map((s) => s.id), duration_s: m.meta.duration_s || 1920 };
        if (!m.segments.length || steps.some((s) => s.id === "speakers")) m.segments = m.meta.imported_from ? separated.filter((s) => s.track === "call") : separated;
        m.speakers = { s1: {}, s2: {} };
        if (steps.some((s) => s.id === "notes")) m.summaries = [{ kind: "final", at_s: 72, text: FINAL, model: "Qwen3.5-2B-Q4_K_M", gen_tokens_per_s: 17.2 }];
      }
    }
  }
}
/** D5 in the preview: a recording start puts the GPU and heavy-CPU steps back in their queue. */
function preempt() {
  for (const [id, steps] of work) {
    let changed = false;
    for (const s of steps) if (s.state === "running" && (s.resource === "gpu" || heavy(s))) { s.state = "waiting"; s.progress = 0; changed = true; }
    if (changed) emitProc(id);
  }
}
let quitListener: ((q: QuitRequest) => void) | null = null;
export function onQuitRequested(cb: (q: QuitRequest) => void): () => void {
  quitListener = cb;
  return () => (quitListener = null);
}
/** Browser preview only: make the next notes step fail (#failed), ask to quit (#quit). */
export const previewHooks = {
  failNextNotes: () => { failNotes = true; },
  quit: () => quitListener?.({ meeting_id: live?.id ?? null, processing: work.size }),
};

export function onSession(cb: (e: SessionEvent) => void): () => void {
  listener = cb;
  return () => (listener = null);
}

export async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  switch (cmd) {
    case "list_tasks": return meetings.flatMap((m) => (m.notes?.action_items ?? []).map((t) => ({ meeting_id: m.meta.id, meeting_title: m.meta.title, started_at: m.meta.started_at, labels: m.meta.labels ?? [], ...t }))) as T;
    case "get_config": return structuredClone(config) as T;
    case "workflow_view": case "probe_hardware": return workflowView() as T;
    case "set_workflow": config.config.workflow = args?.workflow as Workflow; return workflowView() as T;
    case "models_view": return structuredClone(models) as T;
    case "use_model": {
      const row = models.tasks.find((t) => t.entries.some((e) => e.id === args?.id))!;
      row.current = args?.id as string; row.found = true;
      if (row.task === "llm") config.llm_model = row.entries.find((e) => e.id === args?.id)!.name;
      return structuredClone(models) as T;
    }
    case "pick_model_file": return "/home/you/Downloads/gemma-3-1b-it-Q4_K_M.gguf" as T;
    case "set_model_path": {
      const row = models.tasks.find((t) => t.task === (args?.setting === "segmentation" || args?.setting === "embedding" ? "speakers" : args?.setting));
      if (row) { row.paths = [args?.path as string]; row.current = null; row.found = true; }
      const eng = models.engines.find((e) => e.setting === args?.setting);
      if (eng) { eng.path = args?.path as string; eng.found = true; }
      return structuredClone(models) as T;
    }
    case "download_model": fakeDownload(args?.id as string); return undefined as T;
    case "cancel_download": cancelled.add(args?.id as string); return undefined as T;
    case "calendar_settings": return calSettings as T;
    case "upcoming_events":
      return { events: events.map((e) => ({ ...e, labels: normalizeLabels([...e.labels, ...(meetings.find((m) => m.meta.calendar_uid === e.uid)?.meta.labels ?? [])]) })), errors: [] } as T;
    case "set_calendar_options": calSettings = { ...calSettings, only_with_call_link: Boolean(args?.onlyWithCallLink), notify_before: Boolean(args?.notifyBefore), auto_record: Boolean(args?.autoRecord) }; return calSettings as T;
    case "notify": console.log("notify", args); return undefined as T;
    case "remove_calendar": calSettings = { ...calSettings, sources: calSettings.sources.filter((s) => s.id !== args?.id) }; return undefined as T;
    case "add_calendar": {
      const src = { id: `cal-${Date.now()}`, kind: "link" as const, label: "Pessoal", location: "calendar.google.com", default_labels: ["pessoal"] };
      calSettings = { ...calSettings, sources: [...calSettings.sources, src] };
      return src as T;
    }
    case "rename_speaker": {
      const m = meetings.find((x) => x.meta.id === args?.id)!;
      const name = String(args?.name ?? "").trim();
      m.speakers = { ...m.speakers, [String(args?.speaker)]: { name: name || null } };
      return structuredClone(m) as T;
    }
    case "pick_recording": return "/home/you/Gravações/reuniao-cliente-bh.m4a" as T;
    case "retranscribe": {
      const m = meetings.find((x) => x.meta.id === args?.id);
      if (!m || m.meta.audio_deleted_at) throw new Error("The audio was deleted");
      if (live?.id === m.meta.id) throw new Error("This meeting is still recording");
      if (busy.has(m.meta.id)) throw new Error(BUSY);
      queueFake(m.meta.id, graph(m.meta.imported_from ? "import" : "rerun").filter((x) => x !== "convert"));
      return undefined as T;
    }
    case "retry_step": {
      const step = work.get(String(args?.id))?.find((s) => s.id === args?.step && s.state === "failed");
      if (!step) throw new Error("that step hasn't failed");
      step.state = "waiting"; step.message = null;
      emitProc(String(args?.id));
      return undefined as T;
    }
    case "processing_state": return [...work.keys()].map(view) as T;
    case "quit_now":
      if (live) throw new Error("a recording is running — stop it before quitting");
      console.log("quit"); return undefined as T;
    case "import_recording": {
      const id = `2026-11-20-0900${meetings.length}`;
      const meta: MeetingMeta = { id, title: String(args?.title ?? "") || "reuniao-cliente-bh", started_at: "2026-11-20T09:00:00-03:00", duration_s: 0, finished: true, imported_from: "reuniao-cliente-bh.m4a", labels: normalizeLabels((args?.labels as string[]) ?? []) };
      meetings.unshift({ meta, segments: [], summaries: [] });
      queueFake(id, graph("import"));
      return meta as T;
    }
    case "meeting_screenshots": return shotView(String(args?.id)) as T;
    case "set_screenshot_choice": {
      const l = checkedShots(String(args?.id), Number(args?.revision));
      const it = l.items.find((i) => i.id === Number(args?.item));
      if (!it) throw new Error(`no_such_picture: picture ${args?.item} isn't listed for this meeting any more`);
      it.choice = (args?.choice as ShotChoice | null) ?? null;
      if (it.choice) it.replaced = false; // a new choice covers the current bytes (D16)
      l.revision++;
      return shotView(String(args?.id)) as T;
    }
    case "apply_screenshot_review": {
      const l = checkedShots(String(args?.id), Number(args?.revision));
      const drafts = (args?.drafts as { item: number; sha256: string; choice: ShotChoice | null }[]) ?? [];
      const missing = drafts.find((d) => !l.items.some((i) => i.id === d.item));
      if (missing) throw new Error(`no_such_picture: picture ${missing.item} isn't listed for this meeting any more`);
      // D7: an edit made on other bytes than the picture holds now refuses the whole Done
      if (drafts.some((d) => l.items.find((i) => i.id === d.item)!.sha256 !== d.sha256)) throw new Error(`stale: the screenshots changed meanwhile (now revision ${l.revision}); reload and try again`);
      for (const d of drafts) l.items.find((i) => i.id === d.item)!.choice = d.choice;
      l.items.forEach((i) => { i.choice ??= i.suggestion && !i.suggestion.keep ? "leave_out" : "keep"; i.replaced = false; });
      l.reviewed_at = new Date().toISOString();
      l.revision++;
      return shotView(String(args?.id)) as T;
    }
    case "screenshot_settings": return { ...shotSettings } as T;
    case "set_screenshot_settings": {
      const dir = String(args?.dir ?? "").replace(/^\/home\/you/, "~") || shotSettings.default_dir;
      const other = dir !== shotSettings.default_dir;
      shotSettings = { ...shotSettings, enabled: Boolean(args?.enabled), dir, exists: true, count: other ? 48 : 128, newest: other ? "2026-12-08T11:20:00-03:00" : at(14, 42) };
      return { ...shotSettings } as T;
    }
    case "pick_folder": return (args?.title === "Screenshots folder" ? "/home/you/Pictures" : "/home/you/Desktop") as T;
    case "export_plan": return fakePlan(String(args?.id), args?.options as ExportOptions) as T;
    case "export_meeting": fakeExport(String(args?.id), args?.options as ExportOptions); return undefined as T;
    case "cancel_export": if (exporting) exporting.cancelled = true; return undefined as T;
    case "open_export_folder": console.log("open", args?.path); return undefined as T;
    case "storage": return { audio: audio, audio_bytes: 412_000_000, meetings_with_audio: 3 } as T;
    case "set_audio_policy": audio = args?.audio as typeof audio; return { audio, audio_bytes: audio.keep === "always" ? 412_000_000 : 120_000_000, meetings_with_audio: audio.keep === "always" ? 3 : 1 } as T;
    case "set_keep_audio": {
      const m = meetings.find((x) => x.meta.id === args?.id)!;
      m.meta = { ...m.meta, keep_audio: args?.keep ? true : null };
      return structuredClone(m) as T;
    }
    case "delete_audio": {
      const m = meetings.find((x) => x.meta.id === args?.id)!;
      m.meta = { ...m.meta, audio_deleted_at: new Date().toISOString() };
      return structuredClone(m) as T;
    }
    case "write_notes": {
      const m = meetings.find((x) => x.meta.id === args?.id)!;
      return new Promise((r) => setTimeout(() => r(structuredClone(m) as T), 1200));
    }
    case "separate_speakers": {
      const m = meetings.find((x) => x.meta.id === args?.id)!;
      if (busy.has(m.meta.id) || work.has(m.meta.id)) throw new Error(BUSY);
      // Mirrors pipeline::set_separate_mic (spec 025): on needs the mic audio; off needs none.
      if (args?.separateMic === true && (m.meta.imported_from || m.meta.audio_deleted_at)) {
        throw new Error(`Can't separate the voices on the mic: ${m.meta.imported_from ? "an imported recording has no mic track" : "the mic audio is no longer stored"}.`);
      }
      if (typeof args?.separateMic === "boolean") m.meta = { ...m.meta, separate_mic: args.separateMic };
      if (m.meta.audio_deleted_at) {
        if (args?.separateMic !== false) throw new Error("Speaker separation skipped: the call audio is no longer stored.");
        dropMicVoices(m);
        return structuredClone(m) as T;
      }
      busy.add(m.meta.id);
      fakeSeparate(m);
      return new Promise((r) => setTimeout(() => { busy.delete(m.meta.id); r(structuredClone(m) as T); }, 900));
    }
    case "list_meetings": return meetings.map((m) => m.meta).filter((m) => !args?.label || m.labels?.includes(String(args.label))) as T;
    case "known_labels": {
      const counts = new Map<string, number>();
      meetings.forEach((m) => m.meta.labels?.forEach((l) => counts.set(l, (counts.get(l) ?? 0) + 1)));
      return [...counts].map(([label, count]) => ({ label, count })).sort((a, b) => b.count - a.count || a.label.localeCompare(b.label)) as T;
    }
    case "set_meeting_labels": {
      const m = meetings.find((x) => x.meta.id === args?.id);
      if (!m) throw new Error("meeting not found");
      m.meta = { ...m.meta, labels: normalizeLabels(args?.labels as string[]) };
      return m.meta as T;
    }
    case "set_calendar_default_labels":
      calSettings = { ...calSettings, sources: calSettings.sources.map((s) => (s.id === args?.id ? { ...s, default_labels: normalizeLabels(args?.labels as string[]) } : s)) };
      return calSettings as T;
    case "get_meeting": return (meetings.find((m) => m.meta.id === args?.id) ?? meetings[0]) as T;
    case "active_session": return live as T;
    case "start_session": {
      const uid = args?.calendarUid as string | null;
      const series = uid ? meetings.find((m) => m.meta.calendar_uid === uid)?.meta.labels ?? [] : [];
      return startFake(String(args?.title ?? ""), normalizeLabels([...((args?.labels as string[]) ?? []), ...series])) as T;
    }
    case "summarize_now":
      emit(status(0, "off", "loading"));
      timers.push(window.setTimeout(() => emit(status(3, "off", "busy")), 1200));
      timers.push(window.setTimeout(() => {
        emit({ type: "summary", summary: { kind: "partial", at_s: 30, text: "- Q3 abaixo das metas da diretoria.\n- Cliente de BH sumiu depois de prometer fechar.", model: "Qwen3.5-2B-Q4_K_M", gen_tokens_per_s: 17.3 } });
        emit(status(0, "ready", "off"));
      }, 3600));
      return undefined as T;
    case "pause_session":
      if (pausedAt === null) {
        pausedAt = Date.now();
        queueMicrotask(() => emit({ type: "paused", at_s: (pausedAt! - t0) / 1000 })); // meeting time includes pauses (spec 021)
      }
      return undefined as T;
    case "resume_session":
      if (pausedAt !== null) {
        pausedTotal += Date.now() - pausedAt;
        pausedAt = null;
        queueMicrotask(() => emit({ type: "resumed", at_s: (Date.now() - t0) / 1000 }));
      }
      return undefined as T;
    case "discard_session":
      timers.forEach(clearTimeout); timers = [];
      queueMicrotask(() => emit({ type: "discarded", meeting_id: live?.id ?? "" }));
      live = null;
      return undefined as T;
    case "stop_and_quit":
    case "stop_session":
      emit({ type: "stopping" });
      timers.forEach(clearTimeout); timers = [];
      emit({ type: "step", step: "transcribing" });
      // Spec 028: the live transcript is finished and the meeting saved; the rest is the scheduler's.
      timers.push(window.setTimeout(() => {
        const m: MeetingMeta = { ...live!, finished: true, duration_s: 72, queued: graph("after", args?.summarize !== false) };
        live = null;
        meetings.unshift({ meta: m, segments: segs, summaries: [] });
        emit({ type: "finished", meeting: m });
        queueFake(m.id, m.queued as StepId[]);
      }, 900));
      return undefined as T;
  }
  throw new Error(`fake backend: unknown command ${cmd}`);
}

let t0 = 0;
let pausedAt: number | null = null;
let pausedTotal = 0;
function status(backlog: number, asr: "off" | "ready" | "busy" | "loading", llm: "off" | "loading" | "busy"): SessionEvent {
  const now = Date.now();
  const elapsed = (now - t0 - pausedTotal - (pausedAt ? now - pausedAt : 0)) / 1000;
  return { type: "status", elapsed_s: elapsed, backlog_s: backlog, mic_level: Math.random() * 0.05, call_level: Math.random() * 0.04, asr, llm, paused: pausedAt !== null };
}

let recordings = 0;
function startFake(title: string, labels: string[]): MeetingMeta {
  if (live) throw new Error("a recording is already running");
  t0 = Date.now();
  pausedAt = null;
  pausedTotal = 0;
  live = { id: `fake-live-${++recordings}`, title: title || "Sync semanal — produto", started_at: new Date().toISOString(), duration_s: 0, finished: false, labels };
  const meta = live;
  preempt();
  queueMicrotask(() => emit({ type: "started", meeting: meta }));
  timers.push(window.setInterval(() => emit(status(0, "ready", "off")), 250));
  if (config.config.workflow?.live_transcript !== false) segs.forEach((s, i) => timers.push(window.setTimeout(() => emit({ type: "segment", segment: s }), 1500 + i * 1700)));
  return meta;
}

// Replay (spec 014): short generated tracks so the browser preview plays real sound — a hum with
// syllable-like bursts wherever that track speaks (mic: one low voice; call: a pitch per voice).
const audioCache = new Map<string, string>();
/** Seconds of fake audio for a meeting's lines. */
const fakeSecs = (segments: Segment[]) => Math.ceil(Math.max(0, ...segments.map((s) => s.end))) + 2;

/** Spec 021: the fake's timing.json — the mic starts 80 ms late and drops a 1 s block at 20 s, so
 *  the preview exercises the map; the call starts at 0. Anchors are `[meeting s, samples]`. */
export function fakeTiming(secs: number): TrackTiming {
  const r = 16000;
  return {
    call: [[0, 0], [secs, secs * r]],
    mic: [[0.08, 0], [20, Math.round(19.92 * r)], [21, Math.round(19.92 * r)], [secs, Math.round((secs - 1.08) * r)]],
  };
}

/** A WAV with a tone over each picked line; `map` places meeting time in the file (spec 021). */
function tone(segments: Segment[], pick: (s: Segment) => number | null, map = new TimeMap(null)): string {
  const rate = 8000, secs = fakeSecs(segments);
  const n = rate * secs, buf = new ArrayBuffer(44 + n * 2), v = new DataView(buf);
  const str = (o: number, t: string) => [...t].forEach((c, i) => v.setUint8(o + i, c.charCodeAt(0)));
  str(0, "RIFF"); v.setUint32(4, 36 + n * 2, true); str(8, "WAVE"); str(12, "fmt ");
  v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true); v.setUint32(24, rate, true);
  v.setUint32(28, rate * 2, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true); str(36, "data"); v.setUint32(40, n * 2, true);
  for (const s of segments) {
    const f = pick(s);
    if (f === null) continue;
    for (let k = Math.floor(s.start * rate); k < Math.floor(s.end * rate); k++) {
      const t = k / rate, file = map.toFile(t);
      const i = file === null ? -1 : Math.round(file * rate);
      if (i < 0 || i >= n) continue; // in the mic's dropped block: lost
      const syllable = Math.max(0, Math.sin(Math.PI * 4 * (t - s.start)));
      v.setInt16(44 + i * 2, Math.round(5000 * syllable * Math.sin(2 * Math.PI * f * t)), true);
    }
  }
  return URL.createObjectURL(new Blob([buf], { type: "audio/wav" }));
}

/** Spec 025: with the mic separated, the You lines alternate between two room voices (m1, m2);
 *  off, they are You again. Names are kept by key; voices no longer present lose theirs. */
function fakeSeparate(m: Meeting) {
  let micIdx = 0;
  m.segments = m.segments.map((s) => (s.track === "you" ? { ...s, speaker: m.meta.separate_mic ? `m${(micIdx++ % 2) + 1}` : "you" } : s));
  const keys = [...new Set(m.segments.map((s) => s.speaker).filter((k): k is string => !!k && k !== "you"))];
  m.speakers = Object.fromEntries(keys.map((k) => [k, m.speakers?.[k] ?? {}]));
  m.meta = { ...m.meta, steps_done: [...new Set([...(m.meta.steps_done ?? []), "speakers"])] };
}

/** Mic lines back to You, mic voices and their names dropped (pipeline::drop_mic_voices). */
function dropMicVoices(m: Meeting) {
  m.segments = m.segments.map((s) => (s.speaker?.startsWith("m") ? { ...s, speaker: "you" } : s));
  m.speakers = Object.fromEntries(Object.entries(m.speakers ?? {}).filter(([k]) => !k.startsWith("m")));
}

export function audioTracks(id: string): { mic: string | null; call: string | null; timing: TrackTiming | null } {
  const m = meetings.find((x) => x.meta.id === id);
  if (!m || m.meta.audio_deleted_at || !m.meta.finished || !m.segments.length) return { mic: null, call: null, timing: null };
  // imports have no timing.json (identity); recordings carry one
  const timing = m.meta.imported_from ? null : fakeTiming(fakeSecs(m.segments));
  const key = (t: string) => `${id}:${t}`;
  const voice = (s: Segment) => (s.speaker && s.speaker !== "you" ? 260 + 90 * (parseInt(s.speaker.slice(1), 10) || 1) : 330);
  if (!audioCache.has(key("call"))) audioCache.set(key("call"), tone(m.segments, (s) => (s.track === "call" ? voice(s) : null)));
  if (!m.meta.imported_from && !audioCache.has(key("mic"))) audioCache.set(key("mic"), tone(m.segments, (s) => (s.track === "you" ? 196 : null), new TimeMap(timing?.mic)));
  return { mic: m.meta.imported_from ? null : audioCache.get(key("mic"))!, call: audioCache.get(key("call"))!, timing };
}

// Settings → Processing / Models (spec 015)
function workflowView(): WorkflowView {
  return {
    workflow: structuredClone(config.config.workflow!), gpu: { device: "Vulkan1", name: "NVIDIA GeForce MX230", total_mib: 2294, free_mib: 2234 },
    suggested: "swap", recording: !!live,
    whisper: { name: config.whisper_model, footprint: { mib: 824, measured: true } },
    llm: { name: config.llm_model, footprint: { mib: 1414, measured: true } },
  };
}
const M = "~/.local/share/fofoca/models/";
const models: ModelsView = {
  dir: M,
  tasks: [
    { task: "whisper", paths: [M + "ggml-large-v3-turbo-q5_0.bin"], found: true, current: "whisper-turbo", entries: [
      { id: "whisper-turbo", name: "Whisper large-v3-turbo · q5_0", note: "best for pt-BR (~2 % errors on the test recording)", bytes: 574041195, present: true, downloading: false },
      { id: "whisper-small", name: "Whisper small · q5_1", note: "~3× faster, ~5× more errors in pt-BR", bytes: 190085487, present: false, downloading: false }] },
    { task: "llm", paths: ["~/models/Qwen3.5-2B-Q4_K_M.gguf"], found: true, current: "qwen3.5-2b", entries: [
      { id: "qwen3.5-2b", name: "Qwen3.5-2B · Q4_K_M", note: "~17 tokens/s on a 2 GB GPU", bytes: 1280835840, present: true, downloading: false },
      { id: "qwen3-1.7b", name: "Qwen3-1.7B · Q4_K_M", note: "a bit faster, fits less context", bytes: 1107409472, present: false, downloading: false }] },
    { task: "speakers", paths: [M + "segmentation-3.0.onnx", M + "wespeaker_en_voxceleb_CAM++.onnx"], found: false, current: "pyannote", entries: [
      { id: "pyannote", name: "segmentation-3.0 + WeSpeaker CAM++", note: "runs on the CPU", bytes: 35276520, present: false, downloading: false }] },
    { task: "vad", paths: [M + "ggml-silero-v5.1.2.bin"], found: true, current: "silero-vad", entries: [
      { id: "silero-vad", name: "Silero VAD v5.1.2", note: "skips silence: no invented lines, faster chunks", bytes: 885098, present: true, downloading: false }] },
  ],
  engines: [
    { setting: "whisper_server", path: "~/.local/share/fofoca/bin/whisper/whisper-server", found: true },
    { setting: "llm_server", path: "~/llama.cpp/build/bin/llama-server", found: true },
  ],
};
const downloadListeners: ((e: DownloadEvent) => void)[] = [];
const cancelled = new Set<string>();
export async function onDownload(cb: (e: DownloadEvent) => void): Promise<() => void> {
  downloadListeners.push(cb);
  return () => downloadListeners.splice(downloadListeners.indexOf(cb), 1);
}
function fakeDownload(id: string) {
  const row = models.tasks.find((t) => t.entries.some((e) => e.id === id))!;
  const entry = row.entries.find((e) => e.id === id)!;
  entry.downloading = true;
  cancelled.delete(id);
  let done = 0;
  const t = setInterval(() => {
    const emit = (e: DownloadEvent) => downloadListeners.forEach((l) => l(e));
    if (cancelled.has(id)) { clearInterval(t); entry.downloading = false; emit({ id, done: 0, total: entry.bytes, state: "cancelled" }); return; }
    done = Math.min(entry.bytes, done + entry.bytes / 12);
    if (done >= entry.bytes) {
      clearInterval(t); entry.downloading = false; entry.present = true; row.current = id; row.found = true;
      emit({ id, done, total: entry.bytes, state: "done" });
    } else emit({ id, done, total: entry.bytes, state: "running" });
  }, 250);
}

// Meeting screenshots (spec 027): generated pictures (shapes, never real screenshots), one
// meeting waiting for review, one reviewed (one picture left out), one with none.
function svg(inner: string, bg = "#e9eef2"): string {
  return "data:image/svg+xml;utf8," + encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 320 200"><rect width="320" height="200" fill="${bg}"/>${inner}</svg>`);
}
const PICS = {
  bars: () => {
    let s = '<rect x="20" y="18" width="150" height="12" rx="3" fill="#3d5a73"/><rect x="20" y="36" width="90" height="7" rx="3" fill="#9fb3c3"/>';
    [60, 95, 72, 120, 140, 105].forEach((h, i) => { s += `<rect x="${40 + i * 42}" y="${180 - h}" width="26" height="${h}" rx="3" fill="${i === 4 ? "#fd8f6e" : "#64bfc4"}"/>`; });
    return svg(s + '<rect x="30" y="180" width="270" height="2" fill="#9fb3c3"/>');
  },
  grid: () => {
    let s = '<rect x="0" y="0" width="320" height="22" fill="#cfd9e1"/>';
    for (let r = 0; r < 9; r++) for (let c = 0; c < 6; c++) s += `<rect x="${8 + c * 52}" y="${30 + r * 18}" width="${c === 0 ? 46 : 40}" height="8" rx="2" fill="${r === 3 && c > 2 ? "#f3c56b" : "#a8b8c6"}"/>`;
    return svg(s);
  },
  board: () => {
    let s = "";
    ["#64bfc4", "#f6a27f", "#7fd69a"].forEach((col, i) => {
      s += `<rect x="${14 + i * 102}" y="14" width="94" height="172" rx="8" fill="#d6dee5"/><rect x="${22 + i * 102}" y="22" width="60" height="8" rx="3" fill="#56708a"/>`;
      for (let k = 0; k < 3 - (i % 2); k++) s += `<rect x="${22 + i * 102}" y="${40 + k * 44}" width="78" height="36" rx="5" fill="#fff"/><rect x="${28 + i * 102}" y="${48 + k * 44}" width="44" height="6" rx="3" fill="${col}"/>`;
    });
    return svg(s);
  },
  diagram: () => svg('<rect x="24" y="70" width="70" height="44" rx="8" fill="#64bfc4"/><rect x="126" y="30" width="70" height="44" rx="8" fill="#9fb3c3"/><rect x="126" y="112" width="70" height="44" rx="8" fill="#9fb3c3"/><rect x="228" y="70" width="70" height="44" rx="8" fill="#fd8f6e"/><path d="M94 92 L126 52 M94 92 L126 134 M196 52 L228 92 M196 134 L228 92" stroke="#3d5a73" stroke-width="3" fill="none"/>'),
  chat: () => {
    let s = '<rect x="0" y="0" width="86" height="200" fill="#cfd9e1"/>';
    for (let i = 0; i < 5; i++) s += `<circle cx="22" cy="${24 + i * 36}" r="11" fill="#9fb3c3"/><rect x="40" y="${18 + i * 36}" width="36" height="6" rx="3" fill="#7e9cab"/>`;
    [[110, 24, 120, "#fff"], [170, 62, 130, "#bfe6e8"], [110, 100, 90, "#fff"], [150, 138, 150, "#bfe6e8"]].forEach((b) => { s += `<rect x="${b[0]}" y="${b[1]}" width="${b[2]}" height="28" rx="12" fill="${b[3]}"/>`; });
    return svg(s);
  },
  slide: () => svg('<rect x="0" y="0" width="320" height="200" fill="#1d3b55"/><rect x="28" y="40" width="200" height="16" rx="4" fill="#eaf3f6"/><rect x="28" y="66" width="140" height="9" rx="4" fill="#a9c4d0"/><circle cx="250" cy="130" r="40" fill="#64bfc4"/><path d="M250 130 L250 90 A40 40 0 0 1 288 142 Z" fill="#fd8f6e"/><rect x="28" y="110" width="120" height="7" rx="3" fill="#7e9cab"/><rect x="28" y="124" width="100" height="7" rx="3" fill="#7e9cab"/><rect x="28" y="138" width="110" height="7" rx="3" fill="#7e9cab"/>'),
};
const fakeShots: Record<string, { revision: number; reviewed_at: string | null; items: ShotItem[] }> = {};
function addShots(id: string, reviewed: boolean, list: [number, ShotItem["place"], keyof typeof PICS, ShotItem["source"], ShotChoice | null, number?][]) {
  const m = meetings.find((x) => x.meta.id === id)!;
  const start = Date.parse(m.meta.started_at);
  fakeShots[id] = {
    revision: 1,
    reviewed_at: reviewed ? new Date(start + (m.meta.duration_s + 600) * 1000).toISOString() : null,
    items: list.map(([at_s, place, pic, source, choice, wall], i) => ({
      id: i + 1, url: PICS[pic](), sha256: `fake-${id}-${i + 1}`, taken_at: new Date(start + (wall ?? at_s) * 1000).toISOString(), at_s, place, source, choice, suggestion: null,
    })),
  };
}
// Meeting 1 (lines every 8 s): waiting for review — one just before, four during.
addShots("2026-11-19-140200", false, [[0, "before", "chat", "name", null, -40], [14, "during", "slide", "name", null], [30, "during", "bars", "name", null], [47, "during", "grid", "png", null], [63, "during", "board", "name", null]]);
// Meeting 2: reviewed — one kept, one left out, one just after.
addShots("2026-11-18-103000", true, [[5, "during", "diagram", "name", "keep"], [12, "during", "chat", "created", "leave_out"], [1920, "after", "board", "name", "keep", 2030]]);
const shotsOf = (id: string) => fakeShots[id];
/** Like the backend (D14): a change against an old revision is refused with nothing changed. */
function checkedShots(id: string, revision: number) {
  const l = shotsOf(id);
  if (!l) throw new Error("no_such_picture: this meeting has no screenshots listed");
  if (revision !== l.revision) throw new Error(`stale: the screenshots changed meanwhile (now revision ${l.revision}); reload and try again`);
  return l;
}
function shotView(id: string): ShotView {
  const l = shotsOf(id);
  const enabled = shotSettings.enabled;
  const scan = enabled ? { state: "complete" as const } : { state: "off" as const };
  if (!l) return { revision: 0, items: [], reviewed: false, pending: 0, enabled, scan };
  const pending = l.reviewed_at ? 0 : l.items.filter((i) => !i.choice).length; // fakes are never re-scanned
  return { revision: l.revision, items: l.items.map((i) => ({ ...i })), reviewed: !!l.reviewed_at, pending, enabled, scan };
}
let shotSettings: ShotSettings = { enabled: true, dir: "~/Pictures/Screenshots", default_dir: "~/Pictures/Screenshots", exists: true, count: 128, newest: at(14, 42) };

// Meeting export (spec 023): plans from the fake meetings, a scripted run with progress and cancel.
const takenFolders = new Set<string>();
let exporting: { cancelled: boolean } | null = null;
const exportListeners: ((e: ExportEvent) => void)[] = [];
export function onExport(cb: (e: ExportEvent) => void): () => void {
  exportListeners.push(cb);
  return () => exportListeners.splice(exportListeners.indexOf(cb), 1);
}

function fakePlan(id: string, o: ExportOptions): ExportPlan {
  const m = meetings.find((x) => x.meta.id === id) ?? meetings[0];
  const title = m.meta.title.replace(/[\\/:*?"<>|]/g, "-").replace(/^[.\s]+|[.\s]+$/g, "") || "Meeting";
  const base = `${m.meta.started_at.slice(0, 10)} ${title}`;
  let name = base;
  for (let n = 2; takenFolders.has(`${o.dest}/${name}`); n++) name = `${base} (${n})`;
  const final = m.summaries.filter((s) => s.kind === "final").at(-1);
  const notes = m.notes ? "checked" as const : final ? "summary" as const : null;
  const tasks = m.notes?.action_items.length ?? 0;
  const audio = !m.meta.audio_deleted_at && m.meta.finished && m.segments.length > 0;
  const stem = m.meta.imported_from?.replace(/\.[^.]*$/, "");
  const track = Math.round(m.meta.duration_s * 32_000); // 16 kHz, 16-bit mono
  const shots = (shotsOf(id)?.items ?? []).filter((i) => i.choice !== "leave_out");
  const mm = (s: number) => `${String(Math.floor(s / 60)).padStart(2, "0")}-${String(Math.floor(s % 60)).padStart(2, "0")}`;
  const shotFiles: PlannedFile[] = shots.map((i, k) => ({ part: "screenshot", path: `screenshots/${i.place === "during" ? mm(i.at_s) : i.place}.png`, bytes: 98_000 + k * 21_000 }));
  const all: PlannedFile[] = [
    { part: "transcript_md", path: "transcript.md", bytes: 240 + m.segments.reduce((t, s) => t + s.text.length + 24, 0) },
    { part: "transcript_srt", path: "transcript.srt", bytes: m.segments.reduce((t, s) => t + s.text.length + 48, 0) },
    ...(notes ? [{ part: "notes" as const, path: "notes.md", bytes: notes === "checked" ? 1_400 : 300 + (final?.text.length ?? 0) }] : []),
    ...(tasks ? [{ part: "tasks" as const, path: "tasks.md", bytes: 260 + tasks * 70 }] : []),
    ...(audio ? (stem ? [{ part: "audio" as const, path: `audio/${stem}.wav`, bytes: track }] : [{ part: "audio" as const, path: "audio/mic.wav", bytes: track }, { part: "audio" as const, path: "audio/call.wav", bytes: track + 4_000 }]) : []),
    // spec 021: a recording's timing.json goes with its audio, with the README line (not imports)
    ...(audio && !stem ? [{ part: "audio" as const, path: "audio/timing.json", bytes: 2_400 }, { part: "audio" as const, path: "audio/README.txt", bytes: 196 }] : []),
    ...shotFiles,
  ];
  const files = all.filter((f) =>
    f.part === "transcript_md" ? o.transcript === "markdown" || o.transcript === "both"
    : f.part === "transcript_srt" ? o.transcript === "srt" || o.transcript === "both"
    : f.part === "notes" ? o.notes : f.part === "tasks" ? o.tasks : f.part === "screenshot" ? o.screenshots : o.audio);
  return {
    dest: o.dest, dest_display: o.dest.replace(/^\/home\/you/, "~"), folder_name: name, folder: `${o.dest}/${name}`,
    zip: o.zip ? `${o.dest}/${name}.zip` : null, files,
    parts: { transcript_lines: m.segments.length, notes, tasks, audio_tracks: audio ? (stem ? 1 : 2) : 0, audio_deleted_at: m.meta.audio_deleted_at ?? null, imported: !!stem, screenshots_kept: shots.length },
  };
}

function fakeExport(id: string, o: ExportOptions) {
  if (live?.id === id) throw new Error("This meeting is still recording");
  if (exporting) throw new Error("An export is already running");
  const plan = fakePlan(id, o);
  if (!plan.files.length) throw new Error("nothing to export: pick at least one part");
  const job = (exporting = { cancelled: false });
  const sum = plan.files.reduce((t, f) => t + f.bytes, 0);
  const total = o.zip ? sum * 2 : sum;
  // one tick per text file, a few per audio file and for the zip (like the mock's pacing)
  const ticks: Omit<ExportEvent, "meeting_id" | "state" | "total" | "folder" | "zip" | "error" | "skipped_screenshots" | "screenshots_unconfirmed">[] = [];
  let done = 0;
  for (const f of plan.files) {
    const n = f.part === "audio" ? 4 : 1;
    for (let i = 0; i < n; i++) { ticks.push({ step: f.part === "audio" || f.part === "screenshot" ? "copying" : "writing", file: f.path, done }); done += f.bytes / n; }
  }
  if (o.zip) for (let i = 0; i < 4; i++) { ticks.push({ step: "zipping", file: `${plan.folder_name}.zip`, done }); done += sum / 4; }
  const emit = (e: Partial<ExportEvent> & Pick<ExportEvent, "state">) =>
    exportListeners.forEach((l) => l({ meeting_id: id, step: null, file: "", done: 0, total, folder: null, zip: null, error: null, skipped_screenshots: 0, screenshots_unconfirmed: null, ...e }));
  let i = 0;
  const tick = () => {
    if (job.cancelled) { exporting = null; emit({ state: "cancelled" }); return; }
    if (i >= ticks.length) {
      exporting = null;
      takenFolders.add(plan.folder);
      config.export_dir = o.dest; config.export_dir_remembered = true;
      emit({ state: "done", done: total, folder: plan.folder, zip: plan.zip });
      return;
    }
    const t = ticks[i++];
    emit({ state: "running", ...t, done: Math.round(t.done) });
    window.setTimeout(tick, t.step === "writing" ? 300 : 450);
  };
  window.setTimeout(tick, 100);
}
