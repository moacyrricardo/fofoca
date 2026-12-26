# Spec 029 benchmark harness

Measures the numbers in `029-concern-performance.md`. Nothing here reads meeting content: the UI
runs on invented data, the store tools print only timings, counts and sizes.

## UI (`harness.js`)

`harness.js` is injected before the app's scripts. It stands in for Tauri's IPC
(`window.__TAURI_INTERNALS__`) with synthetic meetings shaped like real ones (~11 words per line
with word timings, ~12.5 lines/min), so the real code takes the `inTauri` path unchanged. Query:
`suite=open|meetings|live|reopen`, `lines=N`, `meetings=N`, `noaudio=1`, `marks=…` (live
checkpoints), `gcss=…` (CSS injected into every page, for trying fixes without rebuilding).

    cd app && npm run build && (cd dist && python3 -m http.server 4719 --bind 127.0.0.1 &)
    python3 wk.py "http://127.0.0.1:4719/?suite=open&lines=1700&noaudio=1" harness.js t=280   # WebKitGTK 4.1
    node cdp.mjs "http://127.0.0.1:4719/?suite=open&lines=1700" harness.js ~/snap/chromium/common/bench  # Chromium
    python3 summ.py results.jsonl

`ab.sh <out.jsonl> <reps>` interleaves an older build, the current build and the current build
with `prototype.patch` (plus its CSS) in both engines, so machine load hits every variant alike.

`wk.py` runs the engine the app ships on Linux (WebKitGTK 4.1). Its numbers are main-thread work
per interaction (script + a forced layout). With no live display (screen idle or locked),
WebKitGTK gets no frame callbacks, so frame rates come from Chromium only. `PROFILE=15 node cdp.mjs …`
prints the hottest functions (use a `vite build --minify false` build).

## Core

- `wbench.py <label> <reps> [whisper-server flags]`: starts `whisper-server` like `servers.rs` and
  posts WAV windows like `whisper.rs` (VTT, `pt`). Prints load time, 30 s / 10 s window times,
  server CPU time, and real-time factor and WER on a clip. Needs `FOFOCA_BENCH_WAV` and
  `FOFOCA_BENCH_REF`.
- `w2.py`: two `whisper-server`s on one GPU, concurrent vs sequential.
- `storebench/`: `storebench <meetings dir>` times what the main-thread Tauri commands do;
  `pack <meetings dir>` prints speech and window counts of the after-call per-track step.

`baseline-ui.jsonl` holds the raw baseline runs, and `prototype.patch` the scratch prototype the
A/B numbers came from.
