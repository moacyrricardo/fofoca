Status: done
Branch: moacyrricardo/spec-028-processing-queues-build

# 028 — Processing queues tied to resources: record anytime, process in the background

> **Decided: option A** of the concern this spec grew from (one queue per process, a scheduler over
> resources), with each meeting's after-call work written as a **step graph**. Options B (one
> prioritized queue) and C (only free the recording slot at Stop, then grow into A) were dropped.
> The open questions were settled as D1–D12 below.
>
> **UI reference:** the build's first feature commit is a clickable mock,
> `028-assets/processing-mock.html`, a facsimile of today's processing screen
> (`app/src/screens/Processing.svelte`) and meeting list with only D10's change applied. It is the
> source of truth for the UI from then on.

## Context

fo-foca does four kinds of processing, and today they run as one chain owned by the recording. The
next meeting has to wait for that chain to finish.

**What happens today** (code on `main`):

- **One recording slot.** `start_recording` (`app/src-tauri/src/lib.rs`) refuses with "a recording
  is already running" while `state.session` is set.
- **The slot is held through the whole after-call chain.** After Stop, the session's thread runs
  the screenshot scan (027), the per-track transcript (020, each track mapped to meeting time,
  021), speaker separation (003/022; the mic track too when the meeting asks for it, 025), the
  final notes (005) and retention (011), and frees the slot only when it emits `Finished`
  (`session.rs`). Back-to-back
  meetings: pressing Record is **refused** while the previous meeting is still being processed.
  The only way out is to wait, or to quit and lose the in-flight processing.
- **The other queue is narrow.** `jobs.rs` runs `Import` and `Retranscribe` jobs first in, first
  out, in memory, and waits for a recording to end. Nothing else is queued, and a quit loses the
  queue.
- **Within a recording**, live Whisper and the summary model already take turns on the GPU (spec
  015's *swap* layout).

**The four processes and what each competes for:**

| Process | Engine | Main resource | Triggers |
|---|---|---|---|
| **Audio → text** | Whisper (`whisper-server`) | GPU (~824 MiB, large-v3-turbo) or CPU | live during recording; the after-call per-track transcript (020); re-runs; imports |
| **Text model** | Qwen3.5-2B (`llama-server`) | GPU (~1.4 GiB at 8K) or CPU | live recap and summaries; notes (005); later screenshot triage (027 phase 2) |
| **Diarization** | ONNX segmentation + CAM++ embeddings | CPU (several cores) | after the call; re-runs |
| **Screenshots** (027) | file scan; later the vision model | disk (light); GPU for triage | at Stop, when a meeting is opened |

**Hard constraints of the reference laptop** (4 cores, 2 GB MX230): the GPU holds one big model at
a time (spec 015); CPU work during a recording may cost mic samples (concern 026, not explained
yet); swapping models costs seconds.

**What the user asked for:** recording never waits; the live transcript comes first; everything
else accumulates and drains; nothing is lost across a quit or a crash; the app stays usable and
shows what's queued, running and done. Inside one meeting, steps that don't depend on each other
run at the same time when they use different resources, and **which resource a process uses
comes from the user's setup**, never from code.

## Decision

### The scheduler

- **D1 · One scheduler, one queue per process.** A new core module `scheduler.rs` replaces the
  worker in `jobs.rs`. It holds four queues, one per process: `asr` (Whisper), `llm` (the text
  model), `diarize`, `disk` (light file work: retention, and 027's scan when it lands). Each queued
  item is a **step** of one meeting. The scheduler starts a step when **all its inputs exist** and
  **its resource is free**; nothing else orders steps. It runs in the app for the app's lifetime,
  on its own thread; each running step runs on a worker thread of its own.

- **D2 · Resources and their capacity.** Three resources, read from the config **when a step
  starts** (Settings changes apply to the next step):
  - **`gpu`**: one model at a time, except layout `gpu_both`, where one Whisper and one text model
    may be loaded together. A step's GPU need is its model (`whisper` or `llm`).
  - **`cpu`**: **one heavy step at a time.** Heavy = diarization, Whisper on the CPU, the text
    model on the CPU. Light CPU work (assigning voices to lines, a merge) isn't counted.
  - **`disk`**: unlimited; disk steps never wait for another resource.

  A process's resource is the device spec 015 gives it: after-call Whisper on the device the
  per-track transcript uses today, the text model on `workflow.notes_device`, diarization on the
  CPU. No new "run on" setting in this spec (D12).

- **D3 · The step graph of one meeting.** After Stop, a meeting gets these steps (ids are what's
  stored and shown):

  | Step id | Needs | Process → resource |
  |---|---|---|
  | `track_call` | `system.wav` | asr |
  | `track_you` | `mic.wav` (none for imports) | asr |
  | `merge` | `track_call`, `track_you` done (or skipped) | light CPU |
  | `diarize` | `system.wav` only | diarize → cpu (heavy) |
  | `speakers` | `merge` (when in the graph) and `diarize` done | light CPU |
  | `notes` | `speakers` done (or skipped); else `merge`; else nothing (live text) | llm |
  | `retention` | every other step of the graph done or skipped | disk |

  Imports add `convert` (ffmpeg, cpu heavy) before everything else; it reads `import_source`
  (D8).
  Steps that are off in Settings (`transcript_after`, `speakers_after`, `notes_after`), or that the
  user skipped (Stop without a summary skips `notes`), are not added. A step that is skipped
  (models missing, audio gone, a fallback summary) counts as done for the steps after it and
  leaves the meeting `processed = false`, as today. "Too little was said for a summary" is not a
  skip: `notes` is done without one (D9).
  - **When the per-track transcript runs** (spec 020): after the call when `transcript_after` is
    on, and always when the live transcript is off (record-only: it is that mode's only
    transcription, 020 §6); always for Retranscribe and imports, whatever the toggle (020 §9,
    §10). Otherwise the live transcript is the saved one and `merge` isn't in the graph.
  - `track_call` and `track_you` each write their own result atomically
    (`transcript.track-call.jsonl`, `transcript.track-you.jsonl`), so one track can be done while
    the other waits, and a crash between them redoes only the missing one.
  - **`merge` publishes the transcript, whatever speakers and notes do.** It merges the track
    files with `merge_tracks` and writes `transcript.tracks.jsonl` and the saved transcript (the
    live one is kept as `transcript.live.jsonl`), and drops the old notes, which cite the
    transcript it replaced. An import has one track (Call) and merges it alone. So does a
    record-only meeting with one WAV: its only track is published, because there is no live
    transcript to keep (020 §8). `merge` is skipped and the live transcript stays the saved one
    (020 §8) when the audio is gone, when a recording with a live transcript has only one track
    stored, or when the tracks found no speech. A track step
    recorded as done whose file is missing fails `merge` instead of publishing the other track
    alone. The track files are removed only after `merge`'s outcome is recorded, so a `merge`
    cut short and run again gives the same transcript.
  - `diarize` writes the voice turns atomically to `turns.json`; `speakers` reads them. This splits
    today's `separate_speakers` into its two halves. The Speakers tab's re-run (`separate_speakers`
    as one call) keeps working.
  - `notes` reads the saved transcript, whatever produced it. With speaker separation off it
    needs `merge`. With both the per-track transcript and speakers off (live transcript on), it
    needs no step: the saved transcript is the live one, complete at `Finished` (D9). With the
    per-track transcript off, `diarize` still runs and `speakers` uses the live transcript, as
    today. `speakers` without
    `turns.json` (diarization skipped) is skipped.

  What this allows, by layout:
  - **swap (default):** at Stop, `diarize` starts on the CPU **while** Whisper transcribes the
    tracks on the GPU.
  - **Whisper on the GPU, text model on the CPU:** after `track_call`, `track_you` (GPU) and
    `diarize` (CPU) run together; `notes` (CPU) waits only for `speakers` and for the CPU.
  - **all CPU:** everything runs one heavy step at a time, in graph order.

- **D4 · The live lane comes first.** The recording session keeps its live Whisper and live
  summary model as today (018/019 later change how; this spec doesn't). While a recording is live,
  the scheduler treats as **taken**:
  - the devices of `cfg.live_devices()` (Whisper's, and the text model's when the live summary is
    on); on the GPU that's the whole GPU, whatever the layout, except `gpu_both`;
  - the **heavy CPU slot**, whatever the layout (D6).

  Background steps that need a taken resource wait. Steps that don't (disk work, a GPU step when
  the live lane is all on the CPU and `gpu_both`'s free model slot) may run.

- **D5 · Preemption: cancel and requeue.** When a recording starts, every running background step
  that holds a resource the live lane takes is **cancelled** and goes back to the front of its
  queue. Cancelling stops its model server (`ModelServer` drop), sets a cancel flag that
  diarization checks between windows, or kills and reaps an import's ffmpeg (`convert` holds the
  heavy CPU slot too). The step's partial output is discarded: every step writes its result
  atomically at the end, so there's none on disk. ffmpeg writes `system.wav.tmp`, which
  `convert` renames to `system.wav` only on success and removes when cancelled or failed.
  ffmpeg's diagnostics are read while it runs, keeping only the last few KiB, so a noisy decoder
  can't stall on a full pipe and hold the CPU slot. Cancelling must finish within
  **3 s**; the recording doesn't wait for it: capture starts at once, and the live lane's
  model load waits for the freed resource. Live models load lazily today, so this is the same
  wait as a cold start.

- **D6 · No heavy CPU work while recording.** Until concern 026 shows how much CPU the capture
  can lose without dropping samples, the heavy CPU slot is taken by every live recording (D4). A
  later spec can relax this with 026's numbers; the slot is one constant.

- **D7 · Order.** Inside a queue, steps run by **class**, then **age**:
  1. steps the user asked for now (a Retry, a re-run from the Speakers tab, Retranscribe, an
     import);
  2. after-call steps, oldest meeting first (by `queued_at`, D8).

  Ties within a meeting follow graph order. When the GPU holds a model, ready steps that use that
  model in the same class go first, so a queue of meetings doesn't swap models between every
  step. No ageing beyond that: class 1 only exists while the user waits for it.

### Persistence, recording and quitting

- **D8 · State lives in `meta.json`.** New fields, written with `update_meta` (atomic, as today):
  - `queued: Vec<String>`: the step ids still to run, set when the graph is built (at Stop, on an
    import or a re-run);
  - `queued_at: Option<String>`: RFC 3339 time it was queued (D7's age);
  - `steps_done` gains the new ids (`track_call`, `track_you`, `diarize`, `convert`,
    `retention`). `speakers` and `notes` keep their ids.

  A step moves from `queued` to `steps_done` in one `update_meta` after its output is written. At
  app start the scheduler lists meetings with `finished = true` and a non-empty `queued` and
  queues them again; steps already in `steps_done` are not re-run. No separate job journal.
  Meetings from before this spec (no `queued`) are never re-queued on their own.
  - **A new graph replaces the old run in one write.** Queueing a graph (Stop, Retranscribe, an
    import) writes `queued` and `queued_at`, removes the graph's step ids from `steps_done`,
    clears `skipped` and sets `processed = false` in one `update_meta`. A restart before that
    write sees the old, completed meeting; a restart after it runs the whole new graph, because
    none of its steps counts as done any more. The old results stay readable until the step that
    replaces them runs: `merge` replaces the saved transcript and drops the old notes, and
    `speakers` and `notes` rewrite theirs. An explicit request (Retranscribe, an import) also sets
    `finished = true` in that write. A recording cut short by a crash is then resumed like any
    other. A live recording is never queued: Retranscribe refuses it.
  - **An explicit re-run stops when it has nothing new.** When Retranscribe's `merge` is skipped
    (no speech found, one track left, audio gone), the rest of its graph is dropped in the same
    write. Speakers and notes are not redone on the old text, and retention doesn't run. The
    meeting keeps its previous results, is not `processed`, and the processing screen shows the
    reason, as before this spec (020 §9). The graph is marked as a re-run (`rerun` in `meta.json`)
    so the rule survives a restart. After-call graphs still go on with the live transcript.
  - **`speakers` uses only this run's turns.** When `diarize` was skipped in this graph,
    `speakers` is skipped too, even if an older `turns.json` is on disk.
  - **A step's results belong to its run.** Every new graph gets a number (`graph` in
    `meta.json`, raised by each new graph). A step started for graph *n* records its outcome only
    if *n* is still the current graph and the step is still queued. Otherwise its outcome is
    discarded, and nothing on disk changes. An output that later steps read (`diarize`'s turns)
    is written under the run's number (`turns.<n>.json`). It becomes `turns.json` only in the
    write that records that run's `speakers` outcome, and `speakers` runs only after `merge`
    has succeeded. So a dropped or replaced run leaves the published turns as they were, even
    when its `diarize` finished before the drop, and its leftover file is removed.
  - **A dropped run is let go once it has stopped.** When a re-run stops, its waiting and failed
    steps are dropped with it, and a running step (diarization next to the GPU transcript) is
    cancelled. It is never put back in a queue, re-run after a recording, or offered for Retry.
    The meeting stays "being processed", and a new Retranscribe is refused, only until that step
    has stopped. A restart finds nothing queued and runs nothing.
  - **A manual run reconciles its skip.** The Speakers tab and `fofoca-cli diarize` run
    `diarize` and `speakers` outside any graph. A success there clears an earlier skip of that
    step, so a skip left by a graph (models missing at the time) doesn't block the fresh turns.
  - **Failures aren't stored.** A failed step stays in `queued`, and the steps after it wait. The
    UI shows it as failed, with Retry. After a restart it runs again on its own, like an
    interrupted step, and shows Retry again only if it fails again.
  - **Imports are admitted before conversion.** The import command creates the meeting, then
    writes in one `update_meta` its graph (`convert` first), `finished = true` and
    `import_source`, the full path of the chosen file. `imported_from` stays the file name, for
    display. Two files with the same name are two paths, so each import converts its own file.
    `import_source` stays in `meta.json` only until `convert` is recorded done, and is then
    removed. It is never shown, exported or logged. A quit before conversion resumes `convert`
    from that path. If the file has moved, `convert` fails and shows Retry. A crash between
    creating the meeting and that write leaves an empty, unfinished meeting with nothing queued,
    because no audio was copied yet: the user imports the file again.

- **D9 · Recording never waits for processing.** `start_recording` refuses only while **another
  recording is live**. At Stop, the session writes the WAVs, `finished = true`, `queued` and
  `queued_at`, emits `Finished`, and frees the slot. Only then is the meeting handed to the
  scheduler, so no step of it is dispatched while the slot is held. The
  after-call chain in `session.rs` (per-track transcript, speakers, final summary, retention)
  moves out of the session into the steps of D3. Two recordings at once stay out of scope.
  - **What Stop still waits for: the live tail.** The session drains the live lane itself. Capture
    stops, and the buffered audio is appended to the WAVs and transcribed live, chunk by chunk.
    Then the WAVs are finalized. Only then does it write `finished` and `queued`, emit
    `Finished` and free the slot, in that order. Record is refused while the tail drains ("a
    recording is already running"). The drain lasts as long as the live lane's backlog, as it
    did before this spec. Handing the tail to a background step is 018/019's per-track live
    worker (D11).
  - The scheduler receives the meeting only after `Finished`. No step of it starts earlier, so
    its steps read finalized WAVs and a complete live transcript. Other meetings' steps keep
    running during the drain. The live lane's resources stay taken until the slot is freed.
  - A recording that failed to save (a WAV write or its finalization) still gets its graph, with
    the failure recorded as skipped, so it is never `processed` and its audio is kept. If the
    Stop write itself fails, nothing is queued and "quit after save" doesn't quit.
  - **Quitting** doesn't wait for background work: running steps are abandoned (no partial output,
    D5) and resume on the next start (D8). The existing "quit after save" waits only for the stop
    write, not for processing. The quit dialog says how many meetings are still being processed
    and that they continue next time.
  - **Retention (011)** is the graph's last step (`retention`). It needs every other step done or
    skipped, so a failed step holds it, and the audio, until a Retry succeeds. The policy is then
    applied once, after the final outcome. `processed` follows spec 011. It is settled in the
    write that leaves only `retention` queued, so the policy check sees it: true when every
    other step is done. When `retention` is the whole graph (live transcript on; per-track
    transcript, speakers and notes off), that write is the Stop write itself, so a restart
    before `retention` runs still finds the meeting `processed` and applies the policy. A
    skipped step (models missing, audio gone, a fallback summary, a recording that failed to
    save, a live transcript that lost speech with no per-track transcript to replace it) leaves
    it false, so `after_processing` keeps the audio for a re-run.
    "Too little was said for a summary" is not a skip: `notes` is done without a summary, as 011's
    Implementation Notes say. Sweeps outside the graph (app start, a Settings change, the `days`
    policy) never delete the audio of a meeting that still has a step other than `retention`
    queued. Once its graph is done, `days` applies by age as before.

### What the user sees

- **D10 · Processing screen and meeting list** (from the mock):
  - **Processing screen:** after Stop it shows this meeting's steps with their state
    (waiting / running / done / skipped / failed), progress when known, and the resource chip
    (`GPU`, `CPU`, `disk`). Several steps can be running at once. Two buttons, both enabled at
    once: **New recording** and **Back to meetings**. Processing goes on either way.
  - **Meeting list:** a meeting being processed shows "Queued" or the running steps, as imports do
    today. A failed step shows **Retry** (D7 class 1).
  - **Events:** the `job` event becomes `ProcessingEvent { meeting_id, steps: [{ id, state,
    progress, resource }], error? }`, emitted on every state change. The fake backend mirrors it
    and plays a back-to-back meeting: a second recording started while the first is processing.

### Settled from the concern's open questions

- **D11 · Out of scope here:** the live lane's own lag UI and 018/019's per-track live worker
  (the live lane stays inside the session); two recordings at once; a header activity view
  across all meetings (the list and the processing screen cover it); "the open meeting first"
  ordering.
- **D12 · Resources come from 015's settings as they are.** No per-process "run on" setting yet;
  diarization is CPU-only (no ONNX GPU provider). A later spec can add per-process choices; the
  scheduler reads the mapping from one function (`resources_for(step, cfg)`), so that spec changes
  one place.

### 021, 025 and 027 in the graph

All three landed on `main` before this spec was built, so it takes in their after-call work:

- **021's track alignment is part of the steps that read a track.** Each track step maps its
  lines, and every word, from its track's file time to meeting time through that track's map
  (`timing.json`; without it the map is the identity) before it writes its file. `merge` then
  joins lines that are already in meeting time. `diarize` maps each track's turns the same way
  before writing them, so `speakers` compares meeting time with meeting time. The final
  `timing.json` is written while the session finalizes the WAVs, before the Stop write, so every
  step finds it. The meeting's duration in the Stop write is 021's recorded duration.

- **025's mic separation is part of `diarize`.** `diarize` separates the call track and, when the
  meeting asks for it (`separate_mic`), the mic track too, each on its own. It writes both turn
  sets to its run's turns file. A separate `diarize_mic` step would buy nothing, because the
  heavy CPU slot runs one step at a time. `speakers` puts both on the lines (025's `assign`) and
  publishes in 025's order: the mic choice first when it turns it off, then the transcript, then
  the speaker list. 025's fallback stays: when the mic is asked for but its audio is gone, the
  call is still separated, the mic is turned off, and the step's message says why. The
  resource is unchanged: `diarize` → cpu (heavy), for one track or two.
- **Manual speaker runs hold the meeting.** 025's `Jobs::hold` becomes `Scheduler::hold`: the
  Speakers tab's re-run and its mic switch hold the meeting while they run. A held meeting
  takes no graph, and a meeting with a graph can't be held, so two runs never write over each
  other.
- **027's stop scan is a disk step, `screenshots`.** It is added to the after-call graph (not to
  re-runs or imports) when screenshots are on at Stop. It needs no step and runs right after
  `Finished`, so Stop no longer waits for it. The scan reads the setting again when it runs
  (027 D5). The Stop write also sets `ended_at` and closes a pause left open, at Stop's press
  time (027 D4). The recording lock is released right after that write and before the scan
  (027 D17). A scan error is a notice, as it was in the session: the step is done, and it
  holds neither retention nor `processed`. The scan on opening a meeting is unchanged.

## Implementation

### Core (`fofoca-core`)

- `scheduler.rs`:
  - pure planning: `fn next(steps: &[StepState], busy: &Busy, live: Option<LiveLane>, cfg) ->
    Vec<StepRef>` decides which ready steps start now. All of D2–D7 lives here, tested without
    threads;
  - the runner: a thread that owns the queues, calls `next` on every change, spawns a worker per
    started step, cancels on recording start (D5), and emits events;
  - `resources_for(step, cfg)` (D12);
  - `Scheduler::recording(on, cfg)` replaces `Jobs::set_recording`.
- `pipeline.rs` / `pipeline/tracks.rs`: one function per step id (`run_step(store, cfg, id, step,
  cancel)`), each writing its output atomically and then moving the step from `queued` to
  `steps_done`. `separate_speakers`, `retranscribe` and `run_import` stay as entry points that
  build a graph; the CLI runs a graph **inline**, in dependency order, without the scheduler, so
  `fofoca-cli retranscribe`, `import` and `record` behave as today.
- `session.rs`: the after-call chain leaves; Stop writes `queued` and emits `Finished`. The app
  frees the slot and only then hands the meeting to the scheduler.
- `jobs.rs`: removed, its import and retranscribe entry points move onto the scheduler.
- `model.rs`: `queued`, `queued_at` on `MeetingMeta` (`#[serde(default)]`).

### Tauri (`app/src-tauri`)

- `start_recording` checks only for a live recording (D9).
- The scheduler starts with the app, re-queues persisted work (D8), and is told when a recording
  starts and stops.
- A `retry_step(id, step)` command (D10); the quit dialog's count of meetings in processing.

### UI (`app/src`)

- The mock first (`specs/028-assets/processing-mock.html`), then `Processing.svelte`, the meeting
  list row, the `ProcessingEvent` type, its fake. Logic (step states → labels, what's enabled) in
  `app/src/lib/*.ts` with tests.

### Tests

- **Planning (pure):**
  - at Stop in `swap`: `track_call` and `diarize` start together; `notes` waits for `speakers`;
  - GPU Whisper + CPU text model: after `track_call`, `track_you` and `diarize` together; `notes`
    waits for the CPU;
  - all CPU: one heavy step at a time;
  - recording live: no heavy CPU step starts; GPU steps wait except where D4 allows;
    `gpu_both`'s free slot;
  - order: class 1 before class 2; oldest meeting first; the loaded model's steps first.
- **Runner:**
  - a recording start cancels a running GPU step and a running diarization within 3 s, nothing
    partial is left, and both rerun after the recording;
  - a cancelled `convert` leaves neither `system.wav` nor its `.tmp`, and runs again; a
    converter that writes a lot to stderr still finishes, fails or is cancelled in time;
  - two meetings back to back: the second recording starts while the first is processing, and both
    end processed;
  - restart: a scheduler dropped mid-graph and started again on the same store runs only the
    steps still `queued`;
  - a failed step leaves the rest of the graph waiting on it; Retry runs it first.
- **Steps:** each step's output is atomic (a failing write leaves none of it, the test pattern of a
  directory at `<file>.tmp`), and a step re-run gives the same result.
- **Session:** Stop frees the slot before any processing step runs; a failed save is never
  `processed`; with only `retention` queued, a restart before it runs deletes the audio of a
  successful call and keeps that of a failed save or of a live transcript that lost speech.
- **UI logic and fake:** step states, buttons enabled while processing, the back-to-back flow.
- Real-model checks stay `#[ignore]` with env-var inputs. The **live check** on the reference
  laptop: two meetings back to back with the default layout, then a quit during processing and a
  restart. Record the timings in the implementation notes.

## Known Gaps

- **A failed final `timing.json` write is handled like a failed save** (spec 021). On `main`, it
  stopped the after-call chain. Here the graph still runs, with the last periodic `timing.json`
  (written every minute while recording), but the meeting is never `processed` and keeps its
  audio, so Retranscribe can redo it. It is a disk-write failure, so a separate path for it
  wasn't added.
- **The app and the CLI can process the same meeting at once** (no cross-process step lock). The
  CLI runs graphs only when asked; a lock can follow the `meta.json` cross-process lock already
  noted after spec 025.
- **Stop still waits for the live tail, against "recording never waits".** The session
  transcribes the buffered audio left at Stop before it frees the slot (D9), so Record is refused
  for that moment ("a recording is already running"). The wait is as long as the live lane's
  backlog, as before this spec. Accepted for now (review of #53, S7). It goes away when the tail
  moves to a background step with 018/019's per-track live worker.
- **No test of a slow last chunk at Stop.** Neither a delayed last live chunk nor a Record
  pressed during the drain (with a ready disk step) is tested. That needs a fake Whisper server
  in the session test harness (review of #53, S7).
- **Heavy CPU work is simply off during recordings** (D6) until 026 is explained, so on an all-CPU
  setup nothing after-call runs during a long day of back-to-back calls.
- **The Speakers tab's re-run and the Notes tab's rewrite still run inline**, outside the
  scheduler, as before this spec. They don't wait for the heavy CPU slot, and a re-run started
  during a recording breaks D6. Routing them through the scheduler as class 1 is a follow-up.
  While a meeting is being processed, both refuse to run.
- **Two Whisper servers at once share `whisper-server.log`**: a live lane on the CPU next to a
  background step on the GPU. The second one truncates the first one's log.

## Implementation Notes

### How the build differed from the spec
- **A `merge` step (light CPU) was added** between the track steps and `speakers` (written into
  D3 after the spec review, #53 S2). It turns
  `transcript.track-call.jsonl` and `transcript.track-you.jsonl` into `transcript.tracks.jsonl`
  and the saved transcript, then removes the per-track files. The spec had `speakers` merge the
  tracks, but then "speaker separation off" would have no merged transcript. `speakers` now needs
  `merge` and `diarize`, and `notes` needs `speakers` or `merge`. `merge` also applies spec 020's
  "keep the live transcript" rules, and the track steps check the same rules up front, so a
  meeting with one track stored doesn't spend minutes on Whisper for nothing.
- **Two meta fields beyond D8.**
  - `skipped`: the steps of the current graph that were skipped. A meeting is `processed` once only
    `retention` is left and `skipped` is empty, and this holds across a restart.
  - `import_source`: the imported file's full path. `imported_from` holds only the file name, and
    a `convert` resumed after a quit needs the path. Written into D8 after the spec review (#53
    S3). Since then it is removed in the same write that records `convert` done
    (`imports_cut_before_conversion_convert_their_own_same_named_files`).
- **Imports are `finished` when they are queued**, so an import cut by a quit is picked up at the
  next start (D8 re-queues `finished` meetings only).
- **Threads.** Whisper and the text model each have a worker thread that lives as long as the
  scheduler (the asr and llm lanes). This keeps a server loaded between consecutive steps (D7).
  A server dies with the thread that started it (spec 013), so per-step threads would kill it.
  `diarize` and disk/light steps get a thread each.
- **Cancellation (D5).** Starting a recording sets the step's cancel flag and stops its lane's
  server. Diarization checks the flag between segmentation windows and embeddings, ffmpeg is
  killed, and a server that is still loading gives up. The session's first live model load waits
  up to 3 s for the cancelled steps to stop (`Session::start_gated`, `Scheduler::wait_released`).
  Capture starts at once.
- **The final summary moved out of the session** into the `notes` step. If checked-notes
  extraction fails, the step writes a plain summary and counts as skipped, as the session did.
  The parse error isn't shown or stored. `Store::set_final_summary` replaces the final summary, so
  re-running the step never adds a second one.
- **Retention outside the graph** (the startup sweep, a Settings change) now leaves alone any
  meeting with a queued step other than `retention`. This was found in the eval.
- **D7.** A Retry makes the whole meeting class 1, not only the retried step. The Speakers-tab
  re-run stays an inline call (see Known Gaps).
- **CLI.** `retranscribe`, `import`, `record`, `diarize` and `transcript use` build their graph
  and run it inline in graph order (`pipeline::run_queued`). They print the same reports as
  before. After a failed step the CLI drops the rest of the graph (`abandon`), so the app never
  picks up a graph the CLI gave up on.
- **UI.**
  - `Finished` no longer opens the meeting. The processing screen keeps following its steps and
    offers "Open the notes" when they are done.
  - The quit dialog also appears without a recording when meetings are still being processed, and
    then offers Quit (`quit_now`).
  - New commands: `retry_step`, `processing_state`, `quit_now`. The `job` event is now `processing`.
- `pipeline::transcribe_tracks` has no production caller left. It stays as the inline
  composition that spec 020's regression tests exercise.

### Review fixes (PR #54)
- **S1, a restart could publish one track alone.** `merge` removed the call track's file before
  the mic track's and before its outcome was recorded, so a quit in between re-ran `merge` on the
  mic track only, reported success, and let retention delete the audio. The per-track files now
  stay until `record_outcome` has written the merge's outcome, and a merge that finds no file for
  a track step recorded as done fails instead of publishing the other track
  (`a_merge_cut_before_its_outcome_publishes_both_tracks_on_restart`).
- **S2, a stale Quit prompt could end a new recording.** The prompt opened during processing (no
  recording) stayed up when a recording then started from the tray or the calendar, and its Quit
  exited at once, without saving the WAVs. `quit_now` (and the tray's direct quit) now decide
  under the `starting` lock that no recording runs or is starting, and from then on
  `start_recording` refuses. The UI closes the prompt on `Started`
  (`quit_now_is_refused_while_a_recording_runs_or_starts`, in the Tauri crate).
- **S3, a failed save could authorize deleting the audio.** A WAV append or finalization error
  took the normal hand-off. With the live transcript on and the three after-call options off,
  only `retention` was queued, so the meeting was `processed` and "after processing" deleted
  what was saved (the base set `processed = false`). The hand-off now records the failure as
  `capture` in `skipped`, in the same write as the graph, so the meeting is never `processed`
  by it. If that write fails, the meeting is saved `finished` with nothing queued, and "quit
  after save" stays open with an error instead of quitting (`saved_for_quit`). Tests:
  `a_failed_save_never_authorizes_deleting_the_audio`, `quit_after_save_waits_for_a_stored_graph`.
- **S4, a restart ignored Retranscribe on an unfinished meeting.** Retranscribe accepts audio a
  crash left behind (`finished = false`), but neither the app nor the CLI set `finished`, so
  the next start never resumed the graph, and success never set it as the base did. Both now
  queue through `pipeline::queue_rerun`, which sets `finished = true` in the graph's write. A
  live recording is still refused, and an unfinished meeting nobody asked for is still left
  alone (`a_requested_recovery_resumes_after_a_restart`).
- **S5, a noisy conversion could stall the heavy CPU slot.** `convert` piped ffmpeg's stderr but
  read it only after ffmpeg exited. A decoder writing more than a pipe holds blocked on the
  write, never exited, and held the slot until a recording cancelled it. stderr is now read on
  its own thread while ffmpeg runs, keeping the last 4 KiB for the error message. Test:
  `a_noisy_converter_neither_stalls_nor_floods_the_error` (1 MiB of stderr: success, failure,
  and cancelled in under 3 s).
- **#53 S4, "too little was said" kept the audio.** The build had `notes` skip a meeting too short
  for a summary, so `after_processing` never deleted its audio. Spec 011 and the base counted it
  as processed. `notes` is now done in that case, with the same notice
  (`notes_with_too_few_words_are_done_and_retention_follows_processed`).
- **#54 re-review S6, a failed live transcript could lose the only audio.** With the live
  transcript on, the after-call transcript and speakers off, and notes asked for, a Whisper that
  didn't start or a failed chunk left no words. `notes` then counted "too little was said" as
  done, the meeting was `processed`, and retention deleted the audio. The session now notes any
  speech that missed the live transcript. When no `merge` in the graph replaces that transcript,
  the hand-off records `live_transcript` in `skipped`, so the meeting is never `processed` and
  keeps its audio. A call that really was short is still processed
  (`a_failed_live_transcript_without_a_replacement_keeps_the_audio`).
- **#54 re-review S7, a failed import showed its path.** A file moved away before conversion
  failed with an error naming its full path and ffmpeg's text, which the processing screen
  showed, against D8. The error now names neither and says to Retry once the file is back
  (`a_failed_conversion_shows_no_path`). ffmpeg's stderr is still drained, but no longer kept.
  `import_source` was cleared in a second write after `convert`'s outcome, so an interruption
  between the two kept the path. It is now cleared in the outcome's own write.
- **#53 re-review S2.** The spec now says where `notes` gets its text without `merge` and that
  record-only publishes its one track. The build already did both. New test:
  `notes_without_merge_or_speakers_run_on_the_live_text`. The single-track case is
  `record_only_and_import_have_no_live_backup`.
- **#53 re-review S4, checked: `processed` is already set before retention runs.** `settle` runs
  in the write that records the last step before `retention`, so the default policy's check sees
  it. `notes_with_too_few_words_are_done_and_retention_follows_processed` (short call) and
  `a_failed_live_transcript_without_a_replacement_keeps_the_audio` (short success and failure,
  through retention) cover both cases. Only the spec text changed: D3 no longer calls too few
  words a skip.
- **#53 re-review S5, an app Retranscribe with nothing new redid speakers and notes on the old
  text.** The CLI already stopped there; the app went on. `queue_rerun` now marks the graph
  `rerun` (reset by any other graph). A skipped `merge` in such a graph clears the rest of
  `queued` in the same write. The scheduler shows the dropped steps as skipped and lets the
  meeting go, the earlier results stay, and the meeting isn't `processed`. `run_queued` re-reads
  the queue before each step. `speakers` is skipped when this run's `diarize` was, instead of
  reading an older `turns.json`. Tests: `a_skipped_merge_stops_a_rerun_and_speakers_ignore_old_turns`,
  `a_rerun_with_nothing_new_stops_after_merge`. Not changed: the list's toast still says the
  meeting "is ready" when such a re-run ends. The processing screen shows the reason.
- **#53 re-review S4 (round 3), checked: a graph of only `retention` is settled at Stop.**
  `queue_graph` runs `settle` in the Stop write, so with the live transcript on and the other
  after-call steps off, the meeting is `processed` before `retention` runs. A restart in
  between still deletes the audio of a successful call, and keeps it after lost speech or a
  failed save (`retention_alone_is_settled_at_stop_and_survives_a_restart`). Spec text and
  test only.
- **#53 re-review S5 (round 3), a dropped re-run could still write.** A Retranscribe runs
  `diarize` next to the GPU transcript. When `merge` dropped the graph, a late `diarize` could
  still replace `turns.json` and record itself done, also into an immediate retry's graph. Each
  graph now has a number (`graph`, raised by `queue_graph`). The scheduler records an outcome
  with `record_run_outcome`, which checks under the meta lock that its graph is current and the
  step still queued. A graph's `diarize` writes `turns.<n>.json`, which becomes `turns.json` in
  its `speakers` outcome's write, and a dropped run's file is removed. The CLI and the Speakers
  tab run outside graphs and still write `turns.json` directly
  (`a_dropped_rerun_never_publishes_or_records_late`).
- **#54 re-review S8, a dropped re-run could still block the meeting.** Only waiting steps were
  retired when `merge` dropped the graph. A `diarize` that had failed kept the meeting
  "processing", which blocked Retranscribe, and its Retry ran discarded work. A running one was
  put back in its queue by a recording and ran again after it. Now a failed or waiting step of
  the dropped graph is retired at once. A running one is cancelled and marked dropped, so
  whatever it returns, it ends skipped, never requeued or retried. The meeting is let go once
  it has stopped (`a_dropped_rerun_retires_failed_and_running_steps`: both orders, a recording
  in between, and a restart).
- **#54 re-review S9, an old skip blocked a manual speaker run.** After diarization was skipped
  in a graph (models missing), running it by hand (the Speakers tab, `fofoca-cli diarize`) wrote
  fresh turns. But `mark_done` left `diarize` in `skipped`, and the guard added for #53 S5 then
  refused them. `mark_done` now clears that step's skip, and the guard applies only inside a
  graph (`a_manual_speaker_run_clears_the_graphs_skip`). Neither path goes through the queue.
### 021, 025 and 027 in the graph (rebased onto `main`)
`main` gained spec 021 (track alignment), 025 (mic separation after the call), 027
(screenshots: a scan at Stop) and #60 (replay) while this was in review. The build was rebased
onto it twice and takes their after-call work in, as "021, 025 and 027 in the graph" says:
- **021.** Each track step maps its lines and words through its track's map
  (`to_meeting_time`, the identity without `timing.json`) before writing its file, on the
  scheduler's path and in the CLI's inline `transcribe_tracks`. `diarize` maps each track's turns
  (`turns_to_meeting`). The session writes the final `timing.json` after finalizing the WAVs and
  before the Stop write. The Stop write's duration is 021's recorded duration. 021's tests came
  along (`mapped_lines_merge_in_real_order_after_a_mic_drop`,
  `timing_json_maps_the_join_and_its_absence_keeps_it`,
  `speaker_turns_mapped_through_the_call_map_land_on_the_right_lines`).
- **025.** `diarize` separates the call track and, with the meeting's `separate_mic`, the mic
  track too. It writes `{call, mic, mic_off}` to its run's turns file. `speakers` assigns both
  (025's `assign`) and publishes in 025's order (`publish_speakers`). The step mark is the
  recorded outcome, or `mark_done` after a manual run. The manual `separate_speakers` returns
  025's per-track counts and note. `Jobs::hold` became `Scheduler::hold`: the Speakers tab's
  re-run and its mic switch hold the meeting, which then takes no graph, and a meeting with a
  graph can't be held (`a_held_meeting_takes_no_second_run_and_no_graph_until_released`).
- **027.** The Stop write carries `close_meeting`'s fields (`ended_at`, an open pause closed at
  Stop's press time) with the graph. The recording lock is released right after it. The stop
  scan is the disk step `screenshots`, queued when screenshots are on at Stop. It reads the
  setting when it runs, so the CLI's inline run reloads it too. A scan error is a notice
  (`stop_queues_the_screenshot_scan_when_screenshots_are_on`,
  `the_screenshot_step_follows_the_setting_and_never_fails_the_graph`, and the planning test:
  the scan runs during the next recording).
- **Retention default.** `main` now defaults fresh installs to keeping audio 7 days (011). The
  tests that exercise "delete after processing" choose it explicitly.
- #60's player changes merged without touching the scheduler.


### Change division
There is no `CONTRIBUTING.md`; the commits follow AGENTS.md:
1. the rename on its own;
2. the mock as the first feature commit;
3. one concern per commit, each compiling and passing the five checks: meta fields and atomic
   files, step functions, planning, runner, hand-off (session, Tauri, `jobs.rs` removal), UI,
   tests;
4. the eval fix in its own commit;
5. this close-out.

The hand-off commit is the largest. Splitting it would leave a commit where the app never
processes anything after Stop.

### What was measured
- `cargo test -p fofoca-core`: 108 lib tests pass, 3 ignored (real models). The base had 87, plus
  1 in `jobs.rs`, which was removed.
- `npm test`: 27 tests pass. Clippy has no warnings, and `svelte-check` reports no errors.
- Runner tests with a stand-in executor:
  - a recording cancels a running GPU step and a running diarization well under 3 s;
  - back-to-back meetings both end processed;
  - a restart runs only the steps still queued;
  - Retry goes first.
- I ran the scheduler tests about 400 times. One run failed and could not be reproduced in the
  330 runs that followed. **Found in the review round:** on a busy disk the runner tests failed
  often (2 runs in 8 on the unchanged build). A backtrace at the stall showed no deadlock: one
  `meta.json` rename (ext4 flushes a file renamed over another) took seconds while holding the
  store's process-wide meta lock, and every step's outcome waited behind it, past the tests' 5 s
  bound. The tests also asserted that the runner had forgotten a meeting as soon as its queue
  was empty on disk, but the runner drops it only after that write. The tests now wait for both
  (30 s bound), and the back-to-back test's `wait_released` is a sync point only. The 3 s bound
  stays in the cancel test, where both cancelled steps are blocked. 0 failures in 40 runs under
  the same disk load. Not changed: holding the meta lock across the rename. A slow disk delays
  every meta write, including the UI's.
- Browser preview (fake backend, headless Chromium): `#processing`, `#back-to-back`, `#failed`
  and `#list` match the mock.

### Not verified yet
- **Nothing here ran in the desktop app (`cargo tauri dev`) or on the reference laptop.** The real
  model servers were never started under the scheduler. Still unmeasured: the D5 3 s bound with a
  real Whisper or llama-server, the gated live model load, VRAM release on the MX230, and the
  live check the spec asks for (two meetings back to back with the default layout, then a quit
  during processing and a restart). These timings still have to be recorded here.
- The tray's new quit flow and `quit_now` were only checked by `cargo clippy` and the fake.
- `fofoca-cli record` and `import` were not run against real devices or models in this build.
