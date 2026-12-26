// Run one harness suite in headless Chromium via CDP; print the JSON result.
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
const [url, harnessPath, profile] = process.argv.slice(2);
const port = 9333 + Math.floor(Math.random() * 500);
const chrome = spawn("chromium", ["--headless=new", `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`, "--window-size=1280,800",
  "--autoplay-policy=no-user-gesture-required", "--enable-precise-memory-info", "--no-first-run", "about:blank"], { stdio: "ignore" });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let ws;
for (let i = 0; i < 100; i++) {
  try { const t = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json(); const p = t.find((x) => x.type === "page"); if (p) { ws = new WebSocket(p.webSocketDebuggerUrl); break; } } catch {}
  await sleep(200);
}
await new Promise((r) => (ws.onopen = r));
let id = 0; const pending = new Map();
ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id); } };
const send = (method, params = {}) => new Promise((r) => { const i = ++id; pending.set(i, r); ws.send(JSON.stringify({ id: i, method, params })); });
await send("Page.enable");
await send("Page.addScriptToEvaluateOnNewDocument", { source: readFileSync(harnessPath, "utf8") });
if (process.env.CPU_THROTTLE) await send("Emulation.setCPUThrottlingRate", { rate: +process.env.CPU_THROTTLE });
if (process.env.PROFILE) { await send("Profiler.enable"); await send("Profiler.setSamplingInterval", { interval: 200 }); await send("Profiler.start"); }
await send("Page.navigate", { url });
let res;
for (let i = 0; i < 900; i++) {
  await sleep(200);
  const r = await send("Runtime.evaluate", { expression: "window.__result ? JSON.stringify(window.__result) : ''", returnByValue: true });
  if (r.result?.result?.value) { res = r.result.result.value; break; }
}
console.log(res ?? '{"error":"timeout"}');
if (process.env.PROFILE) {
  const { profile } = (await send("Profiler.stop")).result;
  const byId = new Map(profile.nodes.map((n) => [n.id, n]));
  const self = new Map(); const dt = profile.timeDeltas; let total = 0;
  profile.samples.forEach((id, i) => { const n = byId.get(id); const f = n.callFrame; const k = `${f.functionName || "(anon)"} ${f.url.split("/").pop()}:${f.lineNumber + 1}`; self.set(k, (self.get(k) || 0) + (dt[i] || 0)); total += dt[i] || 0; });
  [...self].sort((a, b) => b[1] - a[1]).slice(0, +process.env.PROFILE).forEach(([k, v]) => console.error((v / 1000).toFixed(0).padStart(7) + " ms " + (100 * v / total).toFixed(1).padStart(5) + "%  " + k));
}
ws.close(); chrome.kill();
process.exit(0);
