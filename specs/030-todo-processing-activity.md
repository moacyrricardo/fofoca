Status: todo
Branch: —

# 030 — Processing you can see: steps on each meeting, and an Activity screen with ETAs

> **Builds on spec 028** (PR #54) and replaces its UI. 028's scheduler, step graph, persistence
> and preemption stay as they are. This spec reverses **028 D10** (the processing screen) and the
> "header activity view across all meetings" item of **028 D11**. See "What this supersedes".
>
> **UI reference:** `030-assets/activity-mock.html` is a clickable facsimile of #54's screens with
> only this change applied. It is the source of truth for the UI. Its editable source is
> `030-assets/mock.src.html`, rebuilt with `python3 specs/030-assets/build.py`. The investigation
> it came from is `030-assets/ux-proposal.md`.

## Context

Spec 028 made processing run in the background, so a new recording never waits. What the user
sees of that work is thin:

- **After Stop**, a full processing screen shows one meeting's steps, with progress only for the
  two Whisper tracks. It is not the meeting itself, so the live transcript and summary, already on
  disk, can't be read until the user navigates away.
- **The meeting list** shows "Queued", or a chip per running step, or "X failed" with Retry.
  Waiting steps and how long anything will take are not shown.
- **The meeting page** shows a spinner card, "Processing recording". A failed step there says
  "Retry it from the meeting list": the page has no step list and no Retry.
- **Nothing shows the whole machine.** Which meeting has the graphics card, what comes next, and
  when everything will be done can't be seen anywhere. With back-to-back meetings that is the main
  question ("will the notes of the 10:00 be ready before the 11:00?").

The scheduler already knows most of it, but it **emits none of it** (ux-proposal §1):

1. Step durations aren't stored. `steps_done` holds ids only, so there's no history to estimate
   from.
2. A running step has no start time, so remaining time can't be computed from `progress`.
3. A waiting step has no reason: a step of its own meeting, a resource busy with another meeting,
   the live recording, or a failed step upstream. `next()` knows this implicitly.
4. There's no cross-meeting view: queue order, class, the model loaded on the GPU (`Busy.loaded`
   is internal) and a forecast are all missing.
5. `Need::chip` folds light CPU steps (`merge`, `speakers`) into `"cpu"`, so they would look like
   they compete for the processor.
6. Whisper's cost is per 30 s window (~8–10.5 s a request on the MX230, spec 020), but the window
   count is only exposed as a fraction.

The product owner settled the five open questions of the proposal. They are D1–D5 below.

## Decision

### Agreed with the product owner

- **D1 · A new spec, stacked on #54.** #54 merges with 028's processing screen as built and
  reviewed. This spec replaces that screen. It adds the core data (timings, wait reasons,
  forecast) and the new UI, in that order.

- **D2 · After Stop you land on the meeting page.** No processing screen. The meeting page opens
  with its **Processing panel** (D7) at the top, and the live transcript and live summaries are
  readable at once.

- **D3 · The cross-meeting screen is called "Activity".** It is reached from:
  - the **sidebar status chip**, which today opens Settings;
  - a new **Activity** nav item, between Tasks and Record, with a count badge of meetings that have
    work. The badge is in the warn colour when one of them has a failed step.

  A meeting **has work** when any step of its graph is not done or skipped. A meeting stopped on a
  failed step has work: it counts in the badge, in the chip's "Processing N meetings" and in
  "N waiting".

  The chip's old Settings link moves to a "Change in Settings → Processing" link on the Activity
  screen.

- **D4 · While recording, the ETA uses the calendar event's end when there is one.**
  - When the recording was started from a calendar event (`calendar_uid` set) and that event has an
    end time, the forecast assumes the recording stops then: "If the call ends at 15:00, all done
    by ~15:30". The event is the instance whose start–end contains the recording's start. A
    recurring series shares one `calendar_uid`, and the cache holds 7 days of instances. When no
    instance contains the start, there is no planned end.
  - Otherwise no clock time is shown for work that waits on the recording: "Waiting for your
    recording · then about 25 min".
  - When the calendar end has passed and the recording is still live, it falls back to the second
    form. This includes the live-tail drain, during which the live lane is still held.
  - A clock time is never guessed.

- **D5 · Desktop notification on completion only when the window is not focused.**
  - The in-app toast stays.
  - When the fo-foca window is not focused, `api.notify` also sends a desktop notification for:
    - a meeting finished (every step done or skipped, as `isFinished` today): "“Sync semanal” is
      ready". The body comes from the graph: "Notes are in." when `notes` is in the graph and done,
      else "The transcript is saved.";
    - a step failed: "<Step> failed for “X”", body "Open fo-foca to retry it.". Failures are sent
      at once and never batched.
  - **Batching.** The first finish starts a 10 s hold. Every finish in the hold joins one
    notification: "2 meetings are ready". The window's focus is read when the notification is
    sent, not when the meeting finished.
  - No notification, toast or desktop, for a graph with no strip step (D6), for example
    `retention` alone or `screenshots` + `retention`.
  - A re-run whose graph was dropped (028 D8: "nothing new") is worded "“X” kept its earlier
    results", in the toast too (#53 re-review S5).
  - No new setting.

### Plain words

- **D6 · Names the user sees.** Resources are words, never jargon (no "VRAM", "asr", "llm",
  "heavy slot", no MiB on the main view):

  | Resource (028) | Shown as | Lane |
  |---|---|---|
  | `gpu` | graphics card | Graphics card |
  | `cpu` (heavy) | processor | Processor |
  | `light` (new, D11) | quick | Quick work |
  | `disk` | files | Quick work |

  Steps have a long name (panel) and a short name (strip tooltips, bars, lane lists). The long
  names extend `STEP_INFO` in `lib/processing.ts`:

  | Step | Long (panel) | Short | Running phrase (list row) | On the strip |
  |---|---|---|---|---|
  | `convert` | Prepare the file | Prepare the file | Preparing the file | yes |
  | `screenshots` | Match the screenshots | Match screenshots | — | no |
  | `track_call` | Transcribe the call track | Transcribe the call | Transcribing the call | yes |
  | `track_you` | Transcribe your mic track | Transcribe your mic | Transcribing your mic | yes |
  | `merge` | Combine the tracks | Combine the tracks | — | no |
  | `diarize` | Find who spoke | Find who spoke | Finding who spoke | yes |
  | `speakers` | Name the lines | Name the lines | Naming the lines | yes |
  | `notes` | Write checked notes | Write notes | Writing notes | yes |
  | `retention` | Tidy up audio (Settings → Storage) | Tidy up audio | — | no |

### Meeting page and list

- **D7 · The Processing panel** replaces the "Processing recording" card on the meeting page
  (`MeetingView.svelte`).
  - **Header**, first match wins:
    1. "Processing stopped · a step needs a retry" when a step failed;
    2. while recording:
       - "Paused for your recording · ready ~15:30 if the call ends at 15:00" with a planned end;
       - "Paused for your recording · ready about 25 min after the recording" without one;
    3. "Processing · ready ~14:35 (about 15 min)".

    On the right: **● New recording** (disabled only while a recording is live or the tail drains)
    and **Activity →**. A caret collapses the panel.
  - **One row per step of the graph, in graph order:**
    - a state mark;
    - the long name;
    - the resource word;
    - what is happening:
      - **done:** "took N min" (seconds under a minute);
      - **running:** "62% · ~2 min left" with a thin bar, "running · ~1 min left" without
        progress; "you asked" for class 1; "restarted after fo-foca was closed" when restarted
        (D11);
      - **waiting:** the wait reason (D13) and its projected start: "~14:30", "~14:30–14:40" for
        a range, "12 min after the recording" when its start is after the recording (D14);
      - **failed:** the message and an inline **Retry**;
      - **waiting on a failed step:** "waiting on the failed step above", with no time;
      - **skipped or dropped:** the existing message (028's `DROPPED` text for a re-run with
        nothing new).
  - **Wait reasons name the other meeting as a link** to its page: "waits for the graphics card:
    *Kickoff cliente BH* goes first (you imported it)".
  - **When every step is done or skipped,** the panel collapses to one line, "Processed · took
    35 min · details".
    - It lists the `step_times` entries (D12) of the current graph (`graph` = `meta.graph`), in
      `Step::ALL` order.
    - The wall time is the latest `ended_at` minus the earliest `ended_at − took_s`.
    - "details" re-opens the rows (took N min each), as the meeting's processing history.
    - A meeting with no timings for its current graph (from before this spec) shows no panel.
  - **During the live-tail drain (028 D9),** before the graph exists, the panel shows one
    pseudo-row, "Saving the last seconds of audio", and New recording is disabled with "available
    in a moment".
  - **Tabs say what is coming** instead of looking empty, while their step is pending. Each gets a
    small "~14:33" (the step's projected end) next to its name and a dashed placeholder card in the
    body:
    - Summary: "Notes are being written · ready ~14:33", with the summaries written during the call
      below it;
    - Transcript: "Clean transcript arrives ~14:20 · this is the live one", above the live lines.
      An import, which has no live transcript, says "The transcript is being written · ready ~…";
    - Speakers: "Voices are being separated · ready ~14:20";
    - Tasks: "Tasks come with the notes · ready ~14:33".

    When notes wait on a failed step, the Summary tab says "Notes wait for the failed step above"
    and shows no spinner.
  - Export, Write checked notes, Separate again, Delete audio and Transcribe again stay disabled
    while processing, as in #54.

- **D8 · The meeting list row.** It replaces #54's chips.
  - **A step strip:** one 9 px dot per strip step (D6) in the graph:
    - filled teal = done;
    - pulsing = running;
    - hollow = waiting;
    - coral ring = waiting with reason `recording` (D13);
    - red = failed;
    - dashed = waiting on a failed step, or skipped.

    A graph with no strip step shows no strip.
  - **Under it, one phrase and the ETA.** The order is the mock's `phrase()`, first match wins:
    1. "Find who spoke failed", with **Retry** next to the row (as in #54), and no ETA;
    2. "Waits until you stop recording", on an all-CPU layout while recording;
    3. "Paused for your recording · ready ~15:30 if the call ends at 15:00", or "… · ready about
       25 min after the recording" without a planned end, while recording;
    4. "Transcribing your mic 82% · ready ~14:35", when a strip step runs. When several run, the
       graphics card's step is the one named;
    5. "Waiting for the graphics card · ready ~14:30", when its next step is on the GPU;
    6. "Queued", otherwise.
  - A finished meeting goes back to "✓ Saved".

### The Activity screen

- **D9 · Layout, top to bottom** (mock states 4–10):
  1. **Summary card:**
     - "All done by ~14:35 (about 15 min)", with "2 meetings, 10 steps left" under it;
     - with a failure: "Done ~14:35, except 1 meeting that needs a retry" (warn border). The failed
       meeting is left out of the time;
     - recording, by D4: "If the call ends at 15:00, all done by ~15:30", or "Waiting for your
       recording · then about 25 min". Without a planned end, N is the latest after-the-recording
       end (D14). When no step waits on the recording, the processing line above is used;
     - recording, with no other meeting having work: "Recording · nothing else is waiting", then
       "Your recording comes first.";
     - the live-tail drain: "Saving your recording…", then "Its steps are planned as soon as the
       last seconds are saved.";
     - all-CPU while recording: "Nothing heavy runs while you record", then "It keeps the recording
       safe. 3 meetings, about 1 h 40 min of work, wait for it". This makes 028 D6 visible. Every
       step then starts after the recording, so "1 h 40 min" is `all_done_at` in seconds after the
       recording;
     - first estimate (D16): "All done between ~14:25 and ~14:30" and "First estimate: it gets
       better after a few meetings";
     - idle: the mascot, "All caught up. Nothing is waiting.", "Last finished: X at 14:33";
     - a "details" disclosure with the layout name, the updates pace, and the GPU size with its
       model names and footprints. This is the only place they appear (they left the status chip,
       D10).
  2. **Timeline,** one lane per resource:
     - **Graphics card**, tagged with the loaded model ("Whisper loaded", "Notes model loaded",
       "nothing loaded", or "your recording");
     - **Processor**;
     - **Quick work** (light and disk steps), a thinner row.

     In `gpu_both`, the Graphics card lane splits into two sub-rows, Whisper and notes model. In a
     layout where nothing after the call uses the GPU (all CPU), the lane is greyed: "Not used:
     everything runs on the processor".

     **The x-axis** is clock time with a **now** line:
     - it runs from now − 30 min to the latest of now + 30 min, all-done + 10 min and the calendar
       end + 15 min. It is capped at now + 90 min;
     - planned bars, or the calendar end, beyond the cap are not drawn. A "later →" marker at the
       right edge says how many steps are beyond it.

     **Bars:**
     - left of now, solid bars of steps that ran (`Forecast.past`, D14);
     - steps cancelled by a recording in this session are dashed outlines labelled "paused,
       starts over";
     - right of now, hatched **planned bars** from the forecast (D14), one colour per meeting,
       labelled with the short name when wide enough, otherwise in a tooltip;
     - model swaps are small grey blocks;
     - with a range (D16), each planned bar has a dotted tail to its late end;
     - steps of a second or so (merge, speakers, screenshots, retention) are 5 px ticks.

     **While recording:**
     - a coral "Your recording" bar fills the lanes the live lane takes (028 D4), from the start
       of the recording:
       - on the Graphics card, only for the models in the live lane: the whole lane outside
         `gpu_both`, that model's sub-row in `gpu_both`, and none when the live lane is all on the
         CPU or the live transcript is off;
       - always the Processor, labelled "no heavy work" (028 D6);
     - with a calendar end, the bar ends there, with a dashed "call ends 15:00 (calendar)" marker,
       and planned bars follow it on the same axis;
     - without one, the bar fades to the right edge. Steps planned during the recording stay on the
       clock axis. Steps planned after it are drawn below, on a second axis that counts from when
       the recording stops. That axis runs from +0 min to the latest after-the-recording end
       + 5 min, rounded up to 5 min. It is titled "After the recording — no end time is known, so
       the plan counts from when you stop".
  3. **Lane lists,** the readable twin of the timeline, one card per lane:
     - **Now:**
       - the running step: short name, meeting (a link), "82% · ~2 min left";
       - "Your recording · live" while recording;
       - "free" when nothing runs;
     - **Next:** waiting steps in forecast order, each with its projected start (and "starts over"
       for preempted ones), plus a "you asked" tag for class 1. At most 6, then "+ N more";
     - **Stopped:** failed steps ("failed") and steps waiting on them ("waits for Retry").
  4. **By meeting:** one row per meeting with work. Each row has its colour swatch, title, strip,
     phrase, ETA ("stopped: needs Retry" when failed) and **Open**, or **Retry** when failed.
     Failed meetings sort first. A click on a row, a bar or a lane-list meeting opens that
     meeting's page. With no work: "No meeting is being processed. Finished today: …", with links.

  **Restart banner.** After a start that re-queued persisted work (028 D8), a one-time banner says
  "Picked up where you left off: 2 meetings from before you quit. Steps that were running start
  over.", with an **OK** that dismisses it for the session. What ran before the quit is not drawn
  (Known Gaps).

- **D10 · The status chip** keeps its three lines and its place at the foot of the sidebar. The
  first matching row wins, in this order:

  | State | Line 1 | Line 2 | Line 3 |
  |---|---|---|---|
  | Tail drain | ◐ Saving your recording | the last seconds of audio | models |
  | Recording | ● (coral) Recording | N waiting (meetings with work), or nothing waiting | models |
  | Idle (no meeting has work) | ● Ready | all caught up | models |
  | Failure | ● (warn) Processing 3 meetings | 1 needs a retry (warn) | models |
  | Processing | ◐ Processing 2 meetings | done ~14:35 | models |

  "models" is "large-v3-turbo · Qwen3.5-2B" (`shortModel`). The layout name moves into Activity's
  details. A click opens Activity.

### Backend data (prerequisites, in `fofoca-core`)

- **D11 · Light steps get their own value, running steps their start, restarts a flag.**
  - `Need::chip` returns `"light"` for `Need::Light`, so `ProcessingEvent`'s resource becomes
    `"gpu" | "cpu" | "light" | "disk"`.
  - The runner records each running step's start (`Instant` for arithmetic, RFC 3339 for the
    event).
  - The Whisper track steps report their total window count with their progress. The `progress`
    callback in `pipeline/tracks.rs` becomes `(done, total)`.
  - **Restarted** is the first run of a step of a meeting that `resume()` re-queued at startup. The
    scheduler keeps the set of meetings re-queued by `resume()` and the steps of theirs that have
    started since. Nothing is persisted for it: the scheduler can't tell which steps were running
    at the quit (028 D8 stores neither running nor failed state).
  - Class is not persisted. `resume()` re-queues every step as `AfterCall`, so after a restart no
    step shows "you asked" or class wording (D13).

- **D12 · Step timings are stored in `meta.json`.**
  - New field `step_times: BTreeMap<String, StepTime>` (`#[serde(default)]`), where
    `StepTime { took_s: f64, device: "gpu" | "cpu" | "none", model: Option<String>, input: f64,
    unit: "windows" | "audio_s" | "none", ended_at: String, graph: u64 }`.
  - `took_s` **excludes the model load**. The step measures the load apart (the
    `ctx.models.url(...)` call that starts a server that isn't loaded yet) and leaves it out. Load
    times are not stored. D15 treats them as constants.
  - **When it is written:**
    - in `apply_outcome`, for a **done** outcome only, so in the same `update_meta` as the outcome,
      both from the scheduler (`record_run_outcome`) and from `fofoca-cli`'s inline runs
      (`record_outcome`);
    - skipped, failed, cancelled and discarded runs write nothing, and neither do manual runs
      through `mark_done`;
    - a done run with `input` = 0 (a silent track: 0 windows) is not stored, and neither is a
      `notes` run that wrote no summary (under the 25-word minimum it loads no model).
  - A new graph does not clear earlier entries. A step's entry is overwritten when it runs again,
    and `graph` says which run wrote it.
  - **`input` is the step's size:**
    - Whisper steps: the window count;
    - `diarize`: the audio seconds separated, both tracks with `separate_mic`;
    - `convert`: audio seconds;
    - `notes`: the meeting's `duration_s`, the same size D15 applies it to;
    - the rest: `none`.
  - **`model`** is the model file stem. For `diarize` it is the embedding model.
  - Timings and counts only: no text, no names, no paths (AGENTS.md Privacy).

- **D13 · Wait reasons.** The waiting state of a step carries one reason, computed in the
  scheduler from the forecast (D14), never guessed by the UI. **The first matching row wins, in
  this order:**

  | Reason | When | Shown as |
  |---|---|---|
  | `failed { step }` | an upstream step of the meeting failed (from the graph, as `Work::pending` counts it) | "waiting on the failed step above" |
  | `cpu_only_recording` | all-CPU layout and recording (028 D6) | "waits until you stop recording" |
  | `recording { preempted }` | the live lane holds its resource | "paused for your recording, starts over after it" when preempted (028 D5: partial work is discarded, so say so), else "waits for your recording" |
  | `after { steps }` | an input step of the same meeting isn't done, or the step ahead of it on its lane in the forecast is the same meeting's (two tracks on the serial `asr` queue) | "after Transcribe your mic" ("… and Find who spoke" for two) |
  | `resource { meeting, step, user_first }` | the step ahead of it on its lane in the forecast belongs to another meeting | "waits for the graphics card: Transcribe your mic for *X*", plus the class wording below |

  - **`user_first: Option<Cause>`** is set when the class decided the order: one of the two steps
    has a lower class number than the other. `Cause` is `imported` (the class 1 meeting has
    `imported_from`) or `asked` (a Retry or Retranscribe, `rerun` or `retry()`).
  - **The wording** depends on which side is class 1:
    - the waiting step itself: "· you imported this, so it goes next", or "· you asked for it
      again, so it goes next";
    - the step ahead: "*X* goes first (you imported it)", or "*X* goes first (you asked for it
      again)".
  - After a restart there is no class (D11), so no class wording.
  - The UI words reasons with the meeting titles from its meeting list. Each reason is a tagged
    enum serialized as `{ "kind": …, … }`.

- **D14 · The forecast is computed in Rust by simulating the real scheduler.** A pure function
  `forecast(state, busy, live, cfg, rates, now) -> Forecast` in `scheduler.rs` steps a virtual
  clock forward **from now**:
  1. At each instant it calls the real `next()` (028's D2–D7 stay in one place; nothing is
     re-implemented in TS).
  2. It starts what `next()` returns, with estimated durations (D15), and adds the model load
     constant whenever a GPU step needs a model other than the loaded one.
  3. It advances to the earliest end and repeats until every step of every graph has an end, or
     is blocked by a failed step.

  - **Recording.** The live lane is held from now:
    - **with a planned end (D4):** until then. Every time is a clock time;
    - **without one:** the simulation first runs, on the clock, everything that can run beside the
      live lane (028 D4: quick work, the free `gpu_both` slot, GPU steps when the live lane is on
      the CPU). When nothing more can start, a second phase begins at the virtual instant
      "recording stops", with the live lane's resources freed. Steps started in that phase have
      times in seconds after the recording. The phase-1 steps still running are treated as ended
      by then (Known Gaps).

    Preempted steps run again in full.
  - **Time base per value.** Every time in the output is a `When`:
    `When::At(String)` (RFC 3339), or `When::AfterRecording(f64)` (seconds after the recording
    stops). `computed_at`, `recording.since` and `past` are always `At`.
  - **Rates per pass.** `start` and `end` come from the median rates. `start_late` and `end_late`
    come from a second pass with late rates (D16).
  - **Output**, with every field's type:

    ```rust
    enum Lane { GpuWhisper, GpuNotes, Cpu, Quick }   // outside gpu_both both GPU values draw in one row
    enum When { At(String), AfterRecording(f64) }

    Forecast {
        computed_at: String,                      // RFC 3339
        recording: Option<RecordingPlan {
            since: String,
            planned_end: Option<String>,          // D4; None = second phase is AfterRecording
        }>,
        loaded: Vec<Model>,                       // the Graphics card tag; Model gains Serialize
        steps: Vec<PlannedStep {                  // running and waiting steps; never done ones
            meeting: String, step: Step, lane: Lane, class: Class,
            start: Option<When>, end: Option<When>,          // None when blocked by a failed step
            start_late: Option<When>, end_late: Option<When>,
            reason: Option<WaitReason>,           // None while running
        }>,
        swaps: Vec<Swap { lane: Lane, start: When, end: When, to: Model }>,
        past: Vec<PastBar {                       // last 30 min: step_times + this session's preemptions
            meeting: String, step: Step, lane: Lane,
            start: String, end: String,           // RFC 3339
            cancelled: bool,                      // true = preempted by a recording
        }>,
        meetings: Vec<MeetingEta {
            meeting: String,
            done_at: Option<When>, done_at_late: Option<When>,  // None when blocked
            blocked: bool,
            range: bool,                          // D16: show done_at … done_at_late
        }>,
        all_done_at: Option<When>, all_done_at_late: Option<When>,  // None when nothing has work
        first_estimate: bool,                     // D16 wording
    }
    ```

    For a running step, `start` is its real start (`StepView.started_at`). `blocked` meetings have
    no `done_at` and are left out of `all_done_at`.
  - **When it runs:**
    - on every scheduler state change, the same moments a `ProcessingEvent` is emitted, including
      progress (at most one per Whisper window);
    - when a recording starts or stops;
    - at the recording's `planned_end`;
    - every 30 s while any step is queued or a recording is live.

    It is emitted as a new `forecast` event and returned by a new `processing_forecast` command.
    The fake backend mirrors both.
  - **Recent history** for the timeline's left side (`past`): the scheduler keeps, in memory, the
    `step_times` entries that ended in the last 30 min, plus the steps cancelled by a recording in
    this session. They are not persisted beyond `step_times`.

- **D15 · Durations.** Each estimate is a rate × the step's size, plus a model load when the
  forecast loads a model.
  - **Rates** are keyed by (rate kind, device, model). They are the **median of the last 10**
    `step_times` records of `took_s / input`, read from every meeting's meta at app start and
    updated as steps finish:

    | Rate kind | Steps | Unit | Size before it runs |
    |---|---|---|---|
    | whisper | `track_call`, `track_you` | s per window | the track's audio seconds × that track's median windows per audio second (kept per track, call and mic apart); fallback `0.6 · audio_s / 30` (speech ≈ 60 %) |
    | diarize | `diarize` | s per audio second | audio seconds (both tracks with `separate_mic`) |
    | notes | `notes` | s per meeting second | the meeting's `duration_s` |
    | convert | `convert` | s per audio second | the source's duration: the import writes the probed `duration_s` (ffprobe already runs there) in its queueing write |
    | constant | `merge`, `speakers`, `screenshots`, `retention` | s | 2 s each |

    The scheduler's `Work` carries the meeting's `duration_s` and track lengths, so `forecast` stays
    pure.
  - **Model load** is a constant per (device, model). It is never a rate, never stored, and never
    counted for `first_estimate`. The forecast adds it when a step needs a model that isn't loaded.
    That covers a GPU swap and the first load.
  - **A running step's remaining time:**
    - for the Whisper tracks, once `progress ≥ 0.1`: `elapsed / done × (total − done)`, from the
      start time (D11) and the window counts;
    - otherwise the estimate minus elapsed, never below 10 % of the estimate.
  - **First-run defaults** (no history), for the MX230 swap layout. The build measures them on the
    reference laptop and writes the numbers in the Implementation Notes. Until then they are
    placeholders:
    - **Whisper on the GPU:** ~15 s per window, CPU ×4. That matches the one measurement, 376.9 s
      for both tracks of a 638.2 s call (020 Implementation Notes), with the 0.6 speech fallback.
      020 quotes 8–10.5 s a request;
    - **diarize:** 0.04 × audio (003, 022);
    - **notes:** 0.5 s per meeting minute on the GPU, ×4 on the CPU;
    - **convert:** 0.02 × audio;
    - **model load:** 3 s on the GPU (README swap benchmark), 57 s for the notes model on the CPU
      (015).

    The ~0.6–0.75× meeting length of the whole after-call chain is checked in the live test, not
    enforced in code.

- **D16 · Uncertainty and display rules.**
  - **Rounding:**
    - meeting ETAs and "all done" are clock times rounded **up** to 5 min ("~14:35");
    - "about N min" durations are rounded to 5 min with a 5 min floor ("about 15 min", "about
      1 h 40 min");
    - step starts, tab times and "after the recording" offsets are whole minutes ("~14:33", "12 min
      after the recording");
    - time left is whole minutes, at least 1 ("~2 min left").

    Nothing counts down seconds.
  - **The late pass** uses, per rate, the p75 of its records when it has 3 or more. Under 3 records,
    and for first-run defaults, it uses the median × 1.6.
  - **A range** is shown for a meeting (`MeetingEta.range`) when any rate in its chain has fewer
    than 3 records, or when its p75 / median > 1.5:
    - the range is the median pass … the late pass: "~14:25–14:30" for the meeting,
      "~14:21–14:26" for its waiting steps;
    - the summary shows "All done between ~14:25 and ~14:30" when any meeting shows a range;
    - when both ends round to the same value, one time is shown.

    `first_estimate` is true when any rate used has no history. It adds "First estimate: it gets
    better after a few meetings".
  - The UI re-renders an ETA only when its rounded value changes, so it doesn't jitter.
  - **A failed step** removes its meeting from every ETA until Retry.
  - **While recording,** D4 decides the form.
  - **Before the first forecast** arrives (startup), ETAs read "estimating…".

### Routing and what this supersedes

- **D17 · Routes.**
  - `"processing"` leaves the `Screen` type, and `Processing.svelte` is removed.
  - Where #54 opened the processing screen, the stopped meeting's page opens instead (`open(id)`),
    with the panel's drain row until `finished`:
    - `stopping` always does;
    - `step` does only from the Live screen, as today;
    - so does Live's `onstop`.
  - `"activity"` is a new screen.
  - The "Record" nav item lights up only on the Live screen.
  - **Preview hashes:**
    - `#processing` → the meeting page with the panel;
    - `#failed` and `#back-to-back` keep their flows, ending on the meeting page;
    - `#list` stays;
    - new, one per Activity state of the mock: `#activity`, `#activity-b2b-cal`, `#activity-b2b`,
      `#activity-failed`, `#resumed`, `#activity-cpu`, `#activity-idle`, `#activity-first`.
  - The step row of the panel and the lane lists share one component, `StepRow.svelte`. The strip
    is `StepStrip.svelte`.

- **D18 · What this supersedes in 028.**
  - **D10** (processing screen; list chips; "two buttons"): replaced by D2, D7, D8.
    `ProcessingEvent` stays and gains fields (Implementation). Its `resource` gains the value
    `light` (D11), where 028 documents `gpu` / `cpu` / `disk`.
  - **D11**'s "a header activity view across all meetings" is out of scope there and in scope
    here (D9). D11's other items stand.
  - **The processing route** (`Screen = "processing"`, `Processing.svelte`, its hashes): replaced
    by D17.
  - **`028-assets/processing-mock.html`:** superseded by `030-assets/activity-mock.html`. The
    close-out of this spec adds a one-line pointer at the top of 028 and of that mock.

- **D19 · Out of scope.**
  - **The Speakers tab's re-run and the Notes tab's rewrite** still run inline, outside the
    scheduler (028 Known Gaps). They are not in Activity or the forecast.
  - **Two recordings at once.**
  - **A "run on" choice per process** (028 D12).
  - **Reordering the queue by hand.**
  - **A CLI view of the forecast.**

## Implementation

### Core (`fofoca-core`)

- `scheduler.rs`:
  - `Need::chip` → `"light"` (D11);
  - `WaitReason` and `Cause` (D13);
  - `Rates` (D15) with `Rates::from_metas(&[MeetingMeta])` and `Rates::record(&StepTime)`;
  - the pure `forecast(...)` (D14), built on the existing `next()`;
  - `Work` carries `duration_s` and the track lengths;
  - the runner keeps:
    - start times;
    - the meetings `resume()` re-queued and their steps started since (D11);
    - recent history and this session's preemptions;
  - it emits `forecast` after each `ProcessingEvent`, at `planned_end`, and on a 30 s tick while
    work is queued or a recording is live (D14).
- `pipeline/tracks.rs`: progress reports `(done, total)` windows.
- `pipeline.rs`:
  - `apply_outcome` writes the `StepTime` (D12);
  - each `run_step` returns its size (`input`, `unit`) and its model-load time with its outcome;
  - `took_s` excludes the load.
- The import's queueing write stores the probed `duration_s` (D15).
- `model.rs`: `step_times` on `MeetingMeta` (`#[serde(default)]`).
- `ProcessingEvent`'s `StepView` gains:
  - `started_at: Option<String>`;
  - `took_s: Option<f64>`;
  - `class: 1 | 2`, for "you asked";
  - `restarted: bool` (D11);
  - `windows: Option<(u32, u32)>`.

  Wait reasons and times come from the forecast, joined by (meeting, step) in the UI.

### Tauri (`app/src-tauri`)

- The `forecast` event and the `processing_forecast` command.
- The planned end for D4: when a recording starts with a `calendar_uid`, look up the instance whose
  start–end contains the recording's start in the calendar cache, and pass its `end` with
  `Scheduler::recording(on, cfg, planned_end)`. It is not stored in `meta.json`.
- The restart banner: a new `resumed_count` command returns how many meetings `resume()`
  re-queued at startup. `processing_state` keeps its shape. The UI reads the count once at mount
  and keeps it until the banner's OK.

### UI (`app/src`)

- **Logic, in `lib/processing.ts` with tests (type-only imports):**
  - names (D6);
  - strip classes (D8);
  - the row phrase and the panel header, with their orders (D7, D8);
  - panel row text (D7);
  - ETA and range formatting with the rounding rules (D16);
  - chip lines and their order (D10);
  - summary lines (D9);
  - wait-reason wording (D13);
  - notification batching and wording (D5).
- **Timeline geometry** in `lib/timeline.ts` with tests: the window and cap, bar positions, labels
  that fit, the "later →" count, and the after-the-recording axis.
- **Components:** `StepRow.svelte`, `StepStrip.svelte`, `ProcessingPanel.svelte`,
  `screens/Activity.svelte`. `App.svelte` gets the chip, the nav item and badge, the routes
  (D17), and the notification on unfocused windows (Tauri `getCurrentWindow().isFocused()`, read
  when the notification is sent).
- **`lib/fake.ts`:** a fake forecast and the hash states of D17. The mock's worlds
  (`030-assets/mock.src.html`, object `W`) are the reference data. The wire shape is D14's struct,
  not the mock's.

### Tests

- **Rates:**
  - median of the last 10 `took_s / input`;
  - per (kind, device, model);
  - the fallback defaults;
  - windows-per-second estimate before a track runs, per track;
  - the late rate: p75 from 3 records, median × 1.6 below.
- **`forecast` (pure):**
  - the swap layout at Stop matches 028's planning tests (`track_call` with `diarize`; `notes`
    after `speakers`);
  - a class 1 import goes first on the GPU and keeps Whisper loaded, so another meeting's `notes`
    waits behind it and its reason is `resource { user_first: Some(imported) }`;
  - the model load is added only when a model isn't loaded;
  - a failed step blocks its meeting's ETA and leaves `all_done_at` to the others;
  - recording with a planned end: nothing heavy before it, preempted steps run in full after it,
    every time is `At`;
  - recording without one, live Whisper on the CPU: a previous meeting's GPU steps get `At` times
    during the recording, and its heavy CPU steps get `AfterRecording` times starting at 0;
  - all-CPU while recording: everything `AfterRecording`, one heavy step at a time;
  - `gpu_both`: the free model slot is used while recording, with `At` times;
  - for each meeting, `done_at_late ≥ done_at` (per meeting, not per step: longer durations can
    reorder steps).
- **Wait reasons:**
  - one test per row of D13;
  - the order (a failed upstream step wins over a busy resource);
  - `track_you` behind its own `track_call` is `after`;
  - no class wording after `resume()`.
- **Persistence:**
  - `step_times` is written with a done outcome only, in `apply_outcome`, from the scheduler and
    the CLI;
  - a cancelled, discarded or `mark_done` run writes none;
  - an input of 0 or a notes run without a summary writes none;
  - `took_s` excludes the load;
  - old metas without it load.
- **Runner:**
  - a `forecast` follows every `ProcessingEvent`;
  - a recording start emits one with the live lane;
  - one is emitted at `planned_end` and on the 30 s tick with nothing running;
  - `restarted` is set on the first run of a step of a resumed meeting only.
- **UI logic:**
  - names, strip, phrase and header orders, rounding, ranges (one time when the ends round equal),
    chip order, summary lines;
  - notification batching: two finishes within 10 s → one; a failure is not held; no
    notification for a graph with no strip step; focused → toast only.
- **Live check on the reference laptop:**
  - two meetings back to back with the default layout;
  - record each meeting's ETA at Stop and the real end;
  - repeat after 5 meetings of history;
  - check that the whole chain stays within ~0.6–0.75× the meeting length.

  No error target is set: the error of the first estimate and the error with history are reported
  in the Implementation Notes.
- **Desktop-only checks** (the browser preview can't show them; evidence from the preview must
  say so, AGENTS.md):
  - the desktop notification with the window unfocused, and the toast alone when focused;
  - a recording started from a calendar event: "if the call ends at …", then the fallback once
    the end passes.

## Known Gaps

- **Work lost on a quit is not shown.** After a restart, the steps that were running at the quit
  are not drawn as lost, and the time fo-foca was closed is not shaded. Showing them needs a
  persisted step start in `meta.json` and an app heartbeat (the last time it was alive). Until
  then, the restart banner and the "restarted" label (D11) are all the user sees.
- **Inline runs are invisible** (D19). The Speakers re-run and the notes rewrite use the GPU or
  the CPU without the forecast knowing, so ETAs are optimistic while one runs.
- **The forecast ignores the live lane's own load on the CPU** outside the heavy slot. That
  matters only if concern 026 relaxes 028 D6.
- **Without a calendar end, phase-1 work is assumed done when the recording stops** (D14). If the
  recording stops earlier, the after-the-recording times are optimistic by the overlap.
- **The first estimate's defaults are placeholders** until the build measures them (D15).
- **Calendar ends are only as good as the event.** A call that overruns falls back to "after the
  recording" (D4), and its earlier promised time was wrong.
