Status: todo
Branch: —

# 021 — Keep the mic and call tracks on one timeline

## Context

Each meeting records two tracks with two separate `pw-record` processes (`capture.rs`, started one
after the other in `session.rs`): `mic.wav` and `system.wav`. Everything that joins the two by time
assumes they share t = 0 and run at the same rate:
- the live You/Call guess;
- replay's re-sync (014);
- the after-call per-track transcript, **shipped as 020**: `pipeline/tracks.rs` `merge_tracks` joins
  each track's lines by their own recorded times, and 020's Known Gaps point here for alignment;
- live per-track transcription (**018 + 019**, todo), which places lines from both tracks by start
  time as they arrive.

Three measurements disagree on how far apart the tracks are:

- **Start lag: 85 ms, constant.** Two captures started with `capture.rs`'s own arguments (audio
  discarded) showed the call track starting 84–85 ms after the mic. It stayed constant over 5
  minutes, with no drift. That's harmless for joining lines, but it's a systematic offset.
- **A 2.2 s length difference, cause unknown.** On a real 10:38 call, `mic.wav` is 636.0 s and
  `system.wav` 638.2 s. That recording can't show the cause: the two people took turns with no
  bleed between tracks, so there is no shared sound to line them up on. The possible causes look
  different:
  - **Late start** of one capture (constant offset): lines near turn changes are misordered by up to
    2.2 s.
  - **Drift or dropped samples** (an offset growing over time): late in a long call the tracks are
    far apart.
  - **Different stop time** (one capture ends later; offset ≈ 0 throughout): harmless.
- **Survey of the kept recordings (2026-11-26): the mic track is short, by up to 73 s.** WAV
  lengths of the 8 meetings that still have both tracks were read in place (numbers only). None of
  them was paused. In 6 of 8, `mic.wav` is shorter than `system.wav`, by 0.9–73.3 s, which is
  0.5–6.1 % of the call (for example 73.3 s short on a 47.8-minute call, and 27.6 s on a 7.5-minute
  one). One is 4.1 s longer, and one is equal. The meeting's `duration_s` always equals the longer
  track, because the session's clock (`offset_s`) advances by the longer track's chunk.
  - Gaps this large aren't a start lag or a stop difference. They point to **samples the mic
    capture never delivered** (drops or stalls), at rates that vary from meeting to meeting rather
    than a fixed clock difference. The lengths alone can't say whether the loss is spread out or
    comes in blocks; the timing record (§1) can.
  - This contradicts the 5-minute probe (no drift), which discarded its audio and may not
    reproduce a real call's load. Which builds recorded these meetings isn't known.
  - In replay (014) the call track is the master clock and the mic is forced to the call's
    position every 250 ms. With the mic short, the You audio no longer plays at the moment its
    lines are highlighted, and the error grows through the meeting. This matches the drift seen in
    the Transcript tab.

A fourth cause is in the code but hasn't been measured:

- **Uneven flush on pause.** Pausing (010) flushes both buffers at once (`session.rs`, the
  `stopping || flush` branch). The chunk length is the **longer** buffer's, so the shorter track
  writes fewer samples to its WAV, while the live transcript's clock (`offset_s`) advances by the
  longer length. Each pause can add a step between the tracks, and the steps add up over a meeting
  with several pauses. It doesn't explain the survey above (none of those meetings was paused), but
  it would make one track's audio slide away from its highlighted lines after each pause.

Spec 020 deliberately doesn't align the tracks. Its Known Gaps say a large start lag can misorder
lines near turn changes until this spec lands (decision D3, 2026-11-22).

## Decision

1. **Measure first, then fix only what's measured.** This spec has two parts, in order: a
   measurement (§1–§2) that decides which of the four causes is real, then the matching fix (§3).
   The fix for a cause that isn't observed is not built.
2. **Record each capture's timing** in every meeting: when its first sample arrived and how many
   samples it delivered, against wall-clock time. That's cheap, permanent, and makes every future
   recording diagnosable.
3. **Fix by cause:**
   - **Start lag:** pad the later track's start with silence so both begin at the same wall-clock
     moment.
   - **Drift or dropped samples:** record it and correct it in time mapping (when joining lines and in
     replay), not by resampling the WAVs.
   - **Uneven flush on pause:** pad the shorter track with silence at the flush, so both WAVs
     and the transcript clock advance by the same length.
   - **Stop difference:** nothing to fix.

## Implementation

### 1. Timing record (core: `capture.rs`, `session.rs`, `store.rs`)

- `TrackBuffer` records `first_sample_at` (wall clock, `SystemTime`) when its reader thread gets its
  first bytes, plus a running sample count. Every ~10 s it appends a checkpoint
  `(wall_clock, samples_so_far)`.
- On stop, write `timing.json` next to the WAVs:
  `{ mic: { first_sample_at, samples, checkpoints: [...] }, call: { … }, sample_rate }`. It's small
  (one checkpoint per 10 s) and has no audio and no text.
- Pausing (010) is recorded as gaps in the checkpoints, so it isn't mistaken for drift.
- Each pause flush also appends `(at_s, mic_written, call_written)`: the samples each track wrote
  at that flush. Their difference is the step that flush added between the tracks.

### 2. Measurement (CLI)

- `fofoca-cli timing <meeting-id>`: from `timing.json`, print the start lag, each track's rate
  (samples per wall-clock second) and its deviation from 16 000, any gaps, and the end difference.
  Give a verdict: start lag / drift / dropped samples / uneven pause flush / stop difference.
- `fofoca-cli timing-probe --minutes N`: start both captures as a session does (audio discarded),
  then print the same report. That's the existing 5-minute experiment, made repeatable.
- **Run:** `timing-probe` 3× for 10 minutes, plus **3 real meetings** recorded with this build (the
  user records them; the report has numbers only). At least one of the meetings is paused and
  resumed several times, to measure the pause-flush step. Write the results into Implementation Notes and
  pick the fix from them.

### 3. Fix (only the measured cause)

- **Start lag:** in `session.rs`, once both tracks have `first_sample_at`, compute
  `lag = |mic − call|`. Insert `lag` of silence at the start of the later track's buffer **and** WAV.
  Log it. Replay needs no change.
- **Drift or dropped samples:** store a per-track time map in `timing.json` (from the checkpoints).
  Readers that join tracks by time (020's join, replay's re-sync) convert each track's time to wall
  time through it. The WAVs stay untouched.
- **Uneven flush on pause:** in `session.rs`, when the pause flush takes `n` samples, pad the
  shorter track's chunk with silence up to `n` before appending it to the WAV and transcribing it.
  Both files then stay the same length as `offset_s`. Replay needs no change.
- **Stop difference:** nothing beyond the report.

### 4. Tests

- Unit tests: the timing report on synthetic checkpoints shows a constant lag, linear drift, a
  dropped block, an uneven pause-flush step and a stop difference, each identified correctly. A
  pause flush with unequal buffers leaves both WAVs the same length after the fix. Padding inserts exactly `lag`
  samples. The time map round-trips.
- Checks: `cargo test -p fofoca-core`, `cargo clippy --workspace --all-targets` (no warnings), and in
  `app/`: `npx svelte-check`, `npm test`, `npm run build`.

## Known Gaps

- **Past meetings** have no `timing.json`, so they can't be diagnosed or corrected. Only new
  recordings are covered.
- **Imports** (012) have one track. Nothing to align.
- The cause of the **original 2.2 s** may never be known if it doesn't recur. The recorded timing
  makes the next occurrence diagnosable.
- **Acoustic alignment** (cross-correlating the tracks on shared sound) is out of scope. It needs
  bleed between tracks, which a headphone call doesn't have.
