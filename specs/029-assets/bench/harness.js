// UI benchmark harness for fo-foca (spec 029 baseline). Injected before the app's scripts.
// Stands in for Tauri's IPC (window.__TAURI_INTERNALS__) with synthetic, invented data, so the
// real app code runs unchanged: api.ts takes the "inTauri" path. Results go to window.__report().
(() => {
  const P = new URLSearchParams(location.search);
  const SUITE = P.get("suite") || "open";
  const LINES = +(P.get("lines") || 1700);
  const MEETINGS = +(P.get("meetings") || 54);

  // ---- synthetic data (invented words, real shape: ~11 words/line, word timings, ~12.5 lines/min)
  const VOCAB = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua enim ad minim veniam quis nostrud exercitation ullamco laboris nisi aliquip ex ea commodo consequat".split(" ");
  let seed = 7;
  const rnd = () => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff);
  function seg(i, t0) {
    const n = 4 + Math.floor(rnd() * 14);
    const words = [];
    const start = t0, end = t0 + 3.6 + rnd() * 1.0;
    const parts = Array.from({ length: n }, () => VOCAB[Math.floor(rnd() * VOCAB.length)]);
    const step = (end - start) / n;
    parts.forEach((w, k) => words.push({ start: start + k * step, end: start + (k + 1) * step, text: " " + w, p: 0 }));
    const you = rnd() < 0.35;
    return { start, end, text: parts.join(" "), words, track: you ? "you" : "call", speaker: you ? "you" : "s" + (1 + Math.floor(rnd() * 4)) };
  }
  function segments(n) {
    const out = [];
    for (let i = 0; i < n; i++) out.push(seg(i, i * 4.8));
    return out;
  }
  function meta(i, extra = {}) {
    const d = new Date(Date.UTC(2026, 11, 14, 12) - i * 36e5 * 7);
    return { id: "m" + String(i).padStart(4, "0"), title: "Synthetic meeting " + i, started_at: d.toISOString(), duration_s: 1500 + (i % 7) * 300, finished: true, labels: i % 3 ? ["work"] : ["work", "client-" + (i % 5)], attendees: [], steps_done: ["tracks", "speakers", "notes"], pauses: [], processed: true, ...extra };
  }
  const BIG = (() => {
    const segs = segments(LINES);
    const refs = (k) => [segs[Math.floor(rnd() * segs.length)].start];
    const item = (k) => ({ text: "Invented point number " + k + " about the plan", refs: refs(k) });
    return {
      meta: meta(0, { duration_s: LINES * 4.8, pauses: [{ at_s: LINES * 1.2, from: "", to: "" }, { at_s: LINES * 3, from: "", to: "" }] }),
      segments: segs,
      summaries: [{ kind: "partial", at_s: 300, text: "**Summary**\n- one\n- two", model: "m", gen_tokens_per_s: 17 }, { kind: "final", at_s: LINES * 4.8, text: "**Summary**\nInvented.\n- a\n- b", model: "m", gen_tokens_per_s: 17 }],
      speakers: { s1: { name: "Ana" }, s2: {}, s3: {}, s4: { name: "Bea" } },
      notes: { model: "m", gen_tokens_per_s: 17, summary: [1, 2, 3, 4].map(item), decisions: [5, 6].map(item), action_items: [7, 8, 9].map((k) => ({ ...item(k), owner: "Ana", due: null })), flagged: [] },
    };
  })();
  const METAS = [BIG.meta, ...Array.from({ length: MEETINGS - 1 }, (_, i) => meta(i + 1))];
  const CONFIG = {
    path: "~/.config/fofoca/config.toml", meetings_dir: "~/m", export_dir: "~/e", export_dir_remembered: false,
    whisper_model: "ggml-large-v3-turbo-q5_0", llm_model: "Qwen3.5-2B-Q4_K_M",
    config: { language: "pt", chunk_seconds: 30, min_chunk_seconds: 8, audio: { keep: "days", keep_days: 3 },
      workflow: { live_transcript: true, live_summary: true, layout: "gpu_transcript", live_device: "gpu", updates: "fast", summary_every_s: 300, transcript_after: true, speakers_after: true, notes_after: true, notes_device: "gpu" },
      whisper: { server: "w", model: "m", device: 0, threads: 4 }, llm: { server: "l", model: "m", device: "Vulkan1", context: 32768, threads: 4 } },
  };
  // 120 s of silence, 8 kHz u8 mono: enough to measure frames while playing.
  function silentWav(seconds) {
    const rate = 8000, n = rate * seconds, b = new ArrayBuffer(44 + n), v = new DataView(b);
    const s = (o, t) => [...t].forEach((c, i) => v.setUint8(o + i, c.charCodeAt(0)));
    s(0, "RIFF"); v.setUint32(4, 36 + n, true); s(8, "WAVEfmt "); v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
    v.setUint32(24, rate, true); v.setUint32(28, rate, true); v.setUint16(32, 1, true); v.setUint16(34, 8, true); s(36, "data"); v.setUint32(40, n, true);
    new Uint8Array(b, 44).fill(128);
    return URL.createObjectURL(new Blob([b], { type: "audio/wav" }));
  }
  let wavUrl = null;

  // ---- IPC stand-in
  const callbacks = new Map();
  let nextCb = 1;
  const listeners = new Map(); // event -> [cbId]
  const json = (x) => JSON.parse(JSON.stringify(x)); // real IPC hands the UI parsed JSON
  let liveMeta = null;
  async function invoke(cmd, args) {
    await new Promise((r) => setTimeout(r, 0));
    switch (cmd) {
      case "plugin:event|listen": {
        const l = listeners.get(args.event) || [];
        l.push(args.handler); listeners.set(args.event, l); return args.handler;
      }
      case "plugin:event|unlisten": return null;
      case "get_config": return json(CONFIG);
      case "list_meetings": return json(liveMeta ? [liveMeta, ...METAS] : METAS);
      case "get_meeting": return json(args.id === BIG.meta.id ? BIG : { meta: METAS.find((m) => m.id === args.id), segments: [], summaries: [], speakers: {}, notes: null });
      case "audio_tracks": if (P.get("noaudio")) return { mic: null, call: null }; wavUrl ??= silentWav(120); return { mic: null, call: wavUrl };
      case "calendar_settings": return { sources: [], only_with_call_link: false, notify_before: false, auto_record: false };
      case "upcoming_events": return { events: [], errors: [] };
      case "active_session": return null;
      case "known_labels": return [];
      case "list_tasks": return [];
      case "start_session": liveMeta = meta(9999, { id: "live", title: "Live bench", finished: false, steps_done: [] }); return json(liveMeta);
      default: return null;
    }
  }
  window.__TAURI_INTERNALS__ = {
    invoke,
    transformCallback(cb) { const id = nextCb++; callbacks.set(id, cb); return id; },
    unregisterCallback(id) { callbacks.delete(id); },
    convertFileSrc: (p) => p,
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
  let eid = 0;
  function emit(event, payload) {
    for (const h of listeners.get(event) || []) callbacks.get(h)?.({ event, id: ++eid, payload });
  }

  // ---- measuring
  const now = () => performance.now();
  const macro = () => new Promise((r) => setTimeout(r, 0));
  let missedFrames = 0;
  const frame = () => new Promise((r) => { const t = setTimeout(() => { missedFrames++; r(); }, 250); requestAnimationFrame(() => { clearTimeout(t); r(); }); });
  const layout = () => document.body.offsetHeight; // force style + layout
  async function until(pred, ms = 20000) {
    const t = now();
    while (!pred()) { if (now() - t > ms) throw new Error("timeout waiting"); await macro(); }
  }
  /** Main-thread work for one interaction: script + DOM update (+ forced layout), until `done`. */
  async function work(act, done) {
    console.log("STEP", String(done).slice(6, 70), Math.round(now()), "missed", missedFrames, document.visibilityState);
    const t0 = now();
    act();
    await until(done);
    const t1 = now();
    layout();
    const t2 = now();
    await frame(); await frame();
    return { script_ms: +(t1 - t0).toFixed(1), layout_ms: +(t2 - t1).toFixed(1), total_ms: +(t2 - t0).toFixed(1), to_paint_ms: +(now() - t0).toFixed(1) };
  }
  async function frames(ms, each) {
    const raf = () => new Promise((r) => { const t = setTimeout(() => { missedFrames++; r(performance.now()); }, 250); requestAnimationFrame((x) => { clearTimeout(t); r(x); }); });
    const d = []; let last = await raf(); const end = last + ms; let i = 0;
    while (true) {
      each?.(i++);
      const t = await raf();
      d.push(t - last); last = t; if (t > end) break;
    }
    d.sort((a, b) => a - b);
    const q = (p) => +d[Math.min(d.length - 1, Math.floor(p * d.length))].toFixed(1);
    return { frames: d.length, p50_ms: q(0.5), p95_ms: q(0.95), max_ms: +d[d.length - 1].toFixed(1), over_33ms: d.filter((x) => x > 33.4).length, fps: +(1000 * d.length / d.reduce((a, b) => a + b, 0)).toFixed(1) };
  }
  const $ = (s) => document.querySelector(s);
  const $$ = (s) => document.querySelectorAll(s);
  const navBtn = (label) => [...$$(".nav")].find((b) => b.textContent.trim().startsWith(label));
  const tabBtn = (label) => [...$$(".tab")].find((b) => b.textContent.includes(label));
  const median = (xs) => { const s = [...xs].sort((a, b) => a - b); return +s[Math.floor(s.length / 2)].toFixed(2); };
  const mem = () => (performance.memory ? Math.round(performance.memory.usedJSHeapSize / 1048576) : null);

  const suites = {
    // Meetings list: first render and coming back to it.
    async meetings() {
      await until(() => $$(".item").length === MEETINGS, 30000);
      const first = +now().toFixed(0);
      const back = [];
      for (let k = 0; k < 5; k++) {
        navBtn("Settings").click(); await until(() => !$(".list")); await frame();
        back.push(await work(() => navBtn("Meetings").click(), () => $$(".item").length === MEETINGS));
      }
      // label filter toggle
      const chip = $$(".fchip")[1];
      const filt = await work(() => chip.click(), () => chip.classList.contains("on"));
      return { meetings: MEETINGS, first_list_since_nav_ms: first, back_to_list: back.map((b) => b.total_ms), back_median_ms: median(back.map((b) => b.total_ms)), filter_click: filt };
    },
    // Open the long meeting, switch to its transcript, scroll it, replay it.
    async open() {
      await until(() => $$(".item").length > 0, 30000);
      await frame();
      const open = await work(() => $$(".item")[0].click(), () => !!tabBtn("Transcript"));
      const toTx = await work(() => tabBtn("Transcript").click(), () => $$(".line").length === LINES);
      const toSum = await work(() => tabBtn("Summary").click(), () => !!$(".notes"));
      const toTx2 = await work(() => tabBtn("Transcript").click(), () => $$(".line").length === LINES);
      const toSpk = await work(() => tabBtn("Speakers").click(), () => $$(".voice").length > 0);
      tabBtn("Transcript").click(); await until(() => $$(".line").length === LINES); await frame();
      const nodes = document.getElementsByTagName("*").length;
      const main = $(".main");
      const step = Math.max(1, (main.scrollHeight - main.clientHeight) / 120);
      const scroll = await frames(2000, (i) => { main.scrollTop = (i * step) % main.scrollHeight; });
      main.scrollTop = 0;
      const idle = await frames(1000);
      let play = null, seekLine = null;
      try {
        await until(() => !!$(".player .play"), 5000);
        $(".player .play").click();
        await until(() => $(".player .play").textContent.includes("❚"), 5000);
        play = await frames(3000);
        const line = $$(".line")[12];
        seekLine = await work(() => line.click(), () => line.classList.contains("now"));
        $(".player .play").click();
      } catch (e) { play = { error: String(e) }; }
      const back = await work(() => $(".back").click(), () => $$(".item").length > 0);
      return { lines: LINES, dom_nodes_transcript: nodes, open_meeting: open, summary_to_transcript: toTx, transcript_to_summary: toSum, summary_to_transcript_again: toTx2, to_speakers: toSpk, scroll_frames: scroll, idle_frames: idle, replay_frames: play, click_line_seek: seekLine, back_to_list: back, js_heap_mb: mem() };
    },
    // Open the same meeting several times: first-time costs (fonts, images) vs steady state.
    async reopen() {
      if (P.get("css")) { const st = document.createElement("style"); st.textContent = P.get("css"); document.head.append(st); }
      await until(() => $$(".item").length > 0, 30000); await frame();
      let warm = null;
      if (P.get("warm")) { const sp = document.createElement("span"); sp.innerHTML = P.get("warm"); const t = now(); document.body.append(sp); layout(); warm = +(now() - t).toFixed(1); }
      const opens = [];
      for (let k = 0; k < 5; k++) {
        opens.push(await work(() => $$(".item")[k % 3].click(), () => !!tabBtn("Transcript")));
        await work(() => $(".back").click(), () => $$(".item").length > 0);
      }
      return { lines: LINES, warm_ms: warm, opens: opens.map((o) => [o.script_ms, o.layout_ms]) };
    },
    // Live transcript: cost of one new line as the transcript grows, and of one status tick.
    async live() {
      await until(() => !!navBtn("Record"), 30000);
      navBtn("Record").click(); await until(() => !!$(".startform"));
      $(".startform button").click();
      await until(() => !!$(".livebar"));
      emit("session", { type: "started", meeting: liveMeta });
      let n = 0, t = 0;
      const status = (k) => ({ type: "status", elapsed_s: n * 4.8 + k * 0.25, backlog_s: 1, mic_level: 0.02 * (k % 5), call_level: 0.03 * (k % 3), asr: "ready", llm: "off", paused: false });
      const add = () => { const s = seg(n, t); s.speaker = null; t += 4.8; n++; emit("session", { type: "segment", segment: s }); };
      const out = [];
      const marks = (P.get("marks") || "0,100,400,1000,1700,3400").split(",").map(Number).filter((m) => m <= LINES);
      for (const m of marks) {
        while (n < m) { for (let k = 0; k < 25 && n < m; k++) add(); await macro(); }
        await frame(); await frame();
        const seg1 = [], st = [];
        for (let k = 0; k < 15; k++) seg1.push((await work(add, () => $$(".tx .line").length === n)).total_ms);
        for (let k = 0; k < 15; k++) { let seen = false; st.push((await work(() => { emit("session", status(k)); seen = true; }, () => seen)).total_ms); }
        out.push({ lines: n, new_line_ms: median(seg1), new_line_max_ms: Math.max(...seg1), status_tick_ms: median(st) });
      }
      // frames while status ticks at 4 Hz and a line lands every ~5 s (real cadence, sped up 5x)
      let k = 0;
      const ticking = await frames(3000, (i) => { if (i % 15 === 0) emit("session", status(k++)); if (i % 60 === 0) add(); });
      return { growth: out, frames_with_ticks: ticking, js_heap_mb: mem() };
    },
  };

  if (P.get("gcss")) addEventListener("DOMContentLoaded", () => { const st = document.createElement("style"); st.textContent = P.get("gcss"); document.head.append(st); });
  window.__bench = async () => {
    const t0 = now();
    try {
      const r = await suites[SUITE]();
      return { suite: SUITE, ua: navigator.userAgent.match(/(Chrome|Version)\/[\d.]+/)?.[0], dom_nodes: document.getElementsByTagName("*").length, wall_ms: Math.round(now() - t0), missed_frames: missedFrames, ...r };
    } catch (e) { return { suite: SUITE, error: String(e && e.stack || e) }; }
  };
  addEventListener("load", () => setTimeout(async () => {
    const r = await window.__bench();
    window.__result = r;
    window.webkit?.messageHandlers?.bench?.postMessage(JSON.stringify(r));
  }, 300));
})();
addEventListener("error", (e) => console.log("ERR", e.message, e.filename, e.lineno));
addEventListener("unhandledrejection", (e) => console.log("REJ", String(e.reason && e.reason.stack || e.reason)));
setTimeout(() => console.log("STATE items", document.querySelectorAll(".item").length, "main", document.querySelector(".main")?.innerText.slice(0, 200)), 4000);
