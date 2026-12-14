# 028 — Processing queues tied to resources: record anytime, process in the background

## Problem

fo-foca does four kinds of processing, and today they run as one chain owned by the recording. The
next meeting has to wait for that chain to finish.

**What happens today** (code on `main`):

- **One recording slot.** `start_recording` (`app/src-tauri/src/lib.rs`) refuses with "a recording
  is already running" while `state.session` is set.
- **The slot is held through the whole after-call chain.** After Stop, the session's thread runs
  the per-track transcript (020), speaker separation (003/022/025), notes (005) and retention (011),
  and frees the slot only when it emits `Finished` (`session.rs`). So when meetings are back to
  back, pressing Record is **refused** while the previous meeting is still being processed. The
  only way out is to wait, or to quit and lose the in-flight processing.
- **The other queue is narrow.** `jobs.rs` runs `Import` and `Retranscribe` jobs first in, first
  out, and waits for a recording to end. Nothing else is queued.
- **Within a recording**, live Whisper and the summary model already take turns on the GPU (spec
  015's *swap* layout: Whisper is stopped while a summary runs, ~3 s to swap).

**The four processes and what each competes for:**

| Process | Engine | Main resource | Today's triggers |
|---|---|---|---|
| **Audio → text** | Whisper (`whisper-server`) | GPU (~824 MiB, large-v3-turbo) or CPU | live during recording; the after-call per-track transcript (020); re-runs; imports |
| **Text model** | Qwen3.5-2B (`llama-server`) | GPU (~1.4 GiB at 8K) or CPU | live recap and summaries; notes (005); later, screenshot triage (027 phase 2, with the vision projector, +~640 MB) |
| **Diarization** | ONNX segmentation + CAM++ embeddings | CPU (several cores, ~0.03× real time) | after the call; re-runs (Speakers tab, 025's mic option) |
| **Screenshots** (027) | file scan + PNG reads; later the vision model | disk I/O (light); GPU for triage | at Stop, when a meeting is opened |

**Hard constraints of the reference laptop** (AGENTS.md: 4 cores, 2 GB MX230):

- **The GPU holds one big model at a time.** Whisper and the text model fit together only in
  `gpu_both`, which this GPU can't do with large-v3-turbo (spec 015).
- **CPU work during a recording may cost audio.** Concern 026's leading hypothesis is that the
  mic capture (`pw-record`) loses samples when it's starved of CPU. Running diarization of the
  previous meeting during the next call could make that worse.
- **Swapping models costs seconds:** ~3 s per swap on the GPU (015), plus server start.

**What the user wants:**

1. **Recording never waits.** Capturing audio to disk doesn't depend on any processing being
   done or any model being free. Record always works.
2. **Live first.** While recording, the live transcript (and a recap when asked) take precedence.
   If Whisper can't keep up, the live transcript lags and catches up; it never blocks recording.
3. **Background work accumulates and drains.** Everything else (after-call transcript, speakers,
   notes, screenshots, imports, re-runs) waits in a queue and runs when its resources are free.
4. **Nothing is lost.** Queued and interrupted work survives quitting, a crash or a forced close,
   and resumes on the next start.
5. **The app stays usable,** and shows what's queued, running and done.

## Hypotheses / Options

### A. One queue per process, a scheduler over resources (the user's model)

Four queues (audio→text, text model, diarization, screenshots). Each job declares the
**resources** it needs: `gpu` (with its VRAM need), `cpu` (cores, and whether it's heavy),
`io`. A scheduler keeps a ledger of what's in use (which model is loaded on the GPU, how many cores
are busy, whether a recording is live) and starts a job when its resources are free, by priority.

- **Pros:** matches how the work really competes. The GPU swap becomes the scheduler's decision
  instead of ad-hoc code in `session.rs`. Diarization (CPU) can run while the GPU does notes. Easy
  to add the vision model (027) as one more GPU user. Each queue can show its own backlog.
- **Cons:** the biggest change: `session.rs`'s after-call chain, `pipeline.rs` and `jobs.rs` all
  move onto it. Dependencies between jobs (speakers need the per-track transcript; notes need
  speakers) must be explicit.

### B. One prioritized queue, jobs tagged with resources

A single queue ordered by priority; each job carries its resource tags; the worker takes the
highest-priority job whose resources are free.

- **Pros:** simpler to persist and to show ("12 jobs waiting"); dependencies are just order.
- **Cons:** one worker can't run CPU and GPU work at once unless it's several workers over the same
  queue, which ends up as A. Starvation rules get tricky in one list.

### C. Minimal fix first: free the recording slot at Stop

Keep today's chain, but hand it to `jobs.rs` as a job when Stop is pressed, so the slot is free
immediately. A new recording preempts the job (stop the model, requeue the step).

- **Pros:** small; fixes back-to-back meetings now.
- **Cons:** doesn't separate resources: a queued notes job and a live recording still fight over
  the GPU with today's rules; diarization during a call stays uncontrolled. Probably a first
  step towards A, not an alternative.

### Cross-cutting choices (apply to A, B or C)

- **Priorities.** Live transcript > live recap the user asked for > work on the meeting the user
  has open > other after-call work > imports and re-runs. Ageing so background work isn't starved
  forever.
- **Preemption.** When a recording starts and the GPU holds the text model: (a) let the current
  job finish if it's short, (b) cancel it and requeue it from its start, or (c) checkpoint it.
  Steps are mostly idempotent today (`steps_done`), so cancel-and-requeue is likely enough.
- **Persistence.** Derive pending work from each meeting's `meta.json` (`steps_done`, `finished`,
  `processed`) at startup, or keep an explicit `jobs.json` journal. Deriving avoids a second source
  of truth; a journal also keeps order and user-requested jobs.
- **CPU during a recording.** Pause heavy CPU jobs (diarization) while recording, run them at low
  priority (`nice`, fewer threads), or allow them only when 026 shows they don't cost audio.
- **Live transcript under pressure.** If Whisper must be on the CPU (the GPU holds something that
  can't be preempted), live goes to CPU at reduced quality, or lags and catches up from the audio.
- **Retention (011).** Audio must not be deleted while a job that needs it is still queued.
- **UI.** An activity view (per queue: running, waiting, failed with retry), a small indicator in
  the header, per-meeting status in the meeting list. Needs a clickable mock (AGENTS.md).

## Open Questions

1. **A, B, or C first then A?** (My lean: C as a first, shippable step; A as the target.)
2. **Preemption policy** when a recording starts while the GPU is busy: finish, cancel and requeue,
   or checkpoint?
3. **Persistence:** derive from `meta.json` only, or an explicit job journal?
4. **CPU-heavy work while recording:** paused, throttled, or allowed? Depends on concern 026's load
   test.
5. **Priority between meetings:** strictly first in, first out, or the meeting the user has open
   first?
6. **Two recordings at once** (e.g. one call ends late while the next starts): out of scope, or
   should the slot model allow it?
7. **What the user sees** when the live transcript lags: a "catching up" state, a delay figure?
8. **Where 018/019 fit:** live per-track transcription needs one Whisper worker fed by slices (019);
   does that worker become the audio→text queue's live lane?
9. **Imports and re-runs** (`jobs.rs`): fold into the new queues, keeping their current CLI
   behaviour?

Related: 005, 010, 011, 012, 015, 018/019, 020, 021, 022, 025, 026, 027; `jobs.rs`, `session.rs`,
`pipeline.rs`.
