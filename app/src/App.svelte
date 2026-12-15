<script lang="ts">
  import { onMount } from "svelte";
  import { api, onExport, onProcessing, onQuitRequested, onSession, preview, previewHooks } from "./lib/api";
  import { exportNotice } from "./lib/export";
  import { live, resetLive } from "./lib/live.svelte";
  import type { CalendarEvent, ConfigView, MeetingMeta, ProcessingEvent, QuitRequest, SessionEvent } from "./lib/types";
  import { applyEvent, quitText, stepTitle } from "./lib/processing";
  import { shortModel } from "./lib/format";
  import Meetings from "./screens/Meetings.svelte";
  import Live from "./screens/Live.svelte";
  import Processing from "./screens/Processing.svelte";
  import MeetingView from "./screens/MeetingView.svelte";
  import Settings from "./screens/Settings.svelte";
  import Tasks from "./screens/Tasks.svelte";
  import { setupTitle } from "./lib/workflow";
  import launchIcon from "./assets/launch.png";

  type Screen = "meetings" | "tasks" | "live" | "processing" | "meeting" | "settings";
  let screen = $state<Screen>("meetings");
  /** The Settings tab to open on (spec 027: the Screenshots tab links to Storage). */
  let settingsTab = $state<"processing" | "storage">("processing");
  let openId = $state<string | null>(null);
  let meetings = $state<MeetingMeta[]>([]);
  let config = $state<ConfigView | null>(null);
  let toast = $state<{ text: string; error: boolean } | null>(null);
  let quitDialog: HTMLDialogElement;
  let quit = $state<QuitRequest>({ meeting_id: null, processing: 0 });
  const quitWords = $derived(quitText(quit));
  async function saveAndQuit() {
    try {
      if (quit.meeting_id) await api.stopAndQuit(quit.meeting_id);
      else await api.quitNow();
      quitDialog.close();
    } catch (e) {
      quitDialog.close();
      notify(String(e), true);
    }
  }

  let toastTimer: number | undefined;

  function notify(text: string, error = false) {
    toast = { text, error };
    clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => (toast = null), error ? 8000 : 3500);
  }

  async function refresh() {
    try {
      meetings = await api.meetings();
    } catch (e) {
      notify(String(e), true);
    }
  }

  // Spec 028: every meeting's processing steps, by meeting id (the newest event of each).
  let processing = $state<Record<string, ProcessingEvent>>({});
  /** The meeting the processing screen follows: the one stopped last. */
  let processingId = $state<string | null>(null);
  function onProcessingEvent(e: ProcessingEvent) {
    const what = applyEvent(processing, e);
    if (what === "none") return;
    const title = meetings.find((m) => m.id === e.meeting_id)?.title ?? "recording";
    if (what === "finished") notify(`“${title}” is ready.`);
    else {
      const failed = e.steps.find((s) => s.state === "failed");
      notify(`${failed ? stepTitle(failed.id) : "A step"} failed for “${title}”: ${e.error ?? "unknown error"}`, true);
    }
    refresh();
  }
  async function retry(id: string, step: string) {
    try {
      await api.retryStep(id, step);
    } catch (e) {
      notify(String(e), true);
    }
  }

  async function importRecording() {
    try {
      const path = await api.pickRecording();
      if (!path) return;
      const m = await api.importRecording(path);
      await refresh();
      notify(`Importing “${m.title}” — it'll be ready in a few minutes.`);
    } catch (e) {
      notify(String(e), true);
    }
  }

  /** Meeting page tab to open on, and the screen "back" returns to (spec 016: from Tasks). */
  let openTab = $state<"tasks" | undefined>(undefined);
  let backTo = $state<Screen>("meetings");
  function open(id: string, tab?: "tasks") {
    backTo = screen === "tasks" ? "tasks" : "meetings";
    openTab = tab;
    openId = id;
    screen = "meeting";
  }

  async function start(title: string, attendees: string[] = [], labels: string[] = [], calendarUid: string | null = null) {
    try {
      const m = await api.start(title, attendees, labels, calendarUid);
      if (!live.meeting) resetLive(m);
      screen = "live";
    } catch (e) {
      notify(String(e), true);
    }
  }

  function handle(e: SessionEvent) {
    switch (e.type) {
      case "started":
        // A Quit prompt opened before this recording no longer says what quitting does.
        quitDialog.close();
        banner = null;
        resetLive(e.meeting);
        screen = "live";
        break;
      case "status": {
        const { type: _, ...s } = e;
        live.status = s;
        break;
      }
      case "segment":
        live.segments.push(e.segment);
        break;
      case "paused":
        live.pauses.push(e.at_s);
        if (live.status) live.status.paused = true;
        break;
      case "resumed":
        if (live.status) live.status.paused = false;
        break;
      case "summary":
        if (e.summary.kind === "partial") live.partial = e.summary;
        else live.final = e.summary;
        live.summarizing = false;
        break;
      case "stopping":
        live.stopping = true;
        processingId = live.meeting?.id ?? null;
        screen = "processing";
        break;
      case "step":
        live.steps.push(e.step);
        if (screen === "live") screen = "processing";
        break;
      case "notice":
        live.summarizing = false;
        notify(e.message);
        break;
      case "error":
        live.summarizing = false;
        notify(e.message, true);
        break;
      case "discarded":
        quitDialog.close();
        resetLive(null);
        screen = "meetings";
        refresh();
        notify("Recording discarded — nothing was kept.");
        break;
      case "finished":
        // Spec 028: the meeting is saved and its steps queued; the processing screen follows them.
        quitDialog.close();
        resetLive(null);
        processingId = e.meeting.id;
        refresh();
        break;
    }
  }

  // ---- calendar: heads-up banner + desktop notification, optional auto-record (spec 004)
  let banner = $state<CalendarEvent | null>(null);
  const notified = new Set<string>();
  const autoStarted = new Set<string>();

  async function calendarTick() {
    try {
      const s = await api.calendars();
      if (!s.sources.length || (!s.notify_before && !s.auto_record)) return;
      const { events } = await api.upcoming(false);
      const now = Date.now();
      for (const e of events) {
        if (e.all_day) continue;
        const startMs = new Date(e.start).getTime();
        const key = e.uid + e.start;
        const untilStart = startMs - now;
        if (s.notify_before && untilStart <= 70_000 && untilStart > -60_000 && !notified.has(key)) {
          notified.add(key);
          if (!live.meeting) {
            banner = e;
            api.notify(`${e.title} starts ${untilStart > 0 ? "in a minute" : "now"}`, s.auto_record ? "fo-foca will start recording." : "Open fo-foca to record it.").catch(() => {});
          }
        }
        if (s.auto_record && untilStart <= 0 && untilStart > -120_000 && !autoStarted.has(key) && !live.meeting) {
          autoStarted.add(key);
          banner = null;
          await start(e.title, e.attendees, e.labels ?? [], e.uid);
          api.notify(`Recording “${e.title}”`, "Stop or discard it anytime in fo-foca.").catch(() => {});
        }
      }
    } catch {
      // calendar problems are shown in Settings / Up next, not as popups every 20 s
    }
  }

  onMount(() => {
    calendarTick();
    const calTimer = setInterval(calendarTick, 20_000);
    let unlisten: (() => void) | undefined;
    const quitListener = onQuitRequested((q) => {
      quit = q;
      if (!quitDialog.open) quitDialog.showModal();
    });
    onSession(handle).then((u) => (unlisten = u));
    let unlistenProcessing: (() => void) | undefined;
    onProcessing(onProcessingEvent).then((u) => (unlistenProcessing = u));
    api.processingState().then((all) => all.forEach((e) => (processing[e.meeting_id] = e))).catch(() => {});
    // spec 023: an export keeps running when its dialog is closed or the meeting page is left
    const exportListener = onExport((e) => {
      const n = exportNotice(e, !!document.querySelector("dialog[data-export][open]"));
      if (n) notify(n.text, n.error);
    });
    refresh();
    api.config().then((c) => (config = c)).catch((e) => notify(String(e), true));
    api.activeSession().then((m) => {
      if (m) {
        resetLive(m);
        screen = "live";
      }
    });
    // Browser preview only: #live, #processing, #meeting, #settings jump straight to a screen.
    if (preview && location.hash) {
      const h = location.hash.slice(1);
      setTimeout(async () => {
        if (h === "live" || h === "processing" || h === "failed" || h === "back-to-back" || h === "list") {
          // spec 028: #failed fails the notes step; #back-to-back starts a second recording mid-processing
          if (h === "failed") previewHooks.failNextNotes();
          await start("Sync semanal — produto");
          if (h !== "live") setTimeout(() => api.stop(true).then(() => (screen = h === "list" ? "meetings" : "processing")), 3000);
          if (h === "back-to-back") setTimeout(() => start("Kickoff cliente BH"), 6500);
        } else if (h === "quit") setTimeout(() => previewHooks.quit(), 300);
        else if (["meeting", "speakers", "transcript", "tasks", "export", "review", "replay"].includes(h)) open("2026-11-19-140200");
        else if (h === "shots" || h === "viewer") open("2026-11-18-103000"); // spec 027: a reviewed meeting
        else if (h === "storage") { settingsTab = "storage"; screen = "settings"; }
        else if (h === "export-bare") open("2026-11-17-163000"); // spec 023: no summary, audio deleted
        else if (h === "settings") screen = "settings";
        else if (h === "alltasks") screen = "tasks";
        else if (h === "import") importRecording();
      }, 50);
    }
    return () => {
      quitListener.then((unlisten) => unlisten());
      exportListener.then((unlisten) => unlisten());
      unlisten?.();
      unlistenProcessing?.();
      clearInterval(calTimer);
    };
  });

  const nav: { id: Screen; label: string; path: string }[] = [
    { id: "meetings", label: "Meetings", path: "M4 6h16M4 12h16M4 18h10" },
    { id: "tasks", label: "Tasks", path: "M9 11l3 3L22 4M21 12v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11" },
    { id: "live", label: "Record", path: "M9 3h6v11a3 3 0 0 1-6 0zM5 11a7 7 0 0 0 14 0M12 18v3" },
    { id: "settings", label: "Settings", path: "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM19 12l2-1-1-3-2 .2-1.3-1.3.2-2-3-1-1 2h-1.8l-1-2-3 1 .2 2L6.9 6.2 5 6l-1 3 2 1v2l-2 1 1 3 2-.2 1.3 1.3-.2 2 3 1 1-2h1.8l1 2 3-1-.2-2 1.3-1.3 2 .2 1-3z" },
  ];

  function go(id: Screen) {
    screen = id;
    if (id === "settings") settingsTab = "processing";
    if (id === "meetings") refresh();
  }

  const recording = $derived(!!live.meeting);
</script>

<div class="app">
  <aside class="side">
    <div class="brand">
      <img src={launchIcon} alt="" />
      <div><b>fo-foca</b><small>local ai transcribe &amp; task</small></div>
    </div>
    {#each nav as n}
      <button class="nav" class:on={screen === n.id || (n.id === "live" && screen === "processing") || (n.id === backTo && screen === "meeting")} onclick={() => go(n.id)}>
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d={n.path} /></svg>
        {n.label}
        {#if n.id === "live" && recording}<span class="dot live" style="margin-left:auto"></span>{/if}
      </button>
    {/each}
    <div class="grow"></div>
    <button class="hwchip" onclick={() => go("settings")}>
      {#if recording}
        <div><span class="dot live"></span><b>Recording</b></div>
      {:else}
        <div><span class="dot ok"></span><b>Ready</b></div>
      {/if}
      <div class="faint">{shortModel(config?.whisper_model)} · {shortModel(config?.llm_model)}</div>
      <div class="faint">{config?.config.workflow ? setupTitle(config.config.workflow).toLowerCase() : ""}</div>
    </button>
  </aside>

  <main class="main">
    {#if banner && !recording}
      <div class="banner">
        <span>📅 <b>{banner.title}</b> {new Date(banner.start).getTime() > Date.now() ? "starts in a minute" : "is starting"}</span>
        <span class="sp"></span>
        <button class="btn rec sm" onclick={() => { const b = banner!; banner = null; start(b.title, b.attendees, b.labels ?? [], b.uid); }}>● Record</button>
        <button class="btn ghost sm" onclick={() => (banner = null)}>Dismiss</button>
      </div>
    {/if}
    {#if screen === "meetings"}
      <Meetings {meetings} {recording} {processing} onretry={retry} onimport={importRecording} onopen={open} onstart={start} onresume={() => (screen = "live")} onsetup={() => (screen = "settings")} />
    {:else if screen === "live"}
      <Live {config} onstart={start} onstop={() => (screen = "processing")} {notify} />
    {:else if screen === "processing"}
      <Processing event={processingId ? processing[processingId] : undefined} {recording} stopping={live.stopping} onopen={() => processingId && open(processingId)} onnew={() => go("live")} onback={() => go("meetings")} onretry={(step) => processingId && retry(processingId, step)} />
    {:else if screen === "meeting" && openId}
      <MeetingView id={openId} recording={live.meeting?.id === openId} processing={processing[openId]} initialTab={openTab} backLabel={backTo === "tasks" ? "Tasks" : "Meetings"} onback={() => go(backTo)} {notify} onsettings={() => { settingsTab = "storage"; screen = "settings"; }} />
    {:else if screen === "tasks"}
      <Tasks onopen={(id) => open(id, "tasks")} {notify} />
    {:else if screen === "settings"}
      {#key settingsTab}<Settings {config} {notify} initialTab={settingsTab} onchange={() => api.config().then((c) => (config = c)).catch(() => {})} />{/key}
    {/if}
  </main>
</div>

<dialog bind:this={quitDialog} class="card quit" aria-labelledby="quit-question">
  <h2 id="quit-question">{quitWords.question}</h2>
  {#if quitWords.later}<p class="muted">{quitWords.later}</p>{/if}
  <div class="row">
    <button class="btn ghost" onclick={() => quitDialog.close()}>{quit.meeting_id ? "Keep recording" : "Keep fo-foca open"}</button>
    <button class="btn rec" onclick={saveAndQuit}>{quit.meeting_id ? "Stop and save" : "Quit"}</button>
  </div>
</dialog>

{#if toast}
  <div class="toast" class:error={toast.error} role="status">{toast.text}</div>
{/if}

<style>
  .quit { max-width: 420px; margin: auto; color: var(--ink); }
  .quit::backdrop { background: #0009; }
  .quit .row { justify-content: flex-end; gap: 10px; margin-top: 16px; }
  .app { display: flex; height: 100%; --side-w: 212px; }
  .side { width: var(--side-w); background: var(--side); border-right: 1px solid var(--line); display: flex; flex-direction: column; padding: 16px 12px; gap: 4px; flex: none; }
  .brand { display: flex; align-items: center; gap: 10px; padding: 2px 6px 16px; }
  .brand img { width: 38px; height: 38px; border-radius: 10px; }
  .brand b { font-size: 20px; }
  .brand small { display: block; font-size: 11px; color: var(--ink-3); font-weight: 600; margin-top: -2px; }
  .nav { display: flex; align-items: center; gap: 10px; padding: 9px 10px; border-radius: 10px; color: var(--ink-2); cursor: pointer; font-weight: 700; font-size: 14px; border: 0; background: none; text-align: left; }
  .nav:hover { background: var(--navy-2); color: var(--ink); }
  .nav.on { background: var(--navy-3); color: var(--ink); }
  .nav svg { width: 18px; height: 18px; flex: none; }
  .grow { flex: 1; }
  .hwchip { border: 1px solid var(--line); border-radius: 12px; padding: 10px; font-size: 12px; color: var(--ink-2); background: var(--navy-2); cursor: pointer; text-align: left; overflow: hidden; }
  .hwchip b { color: var(--ink); font-size: 12.5px; }
  .hwchip div { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .main { flex: 1; min-width: 0; overflow: auto; position: relative; }
  .banner { position: sticky; top: 0; z-index: 5; display: flex; align-items: center; gap: 10px; background: #1e4650; border-bottom: 1px solid #3f8d93; padding: 10px 30px; }
  .banner .sp { flex: 1; }
</style>
