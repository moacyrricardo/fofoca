# 018 — Per-track transcription during the call

> **Reworked 2026-11-25.** The first version of this spec covered live **and** after-call
> per-track transcription. The after-call part shipped as **020** (`transcript_after`,
> `pipeline/tracks.rs`), so this spec now covers **live only**. The first build (PR #23, not merged,
> branch `moacyrricardo/spec-018-per-track-transcription`) and the slice-queue build that followed
> (019, PR #25) were dropped. What they measured is kept below as context, and decides how this
> spec should be built. **How live audio is cut and scheduled is spec 019.** This spec decides
> *what* live produces; 019 decides *how*.

## Context

**Live is still mixed.** During a call, `Session::transcribe_chunk` (`session.rs`) sends
`audio::mix(mic, sys)` to Whisper. Each returned segment is then labelled You or Call by
`audio::attribute`: the louder track over the segment's time range wins, with the mic needing
≥ 1.2× the call. Whisper cuts at sentences, not at speaker changes, so a line often holds both
people, and the longer or louder speaker takes it. On a real 2-person, 10:38 pt-BR call the live
transcript had **19 You / 78 Call** lines while the two took turns, although the audio is clean (the
mic is 30–800× louder than the call when the user speaks).

**After the call this is already fixed (020).** The saved transcript is rebuilt from each track
separately: speech spans per track (`audio/speech.rs`: `speech_spans`), packed into windows of up
to 30 s (`pack`), transcribed per track (`pipeline/tracks.rs`: `transcribe_track`), and merged by
start (`merge_tracks`). On the same call that took **376.9 s (0.59× the call)** on the MX230 and
gave **67 You / 94 Call** lines. The live transcript is kept as `transcript.live.jsonl` and isn't
shown.

So what's left wrong is **what the user sees while the call is on**: the Record screen's lines, the
live summary (015 Balanced, every 5 min) and anything read live. All of it carries the mixed
labels.

### What the dropped builds measured (real 10:38 call read in place, MX230, large-v3-turbo + VAD, simulated real time)

| Live variant | Requests | Whisper busy | Median delay | Worst | Text done after audio | You / Call |
|---|---|---|---|---|---|---|
| Mixed (today) | 45–56 | **0.86–0.93×** | 10.8–22 s | 63–86 s | 9–13 s | 19 / 78 (guessed) |
| Per track, both tracks cut at the same points (#23) | 73–80 | 1.03–1.20× | 31–33 s | 84–147 s | 31–142 s | 31 / 42 |
| Per track, each track cut at its own pauses, one queue (019, #25) | 79–81 | 1.02–1.06× | 15–17.5 s | 44–52 s | 30–44 s | 32–37 / 47–59 |

Findings that shape this spec:
- **Cost tracks requests, not seconds.** A Whisper request costs about 8–10.5 s on the MX230, of
  which about 4.7 s is fixed. Per-track live sends about 1.4× the requests of mixed, because
  people take turns about 4.5 times a minute and a short "uhum" still costs a request.
- **Shared cuts grow the backlog without bound**: 1.2×, and the text finished 2+ minutes after the
  call ended. **Own cuts per track plus a single queue bound the backlog** (10–33 s, emptying at the
  end), with a median delay of about 17 s, but **stay just above 1.0×**.
- **Joining both tracks in one request with a 1 s silence gap doesn't work.** Whisper's VAD removes
  the gap, so the split point is lost.
- **VAD glues one speaker's separate turns into one line.** Each track is silent while the other
  person talks, VAD drops that silence, and Whisper writes several turns as one line. Cutting each
  track at its own pauses (019) and 020's packing reduce it, but don't remove it.
- **Echo** (synthetic call at −20 dB in the mic): a text rule dropped all 6 echoes, but also dropped
  a real turn glued to one. The level-based "hold back likely echo" in 019 fired 14–21 times on a
  headphone call with no echo at all.
- **Track timing:** a constant 85 ms start lag between the captures, with no drift over 5 minutes.
  One call had an unexplained 2.2 s length difference. That's spec 021.

## Decision

1. **Live lines get their track from the file they were spoken on.** During a call, each track's
   speech is transcribed on its own. `audio::attribute` and the mixed request are removed from the
   live path. Imports are not live and are unaffected (020 already sends them through the per-track
   path).
2. **Reuse 020's per-track building blocks; don't duplicate them.** Speech detection
   (`audio::speech::speech_spans`), the mapping from window time back to recording time (`Window`,
   `Piece`, `map_segment`) and `merge_tracks` are shared by live and after-call. Where live needs a
   streaming variant (spans that grow as audio arrives), it extends `audio/speech.rs` rather than
   adding a second detector.
3. **Cutting and scheduling are spec 019.** Each track is cut at its own pauses, and one Whisper
   worker takes the earliest ready slice. 018 and 019 are built together. 018 without 019 is the
   shared-cut variant, which measured 1.2× with an unbounded backlog, and is **not to be built**.
4. **Lines are read in start order.** Live lines are appended to **`transcript.jsonl`** in arrival
   order, as today (`Store::append_segment`), so the file survives a crash. Lines can arrive out of
   order, so **every reader sorts by start (stable) on read**: `Store::load`,
   `Store::live_transcript`, `Store::source_transcript` and `Store::base_transcript`. The session's
   own `segments` (summary input) insert by start, and so does the live view. The file isn't
   rewritten sorted at Stop, so the same rule covers a crash, 020's step being off, skipped or
   failed, and `transcript use live`. `transcript.live.jsonl` stays 020's write-once snapshot
   (`keep_live`), unchanged.
5. **After the call nothing changes.** 020's step still rebuilds the saved transcript from the whole
   tracks. Live per-track only improves what's shown during the call and in `transcript.live.jsonl`.
   With live already per-track, whether 020's rebuild stays on by default is revisited when this
   ships, not here.
6. **Acceptance: the live cost must fit on the MX230, in every layout and pace it applies to.**
   Decision 1 removes the mixed path everywhere, so the gate covers the configurations users run,
   not one. These four rows must each pass, on the MX230, with `live_transcript` and
   `live_summary` on. With the live summary on, the **layout** sets the devices and
   `live_device` is ignored (`Config::live_devices`), so the rows are named by layout:

   | Row | `layout` | `updates` | Whisper / summary | Summary every | Whisper swapped out |
   |---|---|---|---|---|---|
   | `swap-balanced` | `swap` | Balanced | GPU / GPU | 300 s | yes |
   | `swap-fast` | `swap` | Fast | GPU / GPU | 180 s | yes |
   | `gpu_transcript-balanced` | `gpu_transcript` | Balanced | GPU / CPU | 300 s | no, stays loaded |
   | `gpu_summary-balanced` | `gpu_summary` | Balanced | CPU / GPU | 300 s | no (not on the GPU) |

   The bench builds each row's `Config`, takes devices, pace and swapping **from it**
   (`live_devices()`, `pace()`, `live_swaps()`), and **fails the row** if they differ from the
   table, so a row can't pass on the wrong workload.

   Light sends fewer, longer requests than Balanced and isn't gated separately.
   **GPU memory is unchanged:** live per-track uses the same single Whisper server and model as
   the mixed path, one request at a time, so no layout's VRAM budget (015) moves.

   For each configuration, on the 10:38 call (read in place, counts only), with the automatic summary running, the bench (§4) must
   show, in **both** of two runs (the spread is reported; neither run may fail):
   - **Whisper busy ≤ 1.0×**;
   - a **bounded backlog**: it returns below 30 s at least once in every 5-minute window;
   - **text done ≤ 30 s** after the audio ends;
   - a **median delay** no more than 10 s worse than the mixed run of the same sitting;
   - **labels:** at least as many You lines as that mixed run, and no Call line spanning a You
     turn of ≥ 2 s.

   The metrics are defined in §4; the baseline is always the same-sitting mixed run, never the
   archive's counts. **If 019's design can't meet ≤ 1.0× in any one of the gated configurations, this spec isn't
   shipped.** It goes back
   to a decision instead of landing a live path that falls behind.
7. **Out of scope:** echo removal (020's Known Gaps apply live too, and echo work gets its own spec),
   track alignment (021), and speaker separation live (003 stays after-call only).

## Implementation

### 1. Live path (`session.rs`)

- Replace the mixed `transcribe_chunk` with 019's per-track slices and queue. Each returned segment
  keeps the slice's track; times are mapped back with the same `Window` logic 020 uses.
- Live lines go to `transcript.jsonl` through `append_segment`, in arrival order (crash-safe), per
  Decision 4. In `store.rs`, a `read_segments(path)` helper wraps `read_jsonl` with a stable sort
  by `start`; the four readers in Decision 4 use it. `transcript.live.jsonl` and `keep_live` don't
  change.
- Remove `audio::attribute` and `audio::mix` from the live path. They move into the bench's
  `--mixed` mode (§4), which keeps its own mix and loudness labelling as the baseline.

### 2. Shared code with 020 (`audio/speech.rs`, `pipeline/tracks.rs`)

- Move what both need (span detection, window mapping, `merge_tracks`) into a module both paths
  import. Don't copy it into `session.rs`.
- A streaming span detector (rolling noise floor, as 019 specifies) lives next to `speech_spans`,
  with tests showing both agree on the same complete buffer.

### 3. UI (`app/src/lib/live.svelte.ts`, Record screen)

- Insert incoming lines at their start position (a pure helper in `app/src/lib/` with a test).
  Keep auto-scroll pinned to the bottom unless the user scrolled up.
- `fake.ts`: the fake live session emits one out-of-order pair, so the browser preview shows it.

### 4. Measurement

- `fofoca-cli bench-latency <call.wav> --mic <mic.wav>` gains the per-track live mode (019 defines
  the queue options) and **the live summary as the row's config runs it**, which the dropped builds
  didn't simulate. `--row <name>` selects a Decision 6 row; the bench prints its resolved devices,
  `pace()` and `live_swaps()` and stops if they differ from the table.
  - **Summary timing** follows the session loop: a summary is due when `summary_every_s` (300 s
    Balanced, 180 s Fast) has passed since the last one **and** the transcript has
    `MIN_WORDS_TO_SUMMARIZE` words; it runs before the next request (019 Decision 8). The bench
    reports how many summaries each run made.
  - **Swap cost** is charged only when `live_swaps()` is true: Whisper is unloaded for the summary
    and its reload counts as busy time. `gpu_transcript` keeps Whisper loaded, and the summary runs
    on the CPU alongside it; `gpu_summary` runs Whisper on the CPU, so its request times are the
    CPU's, measured, not scaled.
  - Report the Decision 6 numbers for mixed against per-track in the same sitting, the mixed run
    with the same row's config. Run each row **twice**; both runs must pass, and the bench prints
    both and their spread.
- **Metric definitions** (simulated real time; `T` = the longer track's audio length):
  - **Whisper busy** = (sum of request durations, from send to response + time spent reloading
    Whisper after each summary swap) ÷ `T`. Time Whisper is unloaded for the summary isn't busy
    time; slices wait in the backlog instead.
  - **Backlog** at time *t* = audio seconds of speech that has been captured but whose lines
    haven't been emitted (not yet sliced, open, held, or queued), summed over both tracks, sampled
    every second.
  - **Delay** of a line = the moment its text is emitted − the end time of the slice it came
    from; the median and the worst over all lines.
  - **Text done** = the emission time of the last line − `T`.
  - **You turn** (reference for the label rule), from the two WAVs: a maximal run of mic speech
    (`speech_spans` on `mic.wav`, default `SpeechOpts`) ≥ 2 s long, during which call speech
    (`speech_spans` on `system.wav`) covers < 10 % of the time. **A Call line spans it** when the
    Call line's `[start, end]` covers ≥ 80 % of the turn.
- `--mixed` keeps its own `audio::mix` and loudness labelling (moved out of `session.rs`, §1), so
  the baseline has You/Call labels.

### 5. Tests and checks

- A model-free regression for the original bug: a turn-taking chunk, which the loudness rule
  labelled Call, gives a Call line and a You line.
- An ordering test for out-of-order arrival, plus the UI helper test.
- A store test: `transcript.jsonl` written out of order loads sorted through each of the four
  readers, and lines with equal starts keep file order.
- Checks: `cargo test -p fofoca-core`, `cargo test -p fofoca`,
  `cargo clippy --workspace --all-targets` (no warnings), and in `app/`:
  `npx svelte-check && npm test && npm run build`.
- Hand test: a real call with headphones, Balanced, past the 5-minute summary. Check the labels while
  taking turns, how far the text lags, and that the backlog empties.

## Known Gaps

- **Fitting the MX230 is not proven.** The best measured variant was 1.02–1.06×. 019 lists the
  levers (`--audio-ctx`, a longer minimum slice, which costs label detail). If none fit, the
  options are a smaller live model, or per-track only while Whisper is idle with mixed under
  backlog. Each would be its own decision.
- **Turns glued into one line** still happen within a track when VAD drops the other person's
  turn. Splitting lines at gaps in word timing is a possible follow-up.
- **Echo without headphones** gives You lines that repeat the call, live as after the call (020).
- **Overlapping speech** gives two lines with close starts. There's no interleaving inside a line.

## Review notes

Review of #35 at `c135563` (2026-12-01):
- **S1 (live file and order):** live appends to `transcript.jsonl`; the four store readers
  stable-sort by start on read (`read_segments`), plus a store test. Decision 4, §1, §5.
- **S2 (layouts):** the gate now lists `swap` at Balanced and Fast, `gpu_transcript` at Balanced,
  and CPU live Whisper at Balanced; GPU memory is unchanged. Decision 6.
- **S3 (gate):** both runs must pass, every metric has a formula, the You turn is detected from the
  WAVs, and the baseline is the same-sitting `--mixed` run, which keeps its own mix and labels.
  Decision 6, §4.

Re-review of #35 at `7ccca33` (2026-12-16):
- **S2 (benchmark workload):** the gate names four rows by layout (with the live summary on,
  `live_device` is ignored), and the bench resolves each row's devices, pace and swapping from its
  `Config` and fails a row that doesn't match. Summary timing follows the session's eligibility
  (interval and minimum words), swap cost only where `live_swaps()`. Decision 6, §4.
