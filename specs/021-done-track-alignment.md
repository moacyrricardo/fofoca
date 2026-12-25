Status: done
Branch: moacyrricardo/spec-021-track-alignment-build

# 021 — Wall-clock time as the meeting's shared timeline

## Context

Each meeting records two tracks with two separate `pw-record` processes (`capture.rs`, started one
after the other in `session.rs`): `mic.wav` and `system.wav`. Everything that relates the tracks to
each other, or the transcript to the audio, assumes the two files share t = 0 and run at the same
rate:
- the live You/Call guess (`audio::attribute` on the mixed chunk);
- replay (014): the call element is the master clock, and the mic element is forced to the call's
  position every 250 ms; the transcript highlight follows that same clock;
- the after-call per-track transcript (020): `pipeline/tracks.rs` `merge_tracks` joins each track's
  lines by their own file times;
- speaker separation (003/022, and 025 on the mic): diarization turns are in track-file time and
  are matched to transcript lines by time;
- live per-track transcription (018 + 019, todo), which places lines from both tracks by start time
  as they arrive.

That assumption is false. What has been measured:

- **Start lag: 85 ms, constant.** Two captures started with `capture.rs`'s own arguments (audio
  discarded) showed the call track starting 84–85 ms after the mic, constant over 5 minutes.
- **One call, 2.2 s apart.** On a real 10:38 call, `mic.wav` is 636.0 s and `system.wav` 638.2 s.
- **Survey of the kept recordings (2026-11-26): the mic track is short, by up to 73 s.** WAV lengths
  of the 8 meetings that still have both tracks, read in place (numbers only). None was paused.
  - In 6 of 8, `mic.wav` is shorter than `system.wav`, by 0.9–73.3 s. That's 0.5–6.1 % of the
    call: for example 73.3 s short on a 47.8-minute call, and 27.6 s on a 7.5-minute one.
  - One mic track is 4.1 s longer, and one is equal.
  - `duration_s` always equals the longer track, because the session's clock (`offset_s`) advances
    by the longer track's chunk.
- **The loss happens during the call,** not at start or stop. It's estimated from turn-taking (no
  shared sound between headphone tracks). Separately, one meeting shows a steady clock skew of
  about 0.13 %. Why the mic capture loses samples is an open question:
  **[026](026-concern-mic-sample-loss.md)**.
- **Uneven flush on pause** (found in the code; not the cause above, since none of those meetings
  was paused). Pausing (010) flushes both buffers at once (`session.rs`, the `stopping || flush`
  branch). The chunk length is the **longer** buffer's, while `offset_s` advances by that length
  for both tracks.

The visible result: in replay the You audio no longer plays when its lines are highlighted, and the
error grows through the meeting. You and Call lines near turn changes can also be misordered.

An earlier version of this spec said "measure first, then fix only the measured cause". The survey
already shows that samples are really lost, so measuring first saves nothing. A timeline that
doesn't depend on the files' sample positions fixes sync whatever the cause.

## Decision

1. **Wall-clock time is the meeting's timeline, always.** *Meeting time* is seconds of monotonic
   wall clock since the session started (`t0`). Every transcript time, pause, duration and player
   position is in meeting time. The WAVs stay untouched: they are just audio, and a position in a
   file is never used as a meeting time directly.
2. **Each track keeps anchors.** Each anchor is a `(meeting time, samples so far)` pair:
   - one when the track's first sample arrives;
   - one about every 10 s;
   - a gap edge whenever a block arrives later than its sample count predicts, and at every pause
     and resume.

   They're saved in `timing.json` next to the WAVs. It's a permanent part of a meeting, with no
   audio and no text.
3. **One time map per track absorbs every cause.** A piecewise-linear map between file position and
   meeting time, built from the anchors:
   - a late start is an offset at the first anchor;
   - dropped samples are a jump in meeting time between two anchors;
   - a pause is a gap, where meeting time passes with no samples;
   - drift is a slope.

   No cause needs its own fix. A gap has no length in the file, so its edge needs an owner: the
   sample at the edge belongs to the time **after** the gap. Every real sample then maps outside
   gaps, and each file position has exactly one meeting time.
4. **Transcript lines are anchored to meeting time.** Each `Segment` and `Word` is stored with
   the meeting time it was spoken, mapped through its own track's map. The fields keep their
   names and their meaning, "seconds of meeting time". Only the meeting time now comes from the
   wall clock instead of the file position.
5. **Every reader that relates tracks, transcript or audio goes through the map:**
   - the after-call join (020);
   - speaker turns (003/022/025);
   - replay's re-sync, seeking and transcript highlight (014);
   - export (023);
   - screenshot placement (027);
   - the live path (now, and 018/019 later).
6. **Without `timing.json`, the map is the identity.** This covers meetings recorded before this
   spec and imports, so they behave exactly as today.
7. **The silence padding of the earlier version is dropped,** both at the start and on pause:
   - **Start:** the first anchor is the start offset.
   - **Pause:** anchors are taken when samples *arrive*, so how many samples each track writes at
     the pause flush no longer matters. The flush only broke `offset_s` as a clock, and `offset_s`
     stops being the timeline.
8. **The timing report stays as a diagnostic** (`fofoca-cli timing`, `timing-probe`), for
   [026](026-concern-mic-sample-loss.md) and future bugs. It no longer decides what gets built.

## Implementation

### 1. Timing record (core: `capture.rs`, `session.rs`, new `timing.rs`, `store.rs`)

- **`t0`:** `Session::start` takes an `Instant` before starting either capture, and records its
  wall-clock time (RFC 3339 with milliseconds) for `timing.json`. Meeting time is
  `Instant - t0` in seconds. It's monotonic, so NTP adjustments can't move it.
- **`TrackBuffer` gains a `TrackClock`:**
  - On every read, the reader thread updates `(now, kept_samples)`. `kept_samples` counts only
    the samples actually appended, so audio dropped during a pause isn't counted and a pause shows
    as a gap.
  - **First anchor:** at the first appended sample.
  - **Periodic anchor:** every ~10 s.
  - **Jump anchors:** define `lag = meeting_time - kept_samples / 16000`, taken when a read
    completes. The **reference** is the lowest `lag` since the last anchor, so reads that catch
    up after a delay lower it. Only a **rise** counts: when a kept read's `lag` is more than
    **0.25 s** above the reference, the read's `n` samples go *after* the jump, ending at the
    read's arrival time `t`. Three anchors record it: the previous read `(t_prev, S)`, the gap's
    end `(t - n / 16000, S)` and this read `(t, S + n)`. Example: the previous read at 60.0 s
    with 960 000 samples, then a read of 1 600 samples arriving at 63.1 s, gives
    `[60.0, 960000], [63.0, 960000], [63.1, 961600]`.
  - **Anchors are monotone:** each anchor's meeting time is ≥ the previous one's and its sample
    count is ≥ the previous one's. The gap's end is `max(t - n / 16000, t_prev)`, and a gap of
    zero length isn't recorded. A falling `lag` never writes an anchor earlier than the last one,
    so the map can't go backwards. `TimeMap::from_anchors` also clamps any anchor earlier than
    its predecessor to the predecessor's time (with a warning), so an old or damaged file can't
    reverse it either.
  - **Pause anchors:** pause and resume are explicit, not detected. On pause, the clock records the
    last kept read `(t, S)`. Reads discarded during the pause don't run the lag rule, so they add
    no anchors. The first kept read after resume records `(t - n / 16000, S)` and `(t, S + n)`, the
    same shape as a jump, and becomes the lag reference. A 30 s pause is one gap, not a series of
    0.1–0.2 s steps that each stay under the threshold.
  - **Last anchor:** when the capture stops.
  - Cost: a few anchors per minute; a 1-hour meeting is a few kB.
- **`timing.json`:**
  ```json
  { "version": 1, "sample_rate": 16000, "t0": "<RFC 3339 ms>",
    "tracks": { "mic":  { "anchors": [[0.084, 0], [10.09, 160000], …] },
                "call": { "anchors": [[0.169, 0], …] } } }
  ```
  Each anchor is `[meeting_s, samples]`. The session rewrites the file atomically every ~60 s and
  at stop, so a crash keeps most of it. Retention (011) keeps it when it deletes the audio.
- **`timing.rs`, `TimeMap`:**
  - `TimeMap::from_anchors(&[(f64, u64)], rate)` and `TimeMap::identity()`.
  - A **gap** is two consecutive anchors with the same sample count and a later meeting time:
    meeting time passes with no samples. It's half-open in meeting time, `[start, end)`.
  - `to_meeting(file_s) -> f64` interpolates between anchors whose sample counts differ, and
    extrapolates at slope 1.0 past the last one. At a gap's file position it returns the gap's
    **end** (the sample there is the first one after the gap).
  - `to_file(meeting_s) -> Option<f64>` returns `None` for `start <= meeting_s < end`, and the
    gap's file position at `end`.
  - `gaps() -> Vec<(f64, f64)>`.
  - `Store::time_maps(id) -> TrackMaps { mic, call }` reads `timing.json`, or returns identity
    maps when it's absent.
- **Pauses count in meeting time.** Meeting time is the clock, so a pause is a stretch of meeting
  time with no samples on either track. `Pause.at_s` is in meeting time.
  - **`duration_s` keeps its meaning, "recorded time":** the meeting time of the later-ending
    track's last sample, minus the pauses (`from`→`to`). Lists and exports show the same length as
    today.
  - Only the timeline itself (line times, the player, the lane) spans the pauses, and replay skips
    them (§3).

### 2. Transcript in meeting time

- **After the call (020, `pipeline/tracks.rs`):** `transcribe_track` returns lines in file time,
  as today (`map_segment`, `Window::to_source`). `transcribe_tracks` then maps each track's
  segments and words through that track's `TimeMap` before `merge_tracks`. `merge_tracks` itself
  doesn't change. It still sorts by start, but now the starts are comparable. This also covers
  retranscription (`jobs.rs`, `fofoca-cli retranscribe`).
- **Speaker separation (`pipeline::separate_speakers`, and 025's mic run):** map the diarization
  turns from file time to meeting time through the matching track's map, before
  `speakers::assign`.
- **Live (mixed, until 018): chunks are cut on a meeting-time grid, not by sample index.** Today the
  loop takes the same number of samples from each buffer (`session.rs`, `take(n)` on both) and
  times lines as `offset + r.start` over that audio. After a mic drop, the mic buffer is behind, so
  every later chunk mixes call audio with mic audio from a different moment, and the You/Call guess
  (`audio::attribute`) compares the wrong seconds. A gap on either track also compacts the chunk:
  for a chunk starting at 50 s with call audio missing from 60 to 65 s, a cue at offset 13 s
  belongs at 68 s, not 63 s.
  - **A chunk is a meeting-time interval `[a, b)`, and neither track sets it.** Each track
    contributes the samples its own map places in `[a, b)` (via `to_file`), written at chunk
    position `(t - a) × 16000`. Where a track has a gap, the chunk gets zeros there, in memory
    only.
  - So chunk position `x` is always meeting time `a + x`. A line's start and end, and every
    word's start and end, are `a + r.start`, `a + r.end`, `a + w.start`, `a + w.end`.
  - **Cutting:** `b` is chosen as today (`quiet_cut` / `pause_cut` on the gridded audio), once both
    tracks' clocks have passed it or a track has stopped. A pause (both tracks in a gap) ends the
    chunk at the pause's start, and the next chunk starts at its end, so no chunk holds a pause.
  - **Tail:** at stop, the grid runs to the later-ending track's last sample. A track that ends
    later (e.g. the mic, 4 s after the call) still has its tail transcribed, with zeros on the
    other side.
  - **WAVs:** each track's samples go to its WAV in full as they're taken; the grid only shapes the
    mix sent to Whisper. Samples a map places before the current chunk's `a` (a read arriving
    after the cut) are left out of the mix, and stay in the WAV for 020.
  - `offset_s` stays only to schedule partial summaries.
  - With the placement fixed, the remaining live error is the loudness guess itself, which 018
    removes.
- **Tests (unit, live loop with synthetic buffers and a stub ASR that returns given cues):**
  - **Mic gap:** the mic loses 5 s at minute 1. A chunk's mic and call samples come from the same
    meeting interval (within one anchor's accuracy), and `attribute` labels a mic-only burst You.
    Paired by sample index (today), the same input labels it from the wrong seconds.
  - **Call gap:** a chunk starts at 50 s and the call loses 60–65 s. A call burst at meeting time
    68 s comes back with start, end and word times at 68 s and after, not 63 s.
  - **Mic tail:** the call stops 4 s before the mic. The last 4 s of mic speech are transcribed and
    timed at their meeting times.
- **018/019 (later):** each slice carries its file range, and its lines are mapped through their
  own track's map. They should state this when they're reworked.

### 3. Replay and highlight (014: `app/src-tauri` `audio_tracks`, `lib/replay.ts`, `player.svelte.ts`)

- **`audio_tracks(id)`** also returns `timing: { mic?: [number, number][], call?: [...] } | null`,
  the raw anchors. The fake backend (`lib/fake.ts`) returns anchors with a start offset and a
  1-second dropped block on the mic, so the preview exercises the map.
- **New pure `lib/timemap.ts`** mirrors `TimeMap`: `toMeeting`, `toFile` (`null` in a gap) and
  `gaps`. A missing timing gives the identity map. Unit-tested under Node like the rest of
  `lib/`.
- **`player.time` is meeting time,** and its clock is driven like this:
  - The master element is the call track, unless the call has a gap at the current time or there
    is no call track; then the mic is master.
  - `player.time = masterMap.toMeeting(master.currentTime)`.
  - **Crossing a gap in the master:** a gap has no length in the file, so the master element plays
    straight across it. If the call loses meeting 10–15 s, two ticks at call file 9.99 and 10.01
    map to meeting 9.99 and 15.01; neither is inside the gap, so a check for "in a gap" never
    fires, and re-syncing the mic to 15.01 would skip five seconds of its speech. So every tick
    first checks whether the master's file position crossed a gap edge since the last tick
    (`prev < edge <= now`). If it did:
    - `player.time` is set to the gap's start, and the master is paused at the edge;
    - the other track becomes master from its own position for the gap's start, without a seek
      when it's already within 0.08 s of it;
    - when `player.time` reaches the gap's end, the first track resumes at the edge and takes the
      clock back.
  - When **both** tracks are in a gap, the player skips only the time **both** lack: it jumps to
    the **earlier** of the two gap ends, where the first track has audio again, and that track
    takes the clock; the other stays paused until its own gap ends. With the call missing
    [10, 15) and the mic missing [12, 18), meeting 12–15 is skipped, the call resumes at 15 as
    master, and the mic joins at 18; nothing playable is skipped. A pause is the case where both
    gaps end together, so it's skipped whole and isn't replayed as silence.
- **Re-sync:** runs after the crossing check, in the same step, so it never acts on a gap that was
  crossed and not yet handled. It keeps 014's safeguards and only changes the target:
  `resync(target, follower.currentTime, sinceLastSeek, busy)` with
  `target = followerMap.toFile(player.time)`, so no corrective seek while either element is
  seeking or buffering, at most one per 3 s (a user seek counts), and only past the 0.15 s running
  threshold (`DRIFT_S`). Two other numbers stay distinct from it: **0.08 s** is how close the
  map's targets must be (Acceptance), and the gap-edge handover's "no seek within 0.08 s". The
  **handover** is not a correction: it runs at the edge whatever the cooldown, since waiting would
  skip speech, and it counts as a seek for the cooldown. When the follower is in a gap
  (`null`), it's paused, which plays silence. It resumes at the mapped position once meeting time
  leaves the gap.
- **Pure logic in `lib/replay.ts`:** `crossedGap(map, prevFile, nowFile)` returns the gap whose edge
  lies in `(prevFile, nowFile]`, or `null`. The player only applies its result.
- **`seek(t)`:** sets each element to `toFile(t)`. An element inside a gap waits as above.
- **Duration:** `player.duration` is the meeting time of the last anchor, falling back to today's
  rule when there's no timing.
- **Highlight:** `lineAt`, `wordTimes`, `wordAt` and `laneBlocks` are unchanged. They compare
  `player.time` with segment times, and both are now in meeting time. That comparison is the fix.

### 4. Other readers

- **Export (023):** copy `timing.json` next to the exported audio. The transcript (`md`/`srt`) is
  already in meeting time. The exported WAVs are untouched, so in a meeting with lost samples an
  exported WAV's positions differ from the transcript's times. The export's README line says so.
- **Imports (012):** one track and no `timing.json`, so the identity map, unchanged.
- **Screenshots (027):** 027 delegates wall → meeting conversion to 021
  (`screenshots::meeting_time`). With `timing.json`, a picture's meeting time is its wall time
  minus `t0`, **without** subtracting pauses, since meeting time includes them, and the bounds are
  the full timeline (0 to the last anchor's meeting time, plus 027's margins before and after),
  not `duration_s`. A picture taken inside a pause stays excluded. Without `timing.json` (legacy
  meetings), today's body is unchanged: pauses subtracted, clamped to `duration_s`. The panel
  (`MeetingView`) and the export (`export.rs`) read `at_s` and need no change.

### 5. Diagnostics (CLI)

- **`fofoca-cli timing <meeting-id>`:** from `timing.json`, print per track:
  - the start offset;
  - the rate: samples per meeting second, the slope fitted through the anchors with the gaps taken
    out, and its deviation from 16 000;
  - the fit's residual: the largest distance, in seconds, of any anchor from the fitted line;
  - every gap (start, length);
  - the total lost time.

  Drift and jumps are reported apart: a steady clock-rate error shows in the rate, a loss in the
  gaps.

  Numbers only. This is the instrument for [026](026-concern-mic-sample-loss.md).
- **`fofoca-cli timing-probe --minutes N`:** start both captures as a session does (audio
  discarded), record anchors, print the same report.

### 6. Tests

- **`TimeMap` (unit):**
  - identity;
  - constant offset;
  - a dropped block (jump): `to_file` is `None` inside it, and correct on both sides;
  - **boundary ownership,** in both directions, with the anchors `[60.0, 960000], [63.0, 960000],
    [63.1, 961600]`: `to_meeting(60.05) = 63.05` (not 61.55, inside the gap); `to_meeting(60.0) =
    63.0`; `to_file(61.55)` is `None`; `to_file(63.0) = 60.0`; `to_file(63.05) = 60.05`; and file
    position 59.99 maps to 59.99;
  - a pause gap;
  - linear drift;
  - `to_meeting(to_file(t)) == t` outside gaps;
  - extrapolation past the last anchor.
- **Anchor recording (unit, synthetic reads into `TrackClock`):**
  - steady reads give only periodic anchors;
  - a 2 s stall gives the three-anchor gap edge, with the stalled read's samples after the gap;
  - a 30 s pause of discarded 100 ms reads gives exactly one gap of 30 s (within one read), with
    no anchors inside it;
  - **catch-up can't reverse the map:** a 1 600-sample read delayed to 10.50 s, then three of the
    same size buffered at 10.51, 10.52 and 10.53 s, give no anchor earlier than its predecessor,
    and `to_meeting` is non-decreasing over every file position; a real 2 s stall right after the
    catch-up is still one gap, measured from the lowered reference;
  - `from_anchors` given a backward anchor clamps it, and the map stays non-decreasing.
- **Combined case (unit):** a call track starting 85 ms after the mic, a mic that loses 3 s at
  minute 2 and 7 s at minute 9, a mic clock **0.13 % slow** (15 979.2 samples per meeting second)
  throughout, and two pauses (minute 4 for 30 s, minute 12 for 60 s), all in one synthetic
  recording of 20 minutes. Drift and losses are in together, with each sample's true meeting time
  known. Each `to_file`/`to_meeting` lands within 0.1 s of the truth (without the map, the drift
  alone would be 1.56 s off by the end). The report's rate is within 0.01 % of the true one, and
  its gaps are the two drops and the two pauses. Lines from both
  tracks merge in true order across both pauses and both drops. `duration_s` equals recorded time
  without the pauses. Replay's targets put both tracks within 0.08 s of each other, except inside
  the mic's drops, where the mic is paused.
- **`timing.json`:** round-trip; a missing file gives identity maps.
- **Screenshots across a pause:** a meeting with a pause from 60 to 90 s and `timing.json`. A
  picture at 125 s gets `at_s` 125 (not 95), next to the line at 125 s both in the panel's
  placement and in the export; a picture at 70 s is excluded; the same meeting without
  `timing.json` still gives 95.
- **Join:** two tracks where the mic lost 5 s at minute 1. After mapping, `merge_tracks` orders
  You/Call lines by real time; before mapping, the same input misorders them. Also: speaker turns
  mapped through the call map land on the right lines.
- **`lib/timemap.ts` and `lib/replay.ts` (`npm test`):**
  - the boundary-ownership cases above, mirrored in `lib/timemap.ts`;
  - master switching when the call is in a gap;
  - **uninterrupted playback across a call gap:** the call loses meeting 10–15 s and the mic has
    speech there. Master ticks at call file 9.99 and 10.01 hand the clock to the mic at meeting
    10.0; the mic is never re-synced past its speech; `player.time` rises with no step larger
    than one tick through 10–15 s; at 15.0 the call resumes at its edge (file 10.0) and is master
    again;
  - `crossedGap` at an edge exactly on a tick, and with no gap crossed;
  - **re-sync safeguards with a mapped target:** a 0.2 s error while either element is busy gives
    no seek; a 0.2 s error 1 s after a seek (user or handover) gives none, and the same error after
    3 s does; a 0.1 s error gives none; an **edge transfer** 1 s after a user seek still happens
    at the edge, and the next correction waits 3 s from it;
  - the follower's target and pause inside a gap;
  - jumping over a pause where both tracks are in a gap;
  - **overlapping gaps, both end orders:** call missing [10, 15) and mic missing [12, 18): the
    player plays the mic 10–12, jumps 12 → 15, plays the call alone 15–18 with the mic paused,
    then both; mic missing [10, 15) and call missing [12, 18): the call plays 10–12, the jump is
    12 → 15, the mic is master 15–18, and the call takes the clock back at 18. In both, no meeting
    time where either track has audio is skipped;
  - `seek` into a gap;
  - highlight lookups at meeting times.
- **Real data (`#[ignore]`, env vars):** a meeting recorded with this build. `fofoca-cli timing`
  shows its anchors and gaps; replay is checked by ear at the start, middle and end. The numbers
  go into Implementation Notes.
- **Checks:** `cargo test -p fofoca-core`, `cargo clippy --workspace --all-targets` (no warnings),
  and in `app/`: `npm run check`, `npm test`, `npm run build`.

## Acceptance

The structure is built whatever the cause, so the timing report decides nothing; acceptance is
about the map working. There is no WAV padding to put behind a flag or roll back. The 85 ms start
lag is absorbed by the first anchor.

- **Synthetic (unit tests, §6):** all `TimeMap` cases and the combined case pass; the combined case
  keeps every mapped time within **0.1 s**, and replay targets within **0.08 s** outside gaps.
- **Probe:** `fofoca-cli timing-probe --minutes 10`, run 3 times on the reference laptop. For each
  run and track, using the report's fitted rate, not 16 000: samples ÷ rate + the sum of its gaps
  equals the track's wall span within **0.3 s**, and the fit's residual is under **0.1 s**. The
  rate's deviation is recorded, not limited: a steady skew like the 0.13 % seen is drift, which
  the map absorbs. Over 600 s that skew alone is 0.78 s, so samples ÷ 16 000 would fail a correct
  map.
- **Real meeting:** one call of **≥ 20 minutes** recorded with this build (the user records it;
  numbers only). The report:
  - **identity check:** `timing.json` exists, and each track's `samples` equals the WAV's sample
    count;
  - **gap check:** each gap the report lists is ≥ 0.25 s; for each track, its WAV's samples ÷ the
    fitted rate, plus its gaps, equals its wall span within 0.3 s, with a fit residual under 0.1 s;
  - **drift:** each track's rate deviation is recorded in Implementation Notes;
  - **sync check (by ear):** at the start, middle and end, You and Call lines are in turn order,
    and replay's highlight follows each track's audio within about 0.3 s.

  The numbers go into Implementation Notes; the by-ear check says so.
- **No split into two PRs:** no step waits on recorded meetings to choose a design, so §1–§6 ship
  together.

## Known Gaps

- **A buffered delay can be recorded as a short gap.** A read that arrives more than 0.25 s late
  with no audio lost (pw-record buffered it, and the next reads catch up in a burst) still makes a
  gap edge, though nothing was lost. The map stays monotone, and the error is at most that delay
  (about 0.25–0.3 s), only on the samples between that edge and the next anchor (≤ 10 s), not
  cumulative. Telling buffering from loss would need a new mechanism (hold a rise and confirm it
  later), so it isn't specified here.
- **Past meetings** have no anchors, so they keep the identity map and today's drift. A map
  estimated from turn-taking alone (as in the survey) is too noisy to ship.
- **Accuracy is about 0.1–0.25 s.** Anchors use arrival time at the reader (blocks of 0.1 s behind
  `pw-record`'s 100 ms latency), and the jump threshold is 0.25 s. A drop shorter than that blends
  into the slope.
- **Lost audio stays lost.** The map keeps lines and audio in sync and the tracks aligned with each
  other; it can't bring back what the mic didn't capture. Why samples go missing is
  [026](026-concern-mic-sample-loss.md).
- **Suspend during a recording:** the monotonic clock stops while the laptop sleeps, so the sleep
  doesn't appear as meeting time. Captures stall across it anyway; only the wall-clock display of
  later lines would be off by the sleep's length.
- **A mixed live transcript** (record with live text and no after-call rebuild) is placed right,
  but each line still gets one You/Call label from loudness (`audio::attribute`), until 018.
- **Acoustic alignment** (cross-correlating the tracks on shared sound) is out of scope. It needs
  bleed between tracks, which a headphone call doesn't have.
- **Replay in a hidden window** (found at build): with animation frames throttled, the clock steps
  every 250 ms, so an element can play up to ~250 ms past a gap edge before it's paused and the
  handover is that late. Within the 0.1–0.25 s accuracy above, and only while the window is hidden.
- **A track ending inside the other's gap** (found at build): if the master element reaches its end
  while the other track waits out a gap that ends later, replay stops there instead of resuming the
  other track.
- **A screenshot re-scan while still recording** (found at build) reads a `timing.json` up to 60 s
  old, so a picture from the last minute is clamped to that end until the stop scan, which runs
  after the final write. Using the live clock in the scan would be scope growth for a transient
  state.
- **The live grid's cost isn't measured** on the reference laptop: every chunk sample goes through
  the map (two binary searches per sample, per 30 s chunk and per `pause_cut` check). It adds no
  GPU work.
- **Contract:** segment times keep their field names and meaning ("seconds of meeting time");
  `timing.json` is a new optional file, readable by older builds as an unknown file. This is a
  **Y** release under AGENTS.md "Versions and releases".

## Review notes

Review of #27 at `f6e8587` (2026-12-01), against the reshape that followed it:
- **S1 (one timeline):** answered by the reshape. Meeting time is monotonic wall clock, both
  paddings are dropped, line times are meeting time, and replay pauses a track inside its gap.
  Added afterwards: pauses count in meeting time while `duration_s` stays recorded time, and a
  combined test (start lag + two drops + two pauses). §1, §6.
- **S2 (live paths):** the reshape delivers the map to the app (`audio_tracks` + `fake.ts`) and
  names the 018/019 hook. Added afterwards: the live mixed loop pairs mic and call by meeting time
  instead of sample index, with a test. §2.
- **S3 (measurement can't pick a fix):** moot after the reshape (no verdict chooses a design, no
  WAV padding, the 85 ms is absorbed, nothing waits on recorded meetings). Added afterwards: an
  Acceptance section with checkable numbers and a ≥ 20-minute real meeting.

Re-review of #27 at `261fce1` (2026-12-16):
- **S1 (rule at jumps):** a jump's samples now go after the gap, ending at their arrival time, so
  interpolation can't place them inside it. Gaps are anchor pairs with equal sample counts, the
  edge belongs to the time after the gap, and pause and resume record explicit edges instead of
  running the lag rule on discarded reads. Tests in both directions, in Rust and TypeScript. §1, §6.
- **S2 (call-side gap in live cues):** the mixed live chunk is a meeting-time interval that both
  tracks fill through their maps, with zeros in either track's gaps; no track sets it. Starts,
  ends and words are `a +` their chunk offset. Tests for a call-side gap and a mic tail. §2.
- **S4 (drift in acceptance):** the report fits a rate through the anchors outside gaps, so a steady
  clock-rate error is reported as drift and a loss as gaps. Probe and real-meeting checks use the
  fitted rate and a residual, not 16 000. The combined test adds a 0.13 % slow mic over 20
  minutes, together with the drops and pauses. §5, §6, Acceptance.
- **S5 (replay across a gap):** each tick checks whether the master's file position crossed a gap
  edge before any re-sync. If it did, the clock goes to the other track at the gap's start and
  comes back at its end. A test plays across a call gap without skipping the mic's speech. §3, §6.

Re-review of #27 at `c9d2a47` (2026-12-16):
- **S1 (monotone map):** only a rise in `lag` above the lowest lag since the last anchor makes a
  gap, so catch-up reads after a delay can't write a backward edge. Anchors are monotone in both
  coordinates (the gap end is clamped to the previous read), and `from_anchors` clamps a backward
  anchor. Test: catch-up gives no backward edge, a real stall after it is still a gap. §1, §6.
  A delay over 0.25 s that is only buffering (no loss) is still recorded as a gap: a Known Gap,
  since telling the two apart needs a new confirm-later mechanism.
- **S5 (overlapping gaps):** when both tracks are in a gap, the player skips only the shared part,
  to the earlier gap end, and the track available there takes the clock. Tests cover both end
  orders. §3, §6.

Re-review of #27 at `a7e6f07` (2026-12-22):
- **S6 (replay safeguards on main):** re-sync keeps 014's busy check, 3 s cooldown and 0.15 s
  running threshold, with only the target mapped; the 0.08 s map target and the gap-edge handover
  stay distinct, and the handover runs at the edge and counts as a seek. Tests for busy, a recent
  seek and an edge transfer. §3, §6.
- **S7 (screenshots):** with `timing.json`, screenshot placement is wall time minus `t0` over the
  full timeline, without subtracting pauses; in-pause pictures stay excluded, legacy meetings keep
  today's rule. Tests for the panel and the export across a pause. §4, §6.

## Implementation Notes

Built on `moacyrricardo/spec-021-track-alignment-build`, stacked on the spec PR (#27), as one
commit per concern: `timing.rs` (map, anchor recorder, `timing.json`, report); capture and session
(anchors, `t0`, `timing.json` writes, pauses in meeting time, `duration_s` as recorded time); the
live meeting-time grid; the join and speaker turns; screenshots; export; the CLI; replay in the app;
an ignored real-data test; and one eval fix (the fake export plan).

**How the build differs from the spec**
- **Where things live.** The live-grid helpers (`gridded`, `skip_shared_gaps`, `shared_gap_after`,
  `chunk_end`, `taken_through`) sit in `timing.rs` next to the map; the session only calls them.
  Cue placement is `session::place_cues`. Screenshot placement is `screenshots::meeting_time_on(meta,
  timeline, t)` with a `Timeline { t0, end_s }` read from `timing.json`; `meeting_time(meta, t)` is
  the legacy call.
- **The live loop doesn't depend on the pause flush.** A chunk also ends at the first stretch both
  tracks lack (`shared_gap_after`), and the next chunk starts past it, so a Pause the worker
  handles late (busy with Whisper or a summary) still never puts a pause in a chunk. The flush at
  Pause runs to the later track's last read. A track whose capture ended stops holding the grid
  back (`TrackBuffer::ended`). Record-only drains both buffers to the WAVs as samples arrive,
  instead of cutting chunks nobody transcribes.
- **The replay clock is one pure `ReplayClock`** in `lib/replay.ts`. The player calls `step()` every
  frame and every 250 ms (when frames are throttled), and applies the returned seek/pause/play
  actions. Two choices the spec left open:
  - A handover that needs no seek (the other element is within 0.08 s) sets `player.time` to where
    that element really is, never below the gap's start, so time doesn't step back by the
    in-tick overshoot.
  - A track coming back at its gap's end is placed at `toFile(time)`, which is its edge when
    `time` is exactly the gap's end, so time never steps backwards.
  - An element reaching its end waits for good (a mic tail keeps playing). Replay stops when
    neither track has audio left.
- **`audio_tracks`** returns `timing` as `{ mic?: [[meeting_s, samples]…], call?: … }`. A
  `timing.json` that can't be read plays like a legacy meeting.
- **The export's README line** is a new `audio/README.txt` (the export had no README), written only
  next to audio that has a `timing.json`. `audio/timing.json` isn't counted as a track.
- **Pause and Resume carry their meeting time** from the moment they're pressed, so `Pause.at_s` is
  meeting time including earlier pauses. The fake backend's pause events follow.
- **Not changed:** the final summary's `at_s` stays `duration_s` (recorded time) in
  `pipeline::write_notes` and `fofoca-cli summarize`. Only partial summaries show `at_s`, and those
  are in meeting time.

**What was measured** (synthetic only: `cargo test`, `npm test`)
- In the combined case (20 min, 85 ms call lag, mic drops of 3 s and 7 s, a mic 0.13 % slow,
  pauses of 30 s and 60 s, read times jittered 0–19 ms), every `to_meeting`/`to_file` is within
  0.1 s of the truth.
- The fitted rate is within 0.01 % of the true rate, and the report finds exactly the four gaps.
- The residual is under 0.1 s and the balance within 0.3 s.
- Replay targets are within 0.08 s outside the holes.
- Checks at the close-out: `cargo test -p fofoca-core` gives 180 passed (7 ignored);
  `cargo clippy --workspace --all-targets` has no warnings; `npm run check` is clean; `npm test`
  gives 71 passed; `npm run build` passes.
- Browser preview (fake backend, headless, muted, no playback): `#replay` seeks to 00:33 and shows
  the 2:02 duration from the fake `timing.json`.

**Not verified yet**
- **No real recording on the reference laptop.** The Acceptance probe (`fofoca-cli timing-probe
  --minutes 10`, 3 runs) and the real ≥ 20-minute meeting weren't run, because this build was made
  without capturing the desktop's devices or playing audio. Not yet checked:
  - the identity and gap checks;
  - the rate deviation per track;
  - the by-ear sync checks at the start, middle and end;
  - the live grid's CPU cost.

  `fofoca-cli timing <id>` and the ignored test `real_meeting_timing_matches_its_wavs`
  (`FOFOCA_TIMING_DIR=<meeting folder>`, read in place, numbers only) are ready for that run.
- Replay was checked only through the pure clock's tests and the preview, not with real
  WebKitGTK playback.

**Change division** (AGENTS.md "Specs and process"; there is no CONTRIBUTING.md): the
`todo → doing` rename is its own first commit, there is one logical change per commit, each one
compiles and was pushed as written, and paths were staged explicitly. One divergence: the fake
backend's pause/resume `at_s` change, which belongs with the session's Pause/Resume change (commit
2), rode in the replay commit. It's left as is, with no history rewrite.

**Review fixes on #61** (review of `fc0ca41`):
- **Live chunks after a pause:** cuts are whole samples, so the pause flush could stop a fraction
  of a sample before the shared gap (10.0 s against a gap at 10.000031 s). No whole sample fit
  before the gap and live transcription stopped for the rest of the call. `timing::chunk_start`
  snaps such a cursor to the gap's start and skips the gap.
- **A failed final `timing.json` write:** it only logged an error, so the join and speaker turns
  could map through a stale periodic snapshot or identity, and "delete after processing" could
  then remove the WAVs. Now the error stops the after-call steps (the final summary too): the
  meeting stays unprocessed, so the WAVs and the live transcript are kept, and when only the
  rename failed the anchors stay in `timing.tmp`.
- **Legacy replay's end:** without `timing.json` the duration still came from the call, but an
  element's end handed the clock to the other track, so a 104 s mic kept playing past a 100 s
  call. Without anchors, the rule from before 021 is back (`endStops`): the master's end stops
  replay. With anchors, a mapped tail still plays on.
- **A late track before its first anchor:** on rewind, or at the first play, a track that started
  late (the mic at 2 s) was set to file 0 and played at once, a second early, and the cooldown
  kept the correction off. The replay clock now treats the time before a track's first anchor as
  a gap ending at that anchor, at file 0: the track waits through the same logic as any gap and
  starts at file 0 when meeting time reaches it. The player starts each meeting with `seek(0)`, so
  the first play goes through it too.
- **A short interval before a shared gap** (re-review of `ea0f1a5`): the span before a shared gap
  is capped at the gap, so 5 s before a 2 s drop on both tracks stayed under the 8 s minimum and
  was never cut without a pause flush, and two pauses queued together shared one flush flag. Once
  both clocks have passed a shared gap's start, `timing::cut_before_gap` cuts the whole samples
  left before it, even under the minimum, and the gap is skipped. A pause becomes such a gap once
  resumed, so no queued pause depends on the flush.
