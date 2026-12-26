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

  The chip's old Settings link moves to a "Change in Settings → Processing" link on the Activity
  screen.

- **D4 · While recording, the ETA uses the calendar event's end when there is one.**
  - When the recording was started from a calendar event (`calendar_uid` set) and the event has an
    end time, the forecast assumes the recording stops then: "If the call ends at 15:00, all done
    by ~15:30".
  - Otherwise no clock time is shown: "Waiting for your recording · then about 25 min".
  - When the calendar end has passed and the recording is still live, it falls back to the second
    form.
  - A clock time is never guessed.

- **D5 · Desktop notification on completion only when the window is not focused.**
  - The in-app toast stays.
  - When the fo-foca window is not focused, `api.notify` also sends a desktop notification for:
    - a meeting finished: "“Sync semanal” is ready", body "Notes and speakers are in.";
    - a step failed: "<Step> failed for “X”", body "Open fo-foca to retry it.".
  - Several finishing within 10 s are batched into one notification: "2 meetings are ready".
  - No notification for a graph of only `retention`.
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
  - **Header:**
    - "Processing · ready ~14:35 (about 15 min)";
    - "Processing stopped · a step needs a retry" when a step failed;
    - "Paused for your recording · ready ~15:30 if the call ends at 15:00" while recording.

    On the right: **● New recording** (disabled only while a recording is live or the tail drains)
    and **Activity →**. A caret collapses the panel.
  - **One row per step of the graph, in graph order:**
    - a state mark;
    - the long name;
    - the resource word;
    - what is happening:
      - **done:** "took N min" (seconds under a minute);
      - **running:** "62% · ~2 min left" with a thin bar, "running · ~1 min left" without
        progress; "you asked" for class 1; "restarted after fo-foca was closed" after a resume;
      - **waiting:** the wait reason (D13) and its projected start: "~14:30", "~14:30–14:40" for
        a range, "12 min after the recording" without a calendar end;
      - **failed:** the message and an inline **Retry**;
      - **waiting on a failed step:** "waiting on the failed step above", with no time;
      - **skipped or dropped:** the existing message (028's `DROPPED` text for a re-run with
        nothing new).
  - **Wait reasons name the other meeting as a link** to its page: "waits for the graphics card:
    *Kickoff cliente BH* goes first (you imported it)".
  - **When every step is done or skipped,** the panel collapses to one line, "Processed · took
    35 min · details". The wall time runs from `queued_at` to the last step's end. "details"
    re-opens the rows (took N min each), as the meeting's processing history.
  - **During the live-tail drain (028 D9),** before the graph exists, the panel shows one
    pseudo-row, "Saving the last seconds of audio", and New recording is disabled with "available
    in a moment".
  - **Tabs say what is coming** instead of looking empty, while their step is pending. Each gets a
    small "~14:33" next to its name and a dashed placeholder card in the body:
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
    - coral ring = paused for the recording;
    - red = failed;
    - dashed = waiting on a failed step, or skipped.
  - **Under it, one phrase and the ETA:**
    - "Transcribing your mic 82% · ready ~14:35". When several steps run, the graphics card's step
      is the one named;
    - "Waiting for the graphics card · ready ~14:30", when nothing of this meeting runs and its
      next step is on the GPU;
    - "Paused for your recording · ready ~15:30 if the call ends at 15:00";
    - "Waits until you stop recording", on an all-CPU layout while recording;
    - "Find who spoke failed", with **Retry** next to the row (as in #54), and no ETA;
    - "Queued", otherwise.
  - A finished meeting goes back to "✓ Saved".

### The Activity screen

- **D9 · Layout, top to bottom** (mock states 4–10):
  1. **Summary card:**
     - "All done by ~14:35 (about 15 min)", with "2 meetings, 10 steps left" under it;
     - with a failure: "Done ~14:35, except 1 meeting that needs a retry" (warn border). The failed
       meeting is left out of the time;
     - recording, by D4: "If the call ends at 15:00, all done by ~15:30", or "Waiting for your
       recording · then about 25 min";
     - all-CPU while recording: "Nothing heavy runs while you record", then "It keeps the recording
       safe. 3 meetings, about 1 h 40 min of work, wait for it". This makes 028 D6 visible;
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

     The x-axis is clock time from now − 30 min to the later of now + 30 min and all-done + 10 min,
     capped at now + 90 min, with a **now** line:
     - left of now, solid bars of steps that ran (from `step_times`, D12);
     - steps that were cancelled by a recording or lost to a quit are dashed outlines labelled
       "paused, starts over" or "lost when fo-foca closed";
     - the time fo-foca was closed is shaded;
     - right of now, hatched **planned bars** from the forecast (D14), one colour per meeting,
       labelled with the short name when wide enough, otherwise in a tooltip;
     - model swaps are small grey blocks;
     - with a range (D16), each planned bar has a dotted tail to its late end;
     - steps of a second or so (merge, speakers, screenshots, retention) are 5 px ticks.

     **While recording:**
     - a coral "Your recording" bar fills the lanes the live lane takes (028 D4), from the start
       of the recording:
       - the whole Graphics card except in `gpu_both`;
       - always the Processor, labelled "no heavy work" (028 D6);
     - with a calendar end, the bar ends there, with a dashed "call ends 15:00 (calendar)" marker,
       and planned bars follow it on the same axis;
     - without one, the bar fades to the right edge. The plan is drawn below, on a second axis that
       counts from when the recording stops ("+0 min … +30 min"), titled "After the recording — no
       end time is known, so the plan counts from when you stop".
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
  over.", with an **OK** that dismisses it for the session.

- **D10 · The status chip** keeps its three lines and its place at the foot of the sidebar:

  | State | Line 1 | Line 2 | Line 3 |
  |---|---|---|---|
  | Idle | ● Ready | all caught up | models |
  | Processing | ◐ Processing 2 meetings | done ~14:35 | models |
  | Failure | ● (warn) Processing 3 meetings | 1 needs a retry (warn) | models |
  | Recording | ● (coral) Recording | 2 waiting, or nothing waiting | models |
  | Tail drain | ◐ Saving your recording | the last seconds of audio | models |

  "models" is "large-v3-turbo · Qwen3.5-2B" (`shortModel`). The layout name moves into Activity's
  details. A click opens Activity.

### Backend data (prerequisites, in `fofoca-core`)

- **D11 · Light steps get their own value, and running steps their start.**
  - `Need::chip` returns `"light"` for `Need::Light`, so the UI's resource is
    `"gpu" | "cpu" | "light" | "disk"`.
  - The runner records each running step's start (`Instant` for arithmetic, RFC 3339 for the
    event).
  - The Whisper track steps report their total window count with their progress. The `progress`
    callback in `pipeline/tracks.rs` becomes `(done, total)`.

- **D12 · Step timings are stored in `meta.json`.**
  - New field `step_times: BTreeMap<String, StepTime>` (`#[serde(default)]`), where
    `StepTime { took_s: f64, device: "gpu" | "cpu" | "none", model: Option<String>, input: f64,
    unit: "windows" | "audio_s" | "transcript_s" | "none", ended_at: String }`.
  - It is written for a **done** outcome only, in the same `update_meta` as
    `record_run_outcome`'s. Skipped, failed, cancelled and discarded runs write nothing.
  - A new graph does not clear earlier entries. A step's entry is overwritten when it runs again.
  - `input` is the step's size:
    - Whisper steps: the window count;
    - `diarize`: the audio seconds separated, both tracks with `separate_mic`;
    - `convert`: audio seconds;
    - `notes`: the transcript's span in seconds;
    - the rest: `none`.
  - `model` is the model file stem.
  - Timings and counts only: no text, no names, no paths (AGENTS.md Privacy).
  - `fofoca-cli` writes it too when it runs a graph inline.

- **D13 · Wait reasons.** The waiting state of a step carries one reason, computed in the
  scheduler from the forecast (D14), never guessed by the UI:

  | Reason | When | Shown as |
  |---|---|---|
  | `after { steps }` | an input step of the same meeting isn't done | "after Transcribe your mic" ("… and Find who spoke" for two) |
  | `resource { meeting, step, user_first }` | inputs exist; the step before it on the same lane in the forecast belongs to another meeting | "waits for the graphics card: Transcribe your mic for *X*", plus "· you imported this, so it goes next" or "*X* goes first (you imported it)" when class decided it |
  | `recording { preempted }` | the live lane holds its resource | "paused for your recording, starts over after it" when preempted (028 D5: partial work is discarded, so say so), else "waits for your recording" |
  | `failed { step }` | an upstream step of the meeting failed | "waiting on the failed step above" |
  | `cpu_only_recording` | all-CPU layout and recording (028 D6) | "waits until you stop recording" |

  A step that `after` would describe, but whose inputs finish while its resource is still taken,
  shows the later of the two. The UI words them with the meeting titles. Each reason is a tagged
  enum serialized as `{ "kind": …, … }`.

- **D14 · The forecast is computed in Rust by simulating the real scheduler.** A pure function
  `forecast(state, busy, live, cfg, rates, now) -> Forecast` in `scheduler.rs` steps a virtual
  clock forward:
  1. At each instant it calls the real `next()` (028’s D2–D7 stay in one place; nothing is
     re-implemented in TS).
  2. It starts what `next()` returns, with estimated durations (D15), and adds a model swap cost
     whenever a GPU step needs a model other than the loaded one.
  3. It advances to the earliest end and repeats until every step of every graph has an end, or
     is blocked by a failed step.

  - **Recording:**
    - with a planned end (D4), the live lane is treated as holding its resources until then;
    - without one, `forecast` runs from a virtual "recording stops" instant 0, and the result is
      marked `relative` (times are seconds after the recording).

    Preempted steps run again in full.
  - **Output:**

    ```rust
    Forecast {
        computed_at: String,          // RFC 3339
        relative: bool,               // times are seconds after the recording stops
        recording: Option<RecordingPlan { since: String, planned_end: Option<String> }>,
        loaded: Vec<Model>,           // the Graphics card tag
        steps: Vec<PlannedStep { meeting, step, lane, start, end, end_late, reason: Option<WaitReason> }>,
        meetings: Vec<MeetingEta { meeting, done_at: Option<..>, done_at_late: Option<..>, blocked: bool }>,
        all_done_at: Option<..>, all_done_at_late: Option<..>,
        first_estimate: bool,         // D16 wording
    }
    ```

    Times are RFC 3339 strings, or seconds when `relative`. `end_late` comes from a second pass
    with late rates (D16). `blocked` meetings have no `done_at` and are left out of `all_done_at`.
  - **When it runs:** on every scheduler state change (the same moments a `ProcessingEvent` is
    emitted), when a recording starts or stops, and every 30 s while a step runs. It is emitted
    as a new `forecast` event and returned by a new `processing_forecast` command. The fake
    backend mirrors both.
  - **Recent history** for the timeline's left side: the scheduler keeps, in memory, the
    `step_times` entries that ended in the last 30 min. It also keeps the cancellations of this
    session (step, start, end, why: `recording` or `quit`) and the time between the previous
    quit and this start. These are emitted as `Forecast.past` (bars) and `Forecast.closed`
    (shaded interval). They are not persisted beyond `step_times`.

- **D15 · Durations.** Each estimate is a rate × the step's size.
  - **Rates** are keyed by (rate kind, device, model) and are the **median of the last 10**
    `step_times` records, read from every meeting's meta at app start and updated as steps finish:

    | Rate kind | Steps | Unit | Size before it runs |
    |---|---|---|---|
    | whisper | `track_call`, `track_you` | s per window | the track's audio seconds × the history's median windows per audio second; fallback `0.6 · audio_s / 30` (speech ≈ 60 %) |
    | diarize | `diarize` | s per audio second | audio seconds (both tracks with `separate_mic`) |
    | notes | `notes` | fixed load + s per transcript second | the meeting's duration |
    | convert | `convert` | s per audio second | the source's duration (ffprobe at import) |
    | constant | `merge`, `speakers`, `screenshots`, `retention` | s | 2 s each |
    | swap | a GPU model change | s | constant |

  - **A running step's remaining time:**
    - for the Whisper tracks, once `progress ≥ 0.1`: `elapsed / done × (total − done)`, from the
      start time (D11) and the window counts;
    - otherwise the estimate minus elapsed, never below 10 % of the estimate.
  - **First-run defaults** (no history), for the MX230 swap layout. The build measures them on the
    reference laptop and writes the numbers in the Implementation Notes. Until then they are
    placeholders:
    - Whisper on the GPU: ~9 s per window (spec 020: 8–10.5 s a request), CPU ×4;
    - diarize: 0.04 × audio (003, 022);
    - notes: 3 s load on the GPU, 57 s on the CPU (015), plus 0.5 s per transcript minute on the
      GPU and ×4 on the CPU;
    - convert: 0.02 × audio;
    - a GPU swap: 3 s (README benchmark).

    The whole after-call chain must stay within the known ~0.6–0.75× meeting length. One data
    point: the per-track transcript took 376.9 s for a 638.2 s call (020 Implementation Notes).

- **D16 · Uncertainty and display rules.**
  - Clock times are rounded **up** to 5 min ("~14:35"). Durations are rounded to 5 min ("about
    15 min", "about 1 h 40 min"). Nothing counts down seconds.
  - **A range** is shown when any rate in a meeting's chain has fewer than 3 history records, or
    when its p75 / p25 > 1.5. The range is the p25 pass … the p75 pass: "~14:25–14:30", and
    "All done between ~14:25 and ~14:30" on the summary. `first_estimate` is true when any rate
    used has no history. It adds "First estimate: it gets better after a few meetings".
  - The UI re-renders an ETA only when its rounded value changes, so it doesn't jitter.
  - **A failed step** removes its meeting from every ETA until Retry.
  - **While recording,** D4 decides the form.
  - **Before the first forecast** arrives (startup), ETAs read "estimating…".

### Routing and what this supersedes

- **D17 · Routes.**
  - `"processing"` leaves the `Screen` type, and `Processing.svelte` is removed.
  - `stopping`, `step` and Live's `onstop` open the stopped meeting's page (`open(id)`), with the
    panel's drain row until `finished`.
  - `"activity"` is a new screen.
  - The "Record" nav item lights up only on the Live screen.
  - **Preview hashes:**
    - `#processing` → the meeting page with the panel;
    - `#failed` and `#back-to-back` keep their flows, ending on the meeting page;
    - `#list` stays;
    - new: `#activity`, `#activity-idle`, `#activity-cpu`, `#resumed`.
  - The step row of the panel and the lane lists share one component, `StepRow.svelte`. The strip
    is `StepStrip.svelte`.

- **D18 · What this supersedes in 028.**
  - **D10** (processing screen; list chips; "two buttons"): replaced by D2, D7, D8. The
    `ProcessingEvent` stays and gains fields (Implementation).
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
  - `WaitReason` (D13);
  - `Rates` (D15) with `Rates::from_metas(&[MeetingMeta])` and `Rates::record(&StepTime)`;
  - the pure `forecast(...)` (D14), built on the existing `next()`;
  - the runner keeps start times, recent history and cancellations, and emits `forecast` after
    each `ProcessingEvent`;
  - a 30 s tick while a step runs.
- `pipeline/tracks.rs`: progress reports `(done, total)` windows.
- `pipeline.rs`: `record_run_outcome` writes the `StepTime` (D12) in its write. Each `run_step`
  returns its size (`input`, `unit`) with its outcome.
- `model.rs`: `step_times` on `MeetingMeta` (`#[serde(default)]`).
- `ProcessingEvent`'s `StepView` gains:
  - `started_at: Option<String>`;
  - `took_s: Option<f64>`;
  - `class: 1 | 2`, for "you asked";
  - `restarted: bool`;
  - `windows: Option<(u32, u32)>`.

  Wait reasons and times come from the forecast, joined by (meeting, step) in the UI.

### Tauri (`app/src-tauri`)

- The `forecast` event and the `processing_forecast` command.
- The planned end for D4: when a recording starts with a `calendar_uid`, look up the event's `end`
  in the calendar cache and pass it to the scheduler with `Scheduler::recording(on, cfg,
  planned_end)`. It is not stored in `meta.json`.
- The restart banner: `processing_state` also returns `resumed: usize`, the meetings re-queued at
  startup. It is non-zero only until the first `forecast` after the UI asked.

### UI (`app/src`)

- **Logic, in `lib/processing.ts` with tests (type-only imports):**
  - names (D6);
  - strip classes (D8);
  - the row phrase (D8);
  - panel row text (D7);
  - ETA and range formatting with the rounding rules (D16);
  - chip lines (D10);
  - summary lines (D9);
  - wait-reason wording (D13);
  - notification batching and wording (D5).
- **Timeline geometry** (window, bar positions, labels that fit) in `lib/timeline.ts` with tests.
- **Components:** `StepRow.svelte`, `StepStrip.svelte`, `ProcessingPanel.svelte`,
  `screens/Activity.svelte`. `App.svelte` gets the chip, the nav item and badge, the routes
  (D17), and the notification on unfocused windows (Tauri `getCurrentWindow().isFocused()`).
- **`lib/fake.ts`:** a fake forecast and the hash states of D17. The mock's worlds
  (`030-assets/mock.src.html`, object `W`) are the reference data.

### Tests

- **Rates:**
  - median of the last 10;
  - per (kind, device, model);
  - the fallback defaults;
  - windows-per-second estimate before a track runs.
- **`forecast` (pure):**
  - the swap layout at Stop matches 028's planning tests (`track_call` with `diarize`; `notes`
    after `speakers`);
  - a class 1 import goes first on the GPU and keeps Whisper loaded, so another meeting's
    `notes` waits behind it and its reason is `resource { user_first }`;
  - model swaps are added only on a model change;
  - a failed step blocks its meeting's ETA and leaves `all_done_at` to the others;
  - recording with a planned end: nothing heavy before it, preempted steps run in full after it;
  - recording without one: `relative`, starting at 0;
  - all-CPU while recording: everything after 0, one heavy step at a time;
  - `gpu_both`: the free model slot is used while recording;
  - late pass ≥ early pass.
- **Wait reasons:** one test per row of D13.
- **Persistence:**
  - `step_times` is written with a done outcome only, in the same write;
  - a cancelled or discarded run writes none;
  - old metas without it load.
- **Runner:** a `forecast` follows every `ProcessingEvent`; a recording start emits one with the
  live lane.
- **UI logic:** names, strip, phrases, rounding, ranges, chip lines, summary lines, notification
  batching (two finishes within 10 s → one), no notification for a retention-only graph,
  focused → toast only.
- **Live check** on the reference laptop:
  - two meetings back to back with the default layout;
  - record each meeting's ETA at Stop and the real end;
  - repeat after 5 meetings of history.

  The error of the first estimate and the error with history go in the Implementation Notes.

## Known Gaps

- **Inline runs are invisible** (D19). The Speakers re-run and the notes rewrite use the GPU or
  the CPU without the forecast knowing, so ETAs are optimistic while one runs.
- **The forecast ignores the live lane's own load on the CPU** outside the heavy slot. That
  matters only if concern 026 relaxes 028 D6.
- **The first estimate's defaults are placeholders** until the build measures them (D15).
- **Calendar ends are only as good as the event.** A call that overruns falls back to "after the
  recording" (D4), and its earlier promised time was wrong.
