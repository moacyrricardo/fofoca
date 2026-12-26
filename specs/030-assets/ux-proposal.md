# 028 UX rethink: steps belong to each meeting, plus an Activity screen with ETAs

Read-only investigation. Code refs are to the 028 build worktree
(`.worktrees/spec-028-build`, PR #54) unless they say `main`. No real meeting data was read.

---

## 1. What #54 has today

### UI
| Where | What it does | Ref |
|---|---|---|
| `Processing.svelte` | Full screen after Stop: mascot, title, **one meeting's** step list (state dot, title + detail, % bar, resource chip, Retry on failure), buttons **New recording / Back to meetings / Open the notes**. Before the first event it shows a made-up "Finish the live transcript" row. | `screens/Processing.svelte:17-52` |
| App routing | `Screen` includes `"processing"`. `stopping` and `step` session events jump to it, and `processingId` follows the meeting stopped last. The "Record" nav item lights up on it. Preview hashes `#processing #failed #back-to-back #list`. | `App.svelte:18, 140-147, 164-170, 238-243, 286, 318` |
| Meeting list row | `rowStatus()` → "Queued", or one chip per **running** step (title + %), or "X failed" plus a **Retry** button next to the row. Waiting steps and ETA are not shown. | `screens/Meetings.svelte:83-103`, `lib/processing.ts:45-52` |
| Meeting page | One card: spinner, "Processing recording", running step names, and "A step failed — **Retry it from the meeting list**". There is no step list and no Retry on the page. Export, notes, Speakers and audio actions are disabled while it processes. | `screens/MeetingView.svelte:29-35, 402-405, 391, 469, 534` |
| Toasts | "“X” is ready." / "<step> failed for “X”: …" when a meeting changes state | `App.svelte:60-70`, `lib/processing.ts:57-63` |
| Quit dialog | Counts the meetings still processing | `lib/processing.ts:77-81` |
| Sidebar status chip | "Ready" or "Recording" + whisper/LLM model + layout name; clicking it opens Settings | `App.svelte:293-301` |
| Fake | A stand-in scheduler: 400 ms ticks, one GPU model, one heavy CPU step, preemption, a forced notes failure | `lib/fake.ts:91-170` |

Main's `Processing.svelte` (`app/src/screens/Processing.svelte`) is the old linear version. It is driven by `live.steps` and has no states beyond done, running and todo.

### What the backend already exposes
- `ProcessingEvent { meeting_id, steps: [{ id, state, progress, resource, message? }], error? }`. It is sent on every change, and `processing_state` returns the current events of every meeting (`scheduler.rs:252-271`, `lib/types.ts:46-53`, `App.svelte:220`).
- `retry_step(id, step)`, `quit_now`.
- **Progress is real only for `track_call` / `track_you`.** It is the window index over total windows (`pipeline/tracks.rs:81-97`). Every other step jumps 0 → 1.
- `MeetingMeta.duration_s`, `queued`, `queued_at`, `skipped`, `steps_done` (ids only, `model.rs:107-149`).

### What the new UX needs and doesn't have
1. **No step timings are stored.** `steps_done` holds ids only. `took_s` exists in a `StepResult`, but only for manual speaker runs (`pipeline.rs:635-670`) and is never persisted. Without a history there is nothing to base an ETA on.
2. **No start time for a running step**, so the UI can't compute elapsed or remaining time from `progress`.
3. **No wait reason.** A `waiting` step could be waiting on a step of its own meeting, on a busy resource (whose step? which meeting?), on the live recording (D4/D6), or on a failed step upstream. `next()` knows this implicitly (`scheduler.rs:178-226`) but emits nothing.
4. **No cross-meeting view.** There's no queue order, no class (user-asked vs after-call), no record of which model is loaded on the GPU (`Busy.loaded` exists internally), and no forecast.
5. **"Light" steps are labelled `cpu`.** `Need::chip` folds `Light` into `"cpu"` (`scheduler.rs:64-70`), so `merge` and `speakers` would look like they compete for the processor in a lane view, though they never wait.
6. **The total window count** (`tracks.rs:83`) is the best predictor of Whisper time, but it is only exposed as a fraction.

---

## 2. Proposed UX

### 2.1 After Stop: land on the meeting itself
- At **Stop**, open **that meeting's page**, not a processing screen. The live transcript and live summary are already there to read. A **Processing panel** at the top shows the steps (2.3).
- During the live-tail drain (D9: Record is refused until the slot is freed), the panel shows one pseudo-step, "Saving the last seconds of audio". The record button reads **"● New recording" (disabled, "available in a moment")**.
- **New recording stays obvious** in three places:
  - the sidebar **Record** item, enabled whenever no recording is live (today it lights up on the processing screen, `App.svelte:286`);
  - a **"● New recording"** button in the meeting page's Processing panel header;
  - the Meetings hero form, unchanged.
- Notes, Speakers and Export stay disabled while processing, as today. The tabs say what is coming instead of looking broken: "Notes are being written · ready ~14:32", "Clean transcript arrives ~14:20 · this is the live one".

### 2.2 Meeting list row (compact)
- Replace the chips with a **step strip** of one small dot per user-visible step:
  - filled teal = done;
  - pulsing = running;
  - hollow = waiting;
  - red = failed;
  - dashed = skipped.
- Next to the strip: one short phrase and an ETA, for example
  - `Writing notes · ready ~14:32`
  - `Waiting for the graphics card · ready ~14:50`
  - `Paused for your recording`
  - `Notes failed` + **Retry** (already exists).
- `retention` and `screenshots` stay off the strip because they take seconds. `retention` also has a surprising name.
- Once done, the row goes back to "✓ Saved", as today.

### 2.3 Meeting page: full steps
A collapsible **Processing panel** replaces the card at `MeetingView.svelte:402-405`:

```
Processing · ready ~14:32 (about 18 min)                [● New recording]  [Activity →]
 ✓ Match screenshots              files      took 2 s
 ✓ Transcribe the call track      graphics   took 6 min
 ◐ Transcribe your mic track      graphics   62% · ~2 min left
 ◐ Find who spoke                 processor  running · ~1 min left
 ○ Name the lines                 —          after the two above
 ○ Write checked notes            graphics   waits for the graphics card · ~14:28
 ○ Tidy up audio (Settings → Storage)  files after notes
```

- **Each step row shows:** a plain name, the resource (graphics card / processor / files, as words, see §3), its state, and then:
  - **done:** "took N min";
  - **running:** "%" and "~N min left";
  - **waiting:** a reason and a projected start time;
  - **failed:** the message and an inline **Retry**. This fixes today's "Retry it from the meeting list".
- **Wait reasons, in plain words:**
  - "after Transcribe the call track" (a dependency in this meeting);
  - "waits for the graphics card: notes for *Kickoff cliente BH*" (busy with another meeting, which is clickable);
  - "paused for your recording, restarts from the beginning after it" (preempted, D5: partial work is discarded, so say so);
  - "waiting on the failed step above";
  - "you asked: goes first" (class 1).
- The panel collapses to one line, "Processed · took 23 min · details", when done. Keep the details: it is the per-meeting history and debug view.

### 2.4 The Activity screen (resources and queues)
**How to reach it**
- The **sidebar status chip** becomes its entry. It already describes the resources (models + layout, `App.svelte:293-301`), so pointing it at a resources screen is the natural move. Its states:
  - `● Ready · all caught up`;
  - `◐ Processing 2 meetings · done ~14:32`;
  - `● Recording · 2 waiting`.
- Plus a **nav item "Activity"** with a count badge while work exists.
- The chip's old Settings link moves to a "Change in Settings → Processing" link on the screen.

**Layout, top to bottom**
1. **Summary card:**
   - "All done by **~14:32** (about 25 min) · 2 meetings, 7 steps left";
   - a range when the estimate is uncertain: "14:25–14:45";
   - idle: "All caught up. Nothing is waiting." with the mascot.
2. **Timeline, one swimlane per resource.** Rows:
   - **Graphics card** (2 GB): shows the loaded model as a tag, "Whisper loaded";
   - **Processor**: the heavy slot;
   - **Quick work**: disk and light steps, a thin row;
   - in `gpu_both`, the Graphics card row splits into two sub-rows: Whisper and notes model.

   The x-axis is clock time with a **"now" line**:
   - left of now, solid bars of what already ran in the last ~30 min;
   - right of now, translucent or hatched **projected bars**, colored per meeting, labelled with the step's plain name.

   The bars *are* the scheduler's forecast, so the ETA is something you can see, not a magic number.
3. **Queues under each lane, as lists** (the readable twin of the timeline):
   - each lane has **Now** (the running step, meeting title, %, ~left), then **Next** in order (meeting, step, "you asked" tag for class 1, projected start);
   - a lane with nothing queued says "free".
4. **By meeting:**
   - one row per meeting with work: its compact step strip (as in the list), ETA, and Open;
   - failed meetings sort to the top with Retry.

**When a recording starts** (D4–D6)
- A coral **"Your recording"** bar fills the lanes the live lane takes, from now with an open, fading end. That is the whole Graphics card except in `gpu_both`, and always the Processor (D6).
- Running background steps flash and are sent back to their queue with "paused for your recording, starts over after".
- Their projected bars move to **"after the recording"**. The summary reads:
  - "Waiting for your recording · then about 25 min";
  - or, when the recording came from a calendar event with an end time: "if the call ends at 15:00, done ~15:25".
- Disk steps (screenshots scan) keep running in the Quick row.

### 2.5 States

| State | Status chip | Activity | Meeting page / row |
|---|---|---|---|
| **Idle** | Ready · all caught up | Summary "All caught up", empty lanes showing the layout, last 30 min of done bars | "✓ Saved" |
| **One meeting processing** | Processing 1 meeting · done ~14:32 | Lanes with projected bars | Panel + row strip with ETA |
| **Recording + backlog** | Recording · 2 waiting | Coral live bars; queued bars after the recording; "then about N min" | Rows "Paused for your recording"; Live screen unchanged |
| **Failure** | Processing · 1 needs a retry (warn color) | Failed step as a red block; dependents greyed with "waiting on a failed step"; that meeting has **no ETA** ("stopped: needs Retry") and is left out of "all done by" (summary: "done ~14:32, except 1 meeting that needs a retry") | Inline Retry; row Retry |
| **Resumed after restart** | Processing 2 meetings | One-time banner "Picked up where you left off: 2 meetings from before you quit". Interrupted steps show "restarted after fo-foca was closed" | Same as processing, with that note on the restarted step |
| **CPU-only layout** | Processing · done ~16:10 | One heavy lane (Processor) and the Quick row. No Graphics card lane, or a greyed "not used in this layout". While recording: "Nothing heavy runs while you record (keeps the recording safe). 3 meetings, about 1 h 40 min of work, wait for it." This makes D6's known gap visible | Rows "Waits until you stop recording" |
| **Re-run with nothing new** (D8) | — | Dropped steps vanish from lanes | Panel: steps "Not run: the new transcript had nothing new…" (existing `DROPPED` text) |

---

## 3. Pitfalls and judgement calls

**This reopens spec decisions D10 and D11.** D11 put "a header activity view across all meetings" out of scope, and D10 made the processing screen and the `028-assets/processing-mock.html` mock the UI's source of truth. Either amend 028 before #54 merges or write a follow-up spec (see Q1).

**An honest ETA needs new backend data**, so §1's gaps 1–3 are prerequisites. Here is how to compute it:
- **Store a per-step record** in `meta.json` when a step is recorded: `step_times: { <id>: { took_s, device, model, input } }`. Write it in the same `record_run_outcome` write. `input` is the step's size unit: audio seconds; for Whisper, the window count. Timings and counts only, so it is privacy-safe.
- **Rates by step × device × model**, the median of the last ~10 meetings, read at startup from the meetings' metas:
  - **Whisper steps: seconds per window, not per audio minute.** A request costs ~8–10.5 s on the MX230 almost regardless of length (spec 020 §Context), and only speech is packed into 30 s windows. Before a track runs, estimate windows as audio_s × (history windows per audio second). Fallback: speech ≈ 60% of the track → windows ≈ 0.6·audio_s/30. Once running: remaining = elapsed / i × (total − i), from `progress` + start time. The one data point: 376.9 s for a 638.2 s call (≈0.59×, 020 Impl Notes).
  - **diarize: per audio minute.** ~0.03–0.05× real time on the CPU (003, 022), ×2 with `separate_mic`.
  - **notes: fixed load + per transcript minute.** Model load is seconds on the GPU and **57 s on the CPU** (015). 32.1 s for a 75 s eval (005).
  - **convert: per audio minute.**
  - **merge, speakers, screenshots, retention:** a constant few seconds.
  - **A model swap on the GPU lane** (Whisper ↔ LLM in `swap`): a fixed cost added when the forecast changes the loaded model.
- **Fallback for the first run:** built-in MX230 defaults above, scaled by layout. The whole chain must stay inside the known ~0.6–0.75× meeting length. Label it "first estimate: gets better after a few meetings".
- **Forecast in Rust, not TS.** Simulate forward with the real `next()` (`scheduler.rs:178`), stepping a virtual clock with the estimated durations. That gives each step a projected start and end, each meeting an ETA, and the max as "all done". Emit it with the event (`forecast: { steps: [{meeting, step, start, end}], all_done_at }`). Re-implementing D2–D7 in TS would drift.
- **Uncertainty:**
  - round to 5 min; show "about N min" next to the clock;
  - show a range (p25–p75 of the history rates) when the history has fewer than 3 meetings or the spread is wide;
  - never count seconds down;
  - only re-render the ETA when it moves by more than 1 min, so it doesn't jitter;
  - a failed step removes its meeting from the overall ETA;
  - while recording, the clock time is unknowable without a calendar end, so say "after the recording".

**Too much detail for a non-technical user.** Default to words, not jargon:
- "Graphics card" and "Processor", never "VRAM", "llm", "asr" or "heavy slot";
- no MiB numbers on the main view; a small "details" disclosure can show "2 GB · Whisper large-v3-turbo loaded";
- the timeline must stay glanceable: at most ~2 h visible, bars labelled only when wide enough, tooltips for the rest;
- the list under each lane carries the full information for people who don't read charts.

**Step names in plain language.** `STEP_INFO` (`processing.ts:6-16`) is a good base. Add a short form for rows and bars:

| Step | Short form |
|---|---|
| `track_call` | Transcribe the call |
| `track_you` | Transcribe your mic |
| `merge` | Combine the tracks |
| `diarize` | Find who spoke |
| `speakers` | Name the lines |
| `notes` | Write notes |
| `screenshots` | Match screenshots |
| `retention` | Tidy up audio |
| `convert` | Prepare the file |

Hide `merge`, `screenshots` and `retention` from compact views.

**Light steps.** Show them in the "Quick work" row, not the Processor lane. That needs a `light` value for the chip (gap 5) or a client-side mapping by step id.

**Notification on completion.**
- Keep the in-app toast.
- Add a desktop notification (`api.notify` exists, `App.svelte:194`) **only when the window is unfocused**: "“Sync semanal” is ready: notes and speakers", or one batched "2 meetings are ready".
- Notify on failure too.
- Never notify for `retention`-only graphs.
- #53 re-review S5 noted the toast says "is ready" even when a re-run dropped its graph. Word that case "kept the earlier results".

**The old route.**
- Remove `"processing"` from `Screen`.
- `stopping` / `step` / Live's `onstop` (`App.svelte:140-147, 316`) open the meeting page instead.
- Map the preview hashes: `#processing` → the meeting page with the panel; `#back-to-back` / `#failed` keep working; add `#activity`.
- Mark `028-assets/processing-mock.html` superseded by the new mock.
- `Processing.svelte`'s step row becomes a shared `StepRow` component used by the meeting panel and the Activity lists.

**Inline runs are invisible.** The Speakers re-run and the notes rewrite still run outside the scheduler (028 Known Gaps). They won't appear in Activity, and their GPU/CPU use won't be in the forecast. Either show them as an "outside the queue" row or route them through the scheduler first.

**Lost work on preemption.** Cancelled steps start over (D5), so the timeline must not show a resumed bar as if the earlier part counted. The ETA after the recording includes the full step again.

**Startup forecast before history loads.** Show "estimating…" for under a second rather than a wrong number.

---

## 4. What the mock should contain

A clickable HTML facsimile of the real shell (sidebar + main, tokens from `app/src/app.css`: navy surfaces, teal accent, 14 px radius, dark only), with only the change applied. A state switcher in the annotation overlay.

1. **Sidebar status chip**, all four variants: Ready · all caught up / Processing 2 meetings · done ~14:32 / Recording · 2 waiting / 1 needs a retry. Plus the **Activity** nav item with a badge.
2. **Meeting page right after Stop**:
   - (a) draining: "Saving the last seconds", New recording disabled;
   - (b) processing: the panel with done, running (%, ~left), waiting (with reason + projected time) and Retry; tabs showing "ready ~HH:MM" placeholders;
   - (c) done: panel collapsed to "Processed · took 23 min · details".
3. **Meetings list**: rows with a step strip in four states (running with ETA, waiting for the graphics card, paused for recording, failed + Retry) next to normal "✓ Saved" rows.
4. **Activity: one meeting processing, swap layout.** Summary card, timeline lanes (Graphics card with "Whisper loaded" tag, Processor, Quick work), now line, projected hatched bars, lane lists, by-meeting rows.
5. **Activity: back-to-back.** Recording live (coral bars), the previous meeting's steps pushed to "after the recording", a preempted step marked "starts over", the calendar-end variant of the summary.
6. **Activity: failure.** Red block, greyed dependents, "done ~14:32, except 1 meeting that needs a retry", Retry working (the click turns it running, class 1 "you asked").
7. **Activity: resumed after restart.** The banner.
8. **Activity: CPU-only layout while recording.** A single heavy lane, "Nothing heavy runs while you record", and the backlog total.
9. **Activity: idle.** All caught up, the last 30 min of done bars.
10. **First-run estimate.** The summary with "first estimate" wording and a range.
11. **Desktop notification preview** (a static toast-like frame): "“Sync semanal” is ready".
12. **Transitions to make clickable:** Stop → meeting page; status chip → Activity; Activity meeting row → meeting page; wait-reason link "notes for *Kickoff*" → that meeting; Retry; "Start recording" in the Activity state switcher flips to state 5.

Use invented titles ("Sync semanal — produto", "Kickoff cliente BH") as the fake already does (`App.svelte:241-243`).

---

## 5. Open questions for the product owner

1. **Amend 028 / #54, or a follow-up spec?** *Recommend:* merge #54 with its current screen (it works and is reviewed), then write a new spec stacked on it: timings + wait reasons + forecast in the core, the new UX in the app. It reverses D10/D11, so the new spec says so, and 028 gets a pointer.
2. **Landing after Stop: the meeting page or the meetings list?** *Recommend:* the meeting page. The live transcript is readable at once, and the panel shows what's coming. New recording stays one click away in the sidebar and the panel.
3. **Name and entry of the new screen.** *Recommend:* "Activity", reached from the sidebar status chip (which today shows the hardware setup) and from a nav item with a badge. The chip's Settings link moves into the screen.
4. **ETA while recording.** *Recommend:* use the calendar event's scheduled end when the recording came from one ("if the call ends at 15:00, done ~15:25"), else "after the recording · then about N min". Never a guessed clock time.
5. **Desktop notifications on completion and failure?** *Recommend:* yes, only when the fo-foca window is unfocused, batched, and never for audio tidy-up. No new setting at first.
