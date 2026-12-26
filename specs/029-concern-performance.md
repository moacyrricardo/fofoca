# 029 — Performance: a 4× more fluid and faster app, with nothing removed

## Problem

The goal: "make the app 4x fluid and performático, without changing/removing experience/features".
This concern turns that goal into numbers, measures today's app, ranks the bottlenecks, and lists
fixes that keep every feature and screen as it is. It decides nothing. The fixes become specs
once chosen.

Two kinds of slowness matter here:

- **Fluid**: the UI answers within one frame or a blink. Targets:
  - a tap (open a meeting, switch tab, back) is painted in **≤ 100 ms**;
  - a new live line or status tick costs **≤ 16 ms** of main-thread work, *however long the
    meeting is*;
  - scrolling and replay hold **≥ 55 fps**;
  - the UI is never starved of CPU while models run.
- **Performático**: the machine work is quick. Measured as:
  - time from **Stop** (or Import) to a meeting that is **ready**, as a fraction of its length;
  - model load and swap times;
  - CPU and memory while recording;
  - startup time.

"4×" is read per metric against the baseline below. Where 4× is out of reach without changing
results (the transcript text, speakers or notes), this concern says so instead of trading quality
for speed.

## How it was measured

Everything ran on the reference laptop (i7-10510U, 4 cores / 8 threads, MX230 2 GB). Other
sessions shared the machine the whole time, with a 1-minute load average of 6–8 during the
baseline and 10–40 later. So every result records its load, the A/B runs interleave baseline and
prototype back to back, and medians are reported. The harness, raw baseline runs and the
prototype patch are in `029-assets/bench/` (see its README).

- **UI, in WebKitGTK 4.1 (2.52.6)**, the engine the app ships on Linux. It is driven from Python
  with a stand-in for Tauri's IPC that serves **invented** meetings shaped like real ones. Shape
  taken from counts of the real folder only: ~11 words per line with word timings, ~12.5
  lines/min, 920 B of JSON per line; the longest real meeting is 98 min / 1,689 lines. Sizes
  tested: 400 lines (median meeting), 1,700 (longest today) and 3,400 (a 3-hour call). Numbers are
  **main-thread work per interaction** (script + forced layout). The display was idle, so
  WebKitGTK got no frame callbacks: **WebKitGTK frame rates are not measured.**
- **UI, in headless Chromium 159**, as a second engine and for frame rates and CPU profiles.
  **Chromium is not what ships**; its numbers are a reference only.
- **Core**: real `whisper-server` (Vulkan, large-v3-turbo q5_0) started and called exactly as
  `servers.rs`/`whisper.rs` do, on the 75 s pt-BR clip of spec 001. Store timings come from a
  release build calling `fofoca-core` on the real meetings folder, read in place. Packing counts
  come from the 9 real recordings that still have audio, read in place. Only timings, counts and
  sizes were printed.
- **The real app**: a 60 s passive sample of `/proc` while the installed 0.2.0 was recording.
  Process stats only.

The baseline below was measured on **0.2.0** (3e939c5). Main then moved to **0.4.0** (6d1c39c), with
replay fixes, mic speaker separation (025), screenshots in the transcript (027) and track alignment
(021). The UI numbers those changes could move were measured again on 0.4.0, interleaved with
0.2.0 (see "Re-check on 0.4.0"). The model numbers weren't: 0.4.0 doesn't change how Whisper is
started or called.

## Baseline

### UI

Main-thread work per interaction, median of 3 runs (live: 2). WebKitGTK unless marked.

| Interaction | 400 lines | 1,700 lines | 3,400 lines | Chromium, 1,700 |
|---|---|---|---|---|
| Open a meeting (Summary tab), first time | 642 ms | 642 ms | 678 ms | 85 ms |
| Open a meeting again | 6–20 ms | | | |
| Summary → Transcript tab | 220 ms | **417 ms** | **975 ms** | 642 ms |
| Summary → Transcript, second time | 86 ms | 347 ms | 945 ms | 386 ms |
| Speakers tab | 85 ms | 101 ms | 164 ms | 27 ms |
| **Live: one new line** (at that many lines) | 8.5 ms | **86 ms** | **259 ms** | 92 ms |
| Live: one status tick (4 per second) | 1–2 ms | 1–2 ms | 1–2 ms | 1.7 ms |

| Meetings list | 54 meetings | 500 meetings |
|---|---|---|
| Back to the list | 30 ms | 233 ms |
| First list after loading the page | 1,923 ms (Chromium 595) | 1,832 ms |
| Label filter click | 7 ms | 8 ms |

Chromium frame rates: replay holds 60 fps at every size. Scrolling holds 60 fps up to 1,700 lines
and 59.5 at 3,400. With 3,400 live lines and status ticks, 52 fps with 3 frames over 33 ms in
3 s. Clicking a line to seek takes 9–37 ms. JS heap is 47 MB at 1,700 lines and 58 MB at 3,400.

### Backend commands

Release build, real folder, warm disk cache. Most commands are sync, so in Tauri 2 they run on the
main thread.

| Command | Time |
|---|---|
| `list_meetings` (54) | 0.8 ms |
| `known_labels` | 0.9 ms |
| `list_tasks` | 1.3 ms |
| `storage` | 0.2 ms after the list |
| `get_meeting`, biggest file (1,250 lines) | 14.4 ms load + 4.6 ms to JSON |

That `get_meeting` payload is **1.26 MB, 86% of it per-word timings** (14.8k objects). The UI reads
words only for the line being replayed.

### Models

`whisper-server` on the MX230, app flags, load average 10–17:

| | 30 s window | 10 s window | 75 s clip | Load | Server CPU per 30 s window |
|---|---|---|---|---|---|
| App flags (flash attention on) | **18.0 s** | 8.7 s | **0.59× real time** | 1.2–2.0 s | 4.2 s |
| No temperature fallback (`-nf`) | 17.8 s | 8.6 s | 0.58× | | |
| 2 CPU threads (`-t 2`) | 17.8 s | 8.7 s | 0.59× | | 4.35 s |
| Flash attention off | 22.1 s | 11.1 s | 0.74× | 4.8 s | |
| Two servers sharing the GPU, concurrent | 0.99× the throughput of one (VRAM 1,624 MiB) | | | | |
| CPU only, 4 threads | slower than ~5× real time (stopped after 11 min) | | | | |

WER on the clip was 12.2% in every variant (this script's normalization; for comparing variants
only).

A window costs about **4 s fixed** (the encoder always runs on 30 s) **plus 0.47 s per second of
audio** (the decoder). The GPU is saturated: a second server adds nothing.

**After-call per-track step (spec 020)** on the 9 real recordings with audio:

- 20,471 s of track audio, of which 9,257 s is speech (45%);
- 427 windows averaging 24.4 s of 30, so **81% full**;
- at ~15.4 s per window, that is **≈ 0.65–0.75× of the meeting's length**, i.e. 30–40 min of
  waiting after a 50-min call.

Spec 020 measured 0.59× (376.9 s for 638 s). From earlier specs, not re-measured: speakers
≈ 0.015× real time (022); LLM swap on the GPU ~3 s (001); LLM load on the CPU 57 s cold / ~5 s
warm (015); checked notes 32 s for the 75 s clip (005).

### The real app while recording

60 s sample of the installed 0.2.0 during a real call (load ~39 from other work, so shares are an
upper bound):

- **CPU: 1.6 cores in total.** whisper-server 121% (GPU inference plus the Silero VAD); the
  webview **24%**; the Rust app **15%**; both `pw-record`s 1.6% together.
- **Memory (RSS):** app 275 MiB, web process 260 MiB, network process 57 MiB, whisper-server
  263 MiB (plus 821 MiB of VRAM).

### Re-check on 0.4.0

Interleaved runs on 1,700 lines, 3 rounds, load 4–14 (raw runs in
`029-assets/bench/recheck-0.4.0.jsonl`, script `ab.sh`). Medians; ranges are wide under this load,
so differences under ~20% are noise. *O* = 0.2.0, *M* = 0.4.0 (main, 6d1c39c), *B* = 0.4.0 with
`prototype.patch` and the font + grid CSS, *C* = *B* plus `content-visibility` on transcript lines.

| Interaction | O | M | B | C |
|---|---|---|---|---|
| WK: open a meeting, first time | 836 ms | 1,060 ms | **291 ms** | 360 ms |
| WK: Summary → Transcript | 593 ms | 888 ms | 863 ms | 668 ms |
| WK: live new line at 1,715 lines | 159 ms | 123 ms | 124 ms | 122 ms |
| WK: live new line, + `contain: strict` (3 more pairs) | | 102 ms | **43 ms** | |
| Chromium: Summary → Transcript | 1,214 ms | 1,337 ms | 1,524 ms | **639 ms** |
| Chromium: Summary → Transcript, again | 682 ms | 780 ms | 754 ms | **212 ms** |
| Chromium: live new line at 1,715 lines | 102 ms | 109 ms | **14 ms** | 28 ms |
| Chromium: replay | 58 fps | **47 fps** | 59 fps | 60 fps |
| Chromium: fast scroll | 53 fps | 49 fps | 52 fps | **26 fps** |
| Chromium: JS heap with the transcript open | 30 MB | 50 MB | 29 MB | 41 MB |

What changed with 0.4.0:

- **The meeting page: no slowdown that survives a closer look.** In these rounds 0.4.0 looked
  10–50% slower than 0.2.0, with a larger heap and 47 fps replay. Follow-up pairs on unminified
  builds at matched load (Chromium, 3 + 3 rounds) didn't hold that up. First open, the first
  Transcript switch and replay were the same within noise. The second Transcript switch was
  30–45% slower in one set of 3 pairs and not in the next. CPU profiles of the two versions show the same
  hot spots: Svelte building the 1,700 lines, then the engine's layout and style. Removing
  0.4.0's per-line additions one at a time (the screenshot slot before each line, the speaker
  list passed to each line's name and colour) moved nothing beyond noise. So the larger
  numbers in the table above are mostly machine load. Any real cost of 0.4.0 is below what this
  harness resolves on a shared machine. The harness serves no screenshots, so a meeting
  *with* screenshot rows is **not measured**.
- **Live is unchanged**: `Live.svelte` didn't change, and the numbers agree.
- **The backend is unchanged**: `get_meeting` on the biggest real meeting is 6.5 ms load + 3.3 ms
  to JSON, the same 1.26 MB payload; `list_meetings` 0.4 ms for 64 meetings.
- A single Chromium run before these rounds showed the Transcript tab at 1.5 s and scrolling at
  34 fps on 0.4.0. That was load: the interleaved runs don't show it.

## Bottlenecks, ranked by impact

1. **Waiting after the call.** The per-track Whisper pass takes 0.6–0.75× of the meeting's length,
   and speakers and notes then run after it. It's the longest wait in the app. The cost is the
   Whisper **decoder on a saturated GPU**. Ruled out by measurement: temperature fallback, CPU
   threads, a second GPU server, a CPU worker, and packing (windows are already 81% full; at most
   ~6% to gain). Flash attention is already on.
2. **The live transcript slows down as the meeting goes on.** A new line costs 8 ms at the start,
   86 ms at 1,700 lines and 259 ms at 3,400 (WebKitGTK). Chromium shows the same curve. Profile:
   about half the time is one line, the auto-scroll effect in `Live.svelte`
   (`scrollTop = scrollHeight`). Reading `scrollHeight` forces a synchronous layout, and the
   layout is O(lines) because the screen's grid uses `1fr` tracks and an implicit `auto` row. The
   engine then sizes the transcript card from its content, measuring every line. `pausesBefore`
   reading `segments.length` (so every line's block re-runs on each push) is ~1%, not the cause.
3. **Long transcripts open slowly.** Summary → Transcript costs 417 ms at 1,700 lines and 975 ms
   at 3,400 (WebKitGTK), mostly layout of every line. The script part is Svelte's deep `$state`
   proxies over the whole meeting.
4. **First paint of each screen in WebKitGTK.** Opening the first meeting costs ~600 ms of layout
   whatever its length; opening it again costs 6–20 ms. The cause is the font stack. None of
   `Nunito`, `Quicksand`, `ui-rounded`, `SF Pro Rounded` and `Varela Round` is installed, so
   WebKitGTK walks them through fontconfig for every new weight and size before landing on the
   system font. Bisecting by hiding regions spreads the cost over the whole page, and a stack that
   resolves at once removes it. The same walk explains most of the Meetings list's 1.9 s first
   render (Chromium: 0.6 s).
5. **CPU while recording.** 1.6 cores on a 4-core laptop. The webview's 24% and the app's 15% are
   a lot for a timer, two meters and a growing list. The model servers run at normal priority, so
   during a summary on the CPU (`gpu_transcript` layout, 4 threads) they compete with the UI.
   Needs a profile on a quiet machine before any claim.
6. **Long meeting lists.** Back to the list is 30 ms at 54 meetings but 233 ms at 500, linear.
   Not felt today.
7. **Sync commands on the main thread.** At most ~20 ms with a warm cache. Cheap insurance against
   a cold cache or a slow disk, not a felt problem.

Not bottlenecks (on 0.2.0): replay and scrolling (60 fps), clicking a line to seek, label
filtering, the bundle (171 kB JS, 61 kB gzipped; 212 kB / 75 kB on 0.4.0).

## Candidate fixes

Each one keeps every feature, screen and result as they are. Numbers marked *A/B* come from the
interleaved prototype runs (load 10–16). The prototype is `029-assets/bench/prototype.patch`
plus the CSS listed at its end.

### UI

- **F1 — Bundle the rounded font.** Decided: ship the first family of the `--font` stack (Nunito,
  SIL Open Font License) with the app, declared with `@font-face`, so WebKit resolves it in one
  lookup and every machine shows the intended design. On machines without it, which today fall
  back to the system font, the look changes to the designed one. Weights, file format and size are
  for the F1 spec. Measured with a stack that resolves at once (the system font): the first
  meeting open drops from **600 → 75–93 ms** (6.5–8×). The first Meetings render drops from
  **1,923 → 607 ms** (3.2×). Speakers tab 101 → 40 ms.
- **F2 — Live: stop measuring every line on each new one.**
  - `minmax(0, 1fr)` grid tracks and a `minmax(0, 1fr)` row in `Live.svelte`. Text wraps
    exactly as before.
  - `contain: strict` on the transcript card, so it's a layout boundary.
  - Pause markers computed per line (`pausesBetween(prev.start, seg.start)`) instead of from
    `segments.length`.

  A/B at 1,700 lines:
  - Chromium **157 → 15 ms** per new line (10×), and live frames 53 → 59 fps;
  - WebKitGTK 254 → 134–174 ms with the grid and markers, and **49–58 ms** with `contain: strict`
    as well. The cross-run comparison suggested ≈ 4–5×, but **interleaved on 0.4.0 it is
    102 → 43 ms (2.4×)**, and the grid alone gained nothing there.

  The bar is ≤ 16 ms at any length. In WebKitGTK that likely also needs the auto-scroll to stop
  reading `scrollHeight` (e.g. keep a sentinel scrolled into view, or `overflow-anchor`).
  Unverified: in the loaded runs a status tick in WebKitGTK cost 40–100 ms at 1,700 lines (1–2 ms
  in the quiet baseline). This needs a profile on a real display.
- **F3 — The meeting page without deep proxies.** `$state.raw` for the loaded meeting (its one
  in-place edit, the optimistic labels, becomes a reassignment). Line-local pause markers as in
  F2.
- **F4 — Skip layout of off-screen transcript lines.** `content-visibility: auto` with an
  intrinsic size on the meeting page's lines; they stay in the DOM, so `scrollIntoView`, follow
  and click-to-seek keep working.

  Measured:
  - interleaved on 0.4.0: Chromium **1,337 → 639 ms** (2.1×), and 780 → 212 ms the second time;
    WebKitGTK 888 → 668 ms (1.3×); Chromium fast scroll 49 → 26 fps;
  - WebKitGTK quiet run, stock code: Summary → Transcript **417 → 214 ms** (1.9×);
  - A/B with F1 + F3 in Chromium: **1,950 → 470 ms** (4.2×);
  - WebKitGTK under load: 928 → 685 ms (1.35×).

  Cost: Chromium's fast-jump scroll test fell to 17 fps at 1,700 lines, and in Live it made
  things worse. So it goes on the meeting page only, and only after checking scroll on a real
  WebKitGTK display.
- **F5 — Load word timings only when replay needs them** (decided, option B). A meeting opens with
  each line's text and times but no word timings. When replay starts, the word timings of the
  visible lines load, and more as the playing line moves, so the highlight is exactly as precise
  as today. Interpolation (`wordTimes`) is never used in place of real word times. The payload falls from
  1.26 MB to 0.18 MB at 1,250 lines, with less to parse and proxy. It changes the `get_meeting`
  contract and adds a command for a range of lines' words. Export and the CLI read the store
  directly and are unaffected.
- **F6 — Long meeting lists**: `content-visibility` on list items, or keep the list mounted
  between visits. Not measured yet; low priority.
- **F7 — Async commands**: mark the sync store commands `#[tauri::command(async)]`. Invisible;
  insurance only.

### Core

- **C1 — Run speakers alongside Whisper.** Diarization needs only `system.wav`; only the final
  `speakers::assign` needs the transcript. Running the separation on the CPU while Whisper holds
  the GPU takes it off the critical path: ~45 s after a 50-min call, about 2% of the wait. This
  belongs in spec 028's scheduler (PR #54), as a split of its `speakers` step into "turns"
  (audio) and "assign" (transcript).
- **C2 — Do the per-track work during the call.** The only path measured or modelled here that
  can cut the wait after the call by 4× or more on the MX230. The GPU is idle in record-only mode
  and ~40% idle at Light (a 30 s chunk takes ~18 s). At Fast and Balanced the short adaptive
  chunks keep it nearly busy (an 8 s chunk costs ~7.7 s), so the gain there is small. Done windows don't need doing again
  after Stop; only the tail does. This is the territory of specs 018/019 (live per-track, slice
  queue) and 028 (scheduler). The rule must be that live chunks always go first, so live latency
  doesn't change. Needs a simulation on the real recordings' packing (as above) before a spec.
- **C3 — Try Whisper's CUDA backend on the MX230.** Never measured: only Vulkan was ever built,
  and the CUDA toolkit isn't installed here. The decoder is the cost, and on NVIDIA it may run
  faster under CUDA. Packaging cost: the setup script builds Vulkan from source today. Measure
  before deciding.
- **C4 — Try `large-v3-turbo` q8_0 instead of q5_0.** Same or better accuracy. On the MX230's
  64-bit memory, the cheaper dequantisation may or may not beat the larger reads. Not measured
  (needs the ~0.9 GB model).
- **C5 — Model servers at a lower CPU priority** (`nice` in `servers.rs`). Same throughput when
  the machine is idle; the UI wins under contention. Measure the webview's and app's own CPU on a
  quiet machine first: the app's 15% (ticker and buffer scans) and the webview's 24% (meters,
  ticks) may have cheaper causes.
- **C6 — Warm the CPU summary model's file at startup** when the layout runs the LLM on the CPU.
  It reads the GGUF into the page cache in the background, so the first summary skips the 57 s
  cold load (spec 015). It uses memory that the OS can reclaim.

## Where 4× is and isn't realistic

| Metric | Baseline | Realistic | Basis |
|---|---|---|---|
| Live new line at 1,700 lines | 86 ms (WK), 92 ms (Chromium) | **≥ 4×, if WebKitGTK also stops reading `scrollHeight`** | F2: 8–10× in Chromium (A/B); 2.4× in WebKitGTK (A/B on 0.4.0) |
| First open of a meeting / first screen render (WK) | 600 ms / 1.9 s | **~4× / ~3×** | F1: 6.5–8× on 0.2.0 (quiet), 3.6× A/B on 0.4.0 under load |
| Transcript tab at 1,700–3,400 lines | 417–975 ms (WK) | **~2× proven, 4× likely only with windowing** | F3 + F4: 2.1–4.2× Chromium, 1.3–1.9× WebKitGTK |
| Replay, scroll, seek, filter, backend commands | already within target | n/a | measured |
| **Wait after the call** | 0.6–0.75× of meeting length | **not 4× with today's engine**: ~1.02× from C1; **4×+ only with C2** (and maybe C3) | GPU saturated; every flag tried is neutral |
| CPU while recording | 1.6 cores | target is "UI never starved", not 4× | needs a quiet profile |
| Startup | not measured on the real binary | the WebKitGTK first render goes ~3× faster with F1 | |

A literal 4× in the "Transcript tab" row likely needs **windowing** (rendering only the lines
near the viewport). It risks the experience: text selection across many lines, follow during
replay, jumping to a cited time. It's listed as an option, not a recommendation.

## Overlap with open work

- **Merged since the baseline**: #48 (spec 025), #52 (spec 027) and #60/#61 (replay, spec 021).
  F2–F5 now apply to 0.4.0's `MeetingView.svelte`, which also renders screenshot rows inside the
  transcript; `prototype.patch` was refreshed to apply on 0.4.0.
- **#54 (spec 028, scheduler)** replaces `jobs.rs` and moves the after-call chain out of
  `session.rs`. C1, C2 and C6 belong inside it, not as a parallel rewrite. It also edits
  `MeetingView.svelte`, `Meetings.svelte`, `App.svelte`, `servers.rs` and `pipeline/tracks.rs`.
- **Specs 018 / 019** (todo; PRs #35 and #24): C2 depends on them.

## Not measured yet

- WebKitGTK frame rates (no frame callbacks on the idle display), including scrolling with F4.
- 0.4.0's screenshot rows in the transcript (the harness serves none).
- App cold start and idle memory of a fresh instance: the user's app was in use, and a second
  instance wasn't started.
- Fresh LLM load and notes timings: the GPU was in use by a real recording. Earlier specs'
  numbers are cited instead.
- CUDA backend (C3), q8_0 model (C4), cold disk cache, and the webview's and app's own CPU
  breakdown while recording on a quiet machine.

## Decisions so far

- **F1 bundles the rounded font** (the user's choice over keeping the system font where the rounded
  ones are missing).
- **The harness lives in the repo, in `029-assets/bench/`**, so each fix's spec proves its number
  the same way.
- **F5 loads word timings only when needed** (option B): a meeting opens with text and line times;
  the word timings of the visible lines load when replay starts, so the highlight stays exactly as
  precise as today.

## Open questions

1. Which fixes go first? Suggested order: F1 + F2 (biggest felt win, small CSS/JS changes), then
   F3 + F4 (after a real-display scroll check), then C1 inside 028. C2 waits for 018/019.
2. C3 needs the CUDA toolkit to build. Worth installing it to measure? Waits on the spec-028
   live check.
