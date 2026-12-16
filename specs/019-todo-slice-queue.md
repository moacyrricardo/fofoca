# 019 — Slice queue: each track cut at its own pauses, one Whisper worker

> **Reworked 2026-11-25.** This decides **how** live per-track audio (spec **018**) is cut and
> scheduled. 018 decides **what** live produces; the two are built together. The after-call
> transcript belongs to **020** (`pipeline/tracks.rs`), so this spec no longer touches it, and the
> original §6 ("rebuild through the queue") is gone. A first build (PR #25, branch
> `moacyrricardo/spec-019-slice-queue-build`, not merged) was dropped. Its measurements are kept
> below and shape the Decision.

## Context

Per-track live transcription needs one Whisper request per track that has speech. A request costs
about **8–10.5 s on the MX230, of which about 4.7 s is fixed**, so cost follows the **number of
requests**, not the minutes of audio. People take turns about 4.5 times a minute, and a short
"uhum" still costs a full request.

Measured on the real 10:38 two-person call (read in place, MX230, large-v3-turbo + VAD, simulated
real time, **no summary swaps**; all rows from one sitting except where noted):

| Live variant | Requests | Whisper busy | Median delay | Worst | Text done after audio | You / Call |
|---|---|---|---|---|---|---|
| Mixed (today) | 56 | **0.86×** | 10.8 s | 62.6 s | 9.3 s | guessed |
| Per track, both tracks cut at the same points (018 first build) | 80 | 1.03× | 31.1 s | 84.0 s | 30.8 s | 31 / 42 |
| Slice queue, Balanced, backlog merge at 20 s (spec defaults) | 78 | 1.06× | 23.1 s | 77.8 s | 44.9 s | 35 / 48 |
| **Slice queue, Balanced, backlog merge at 10 s** | 79–81 | **1.05–1.06×** | **17.2–17.5 s** | 44–48 s | 40–44 s | 33–34 / 47–52 |
| … merge gap 6 s | 72 | 1.15× | 20.6 s | 132 s | 100 s | 29 / 46 |
| … `min_s` 6 s | 76 | 1.04× | 17.7 s | 46.9 s | 30.4 s | 35 / 49 |
| … `min_s` 8 s | 73 | 1.01× | 18.2 s | 38.4 s | 25.1 s | 28 / 63 |
| Fast | 80 | 1.05× | 16.0 s | 41.9 s | 36.6 s | 37 / 55 |
| Light | 79 | 1.02× | 15.1 s | 51.9 s | 30.3 s | 32 / 59 |

The 10 s Balanced row was reproduced by an independent second run (1.06×, median 17.2 s).

What this showed:
- **The queue works.** Each track cut at its own pauses, earliest-ready-first, merging when behind:
  the **backlog stays bounded** (10–33 s, empties at the end), unlike shared cuts, whose backlog
  grew without bound. The median delay roughly halves against shared cuts.
- **It doesn't fit the MX230: 1.01–1.06×, never under 1.0×.** The queue sent about as many requests
  as shared cuts (79 vs 80), for two reasons:
  - the **call track's long turns are cut at every pause** once `min_s` is reached, so one long turn
    becomes several requests;
  - slices are merged **only once they're already queued** behind a backlog.
- **Longer merges cost more, not less**: a 6 s merge gap gave 1.15×, because the per-request cost
  also grows with the text.
- **`min_s` trades cost for label detail**: 8 s gave 1.01×, but more Call lines and fewer You lines,
  because short replies glue to the next slice.
- **The benchmark had no summary swaps.** In Balanced the live summary stops Whisper every 5 minutes,
  so the real cost is higher than these numbers.
- **The "hold back likely echo" rule misfired**: 14–21 mic slices held on a headphone call with no
  echo at all, and 2 lines dropped. Echo is out of scope (018, 020), so it isn't part of this spec.
- **Stop drain is wasted work**: after Stop the queue was worked through (30–44 s), then 020's
  after-call step transcribed everything again.

## Decision

1. **One slicer per track.** A slice opens when its track starts speaking and closes at that track's
   own pause: a **raw gap of ≥ `pause_ms` = 400 ms** (4 frames of 100 ms) of non-speech frames,
   counted on the frame classification **before** `speech_spans`' padding and merging (rule in
   Decision 2), between `min_s` and `max_s`, never mid-word (cut at the quietest point in
   the last 3 s at `max_s`). Silence is never sliced. Short speech under `min_s` is held for up to
   `hold_s` and joins the track's next slice.
2. **Speech detection reuses 020's, with one rule stated in `SpeechOpts` terms.** A frame
   (`FRAME`, 100 ms) is speech when its RMS is above `max(min_rms, floor × floor_multiplier)`, as in
   `speech_spans`; the streaming variant keeps a rolling ~30 s floor instead of the whole buffer's.
   - **Slice boundaries** use the raw frames: a gap of ≥ `pause_ms` non-speech frames closes a
     slice. `pause_ms` is a new `SpeechOpts` field (default 400 ms, a whole number of frames).
   - **The speech sent inside a slice** is built from **the same rolling frame decisions** that
     cut it, with `speech_spans`' own span rules (`pad` 300 ms, `merge_gap` 600 ms, `min_span`).
     The floor is **never recomputed on the isolated slice**: a steady turn has almost no quiet
     frames, so the slice's own p10 is a speech frame and the threshold would drop every frame
     (10 s at RMS 0.05 then 400 ms at 0.001: the rolling threshold is 0.004, the slice's own would
     be 0.2). `audio/speech.rs` splits `speech_spans` in two: the frame classification (whole-buffer
     floor for 020, rolling floor here) and `spans_from_frames(&[bool], len, opts)`, the merge, drop
     and pad step both share.
   - A closed slice whose frames give **no span** (only clicks under `min_span`) is dropped, never
     queued, so `Slice.spans` is never empty.
   - `pause_cut` (50 ms windows, 350 ms) is the old mixed loop's and isn't used by the slicer.
   - **The measured rows above used #25's detector** (`has_speech`-style 50 ms windows), which
     isn't in the base. This rule is therefore **unmeasured**; the bench re-runs it before the
     gate.
   It lives in `audio/speech.rs`, not as a second detector.
3. **Per-track `min_s`.** The call track's turns are longer, and cutting them at every pause was the
   main source of extra requests. The call track gets a higher `min_s` than the mic (starting point:
   call = 2 × mic). That keeps short "You" replies separate, which is what labels need, while sending
   fewer call requests.
4. **One queue, one Whisper worker, earliest-ready-first.** A slice is ready once it has closed.
   **Merge when behind**: when more than `backlog_s` = **10 s** of audio is queued, the worker joins
   the next slice with following queued slices **of the same track**, contiguous with gaps ≤ 3 s and
   ≤ 28 s in total. (10 s was measured better than 20 s: same Whisper time, much lower delay.)
5. **Packing like 020, for every request.** A request, single slice or merged, carries only the
   slices' **speech spans**, joined the way 020's `pack` joins spans (short joints, not the real
   gaps), and is mapped back with 020's `Window`/`Piece` logic. So:
   - a slice's inner pauses are **not** sent as audio. A call slice held open across a short You
     turn has a joint there, and `map_segment` splits a line that crosses a joint, so no Call line
     spans the You turn;
   - a held "uhum" that joins a turn up to `hold_s` later is one more span, not `hold_s` of
     silence;
   - **the 28 s counts packed audio** (spans + joints). "Gaps ≤ 3 s" in Decision 4 is measured
     between one slice's last span end and the next slice's first span start, in track time.
6. **Lines are placed by start time**, as 018 Decision 4 specifies. Live lines are appended to
   **`transcript.jsonl`** in arrival order, and these readers stable-sort by start on read:
   `Store::load`, `Store::live_transcript`, `Store::source_transcript`, `Store::base_transcript`.
   The session's `segments` (the live summary's input) and the live view insert by start.
   `transcript.live.jsonl` stays 020's write-once snapshot.
7. **Context**: each request's prompt is the last 200 characters of the live transcript before that
   slice's start, from both tracks.
8. **The live summary runs on schedule.** A due summary (automatic or "Summarize now") runs before
   the next request, not when the queue is empty. With Whisper near real time, "empty" can mean the
   end of the call.
9. **Recording pause** closes all open and held slices. Nothing joins across a pause.
10. **No stop drain when 020's step will run.** On Stop, if `transcript_after` is on (or the meeting
    is record-only), queued and open slices are discarded. 020's step transcribes the whole tracks
    anyway. With the step off, the queue is worked through as today.
11. **Acceptance is 018 Decision 6, not restated here.** The gated configurations, the pass rule
    (both runs), the metric definitions, the You-turn reference and the same-sitting mixed
    baseline are all defined there and in 018 §4. **If it doesn't fit, 018 + 019 don't ship**; the
    result goes back to the user as a decision (see Known Gaps).

## Implementation

### 1. Slicer (`slicer.rs`, streaming spans in `audio/speech.rs`)

```rust
pub struct Slice {
    pub track: Track,
    pub start_s: f64, pub end_s: f64,   // track time of the slice
    pub samples: Vec<i16>,              // start_s..end_s, contiguous
    pub spans: Vec<Span>,               // speech spans in `samples` (Decision 2), never empty
}
/// What the worker sends: one window of one track's packed slices (020's `pack`).
pub struct Request {
    pub track: Track,
    pub window: Window,      // 020's packed audio (spans + joints, ≤ 28 s) and its pieces
    pub base_s: f64,         // track time of sample 0 of the buffer the pieces' `src` index
    pub slices: Vec<(f64, f64)>, // the (start_s, end_s) of the slices the pack covers
    pub part: (usize, usize),    // (index, count) of this window in that pack
}
pub struct SlicerConfig { pub min_s: f64, pub max_s: f64, pub hold_s: f64, pub pause_ms: u32 }
impl Slicer {
    pub fn new(track: Track, cfg: SlicerConfig) -> Self;
    pub fn push(&mut self, t_s: f64, samples: &[i16]) -> Vec<Slice>; // slices that became ready
    pub fn finish(&mut self) -> Vec<Slice>;                          // close open + held
}
```
- Profiles (015 "Live updates"; mic values; call `min_s` = 2 × mic, capped at `max_s / 2`):

  | Updates | mic `min_s` | `max_s` | `hold_s` |
  |---|---|---|---|
  | Fast | 3 | 12 | 8 |
  | Balanced | 4 | 20 | 15 |
  | Light | 6 | 28 | 25 |

  `Custom` maps its chunk length to `max_s`, with Balanced's `min_s` / `hold_s` capped at half and
  three quarters of it.
- **Agreement test:** on a complete synthetic buffer with **stationary** noise (so the rolling and
  whole-buffer floors are equal) plus speech bursts, the streaming detector's spans equal
  `speech_spans`' spans, with each edge within one frame (100 ms). A gap of 3 frames doesn't close
  a slice; a gap of 4 does.
- **Steady-turn test:** 30 s of quiet (RMS 0.001), then a 10 s turn at RMS 0.05, then 400 ms at
  0.001. The turn gives one slice whose spans cover the whole turn (within one frame each edge),
  though under 10% of the slice is quiet. The same test asserts that `speech_spans` on the
  isolated slice returns no span, so it shows why spans reuse the rolling decisions.
- Unit tests (synthetic): one 10 s turn → 1 slice; 3 turns with 1 s pauses → 3; a 40 s monologue at
  `max_s` 20 → 2–3 slices cut at quiet points; a 0.5 s "uhum" before a turn 5 s later → merged; a
  lone "uhum" → queued after `hold_s`; silence → none; `finish()` flushes; a pause closes everything.

### 2. Queue and worker (`queue.rs`, `session.rs`)

```rust
impl SliceQueue {
    pub fn push(&mut self, s: Slice);
    pub fn next(&mut self) -> Option<Request>; // earliest-start ready slice, merged per Decision 4–5
    pub fn queued_s(&self) -> f64;
}
```
- The worker sends one request at a time and maps lines back with 020's window mapping: a line
  at window time `t` is at track time `base_s + window.to_source(t)`.
- **A pack can give several windows.** `pack` aims each window at 27 s under a 28 s cap, so a full
  28 s Light slice needs 27 s + 1 s joint + the ~1 s tail, which is over 28 s: two windows. A
  Custom `max_s` above 28 s always gives several. `next()` handles this so no window is lost:
  - it chooses the slice group (Decision 4), lays it out as **one buffer** from the first slice's
    start to the last one's end, with the gaps between merged slices (≤ 3 s, never inside a span)
    filled with zeros, shifts every span into that buffer, and calls `pack` once. `base_s` is the
    first slice's `start_s`, so every piece's `src` maps to the original track time;
  - it returns the first window and keeps the rest, in source order, as **pending requests** at
    the head of the queue. The next calls return those before choosing any new slice, so one
    pack's windows go out back to back, each with its own `part`;
  - the slices **retire when they are packed** (they leave the queue), and `queued_s` counts the
    pending windows' packed audio instead, so the backlog and `Status.backlog_s` stay honest
    until the last window is sent;
  - each window's prompt is the last 200 characters before **its** first piece (Decision 7), so
    the second window's prompt includes the first window's lines.
- Summary scheduling per Decision 8. Stop behaviour per Decision 10.
- `Status.backlog_s` = audio not yet sliced + queued + open + held (the field the UI already shows).
- Tests (Whisper as a closure): earliest-start-first; a later-finishing, earlier-starting call slice
  still lands in place; merging only above `backlog_s` and only within one track; merged gaps and
  total respected; mapping back across joints; a due summary runs before the next request.
  Plus: a single slice with an inner 2 s pause is sent packed (shorter than the slice), and a line
  across that joint comes back as two lines; the 28 s limit counts packed audio, so three 12 s
  slices with long gaps merge into ≤ 28 s of audio, not 36 s.
  Plus, for several windows: a full 28 s Light slice of continuous speech gives two requests
  (`part` 0/2 and 1/2) whose pieces cover the whole slice, each line mapped to its original
  track time, and the queue is empty only after the second; a 45 s Custom slice (`max_s` 45)
  gives two windows the same way; a merged pack with a zero-filled 2 s gap maps lines after the
  gap to their real track time; `queued_s` drops only by what each window sent.

### 3. Order (`store.rs`, UI)

- `transcript.jsonl` keeps arrival order (crash-safe); `store.rs`'s `read_segments` helper (018 §1)
  sorts for the four readers in Decision 6. **Store test:** an out-of-order `transcript.jsonl`
  loads sorted through each reader, equal starts keeping file order.
- UI: a pure `insertByStart` helper in `app/src/lib/` with a test, used by the live view.
  `fake.ts` emits one out-of-order pair.

### 4. Benchmark (`fofoca-cli bench-latency`)

- `bench-latency <call.wav> --mic <mic.wav> --queue [--updates …] [--backlog S] [--min-s S]
  [--call-min-s S] [--mixed] [--row <name>]`, with the live summary run **as the row's config
  runs it**: 018 Decision 6 names the rows, and 018 §4 fixes the summary timing, the swap cost
  (only where `live_swaps()`, using the summary model's measured load and unload time on the
  MX230) and the check that each row's resolved devices and pace match.
- `--mixed` keeps its own `audio::mix` and loudness labelling (moved there from `session.rs` by
  018 §1), so the baseline has You/Call labels.
- Report 018 Decision 6's columns, with its metric definitions, plus queue stats: slices per track, merged requests, and the
  backlog every minute. Two runs per configuration, mixed in the same sitting.
- Counts and timings only. No transcript text from real meetings anywhere.

### 5. Checks

`cargo test -p fofoca-core`, `cargo test -p fofoca`, `cargo clippy --workspace --all-targets` (no
warnings), and in `app/`: `npx svelte-check && npm test && npm run build`.

## Known Gaps

- **≤ 1.0× is not proven.** The best measured variant was 1.01× without summary swaps. Levers, in
  the order to try:
  1. per-track `min_s` (Decision 3, new and unmeasured);
  2. Whisper's `--audio-ctx` sized to short slices, which trades accuracy for a smaller encoder pass;
  3. a longer Balanced `min_s` (8 s gave 1.01× but fewer You lines).

  If none fit, the remaining choices are a smaller live model, or per-track only while Whisper is
  idle with mixed under backlog. Each is a decision for the user, not something to slip in.
- **Turns glued into one line** within a track (VAD drops the other person's turn) remain. The cuts
  reduce it; splitting lines at word-time gaps is a follow-up.
- **Lines appear out of order** for a few seconds before settling. That's intended.
- **Overlapping speech** gives two lines with close starts.
- **Echo**, **track alignment (021)** and **live speaker separation** are out of scope.
- The thresholds were tuned on one call; more calls may move them.

## Review notes

Review of #24 at `28003fe` (2026-12-01):
- **S1 (pause rule):** one rule in `SpeechOpts` terms. Slices close at a raw gap of ≥ `pause_ms`
  (400 ms) before padding and merging; spans inside a slice are `speech_spans`' own. The measured
  rows used #25's detector, so this rule is unmeasured. Agreement test defined. Decisions 1–2, §1.
- **S2 (ordering):** `transcript.jsonl` and the four sorting readers are named, matching 018
  Decision 4, with a store test. Decision 6, §3.
- **S3 (gate):** Decision 11 now refers to 018 Decision 6 instead of restating it; `--mixed`
  keeps its own mix and labels. §4.
- **S4 (`Slice`):** slices carry their speech spans; every request is packed from spans (inner
  pauses aren't sent, and a line across a joint splits); the 28 s counts packed audio; `Request`
  is defined. Decision 5, §1–§2.

Re-review of #24 at `ea0e465` (2026-12-16):
- **S1 (steady turn):** a slice's spans come from the rolling frame decisions that cut it, never a
  floor recomputed on the slice; `spans_from_frames` is shared with `speech_spans`; an empty slice
  is dropped; steady-turn test added. Decision 2, §1.
- **S4 (several windows):** `next()` packs a slice group once over one track-time buffer
  (`base_s`), returns the first window and keeps the rest as pending requests served first, with
  `part`; slices retire when packed and `queued_s` counts pending windows. Tests for a full Light
  slice, a long Custom slice and a merged gap. §1–§2.
- **018's S2 (bench rows):** §4 no longer says "a swap every 5 min at Balanced"; it follows 018
  Decision 6's named rows and 018 §4's summary timing and swap cost. §4.

