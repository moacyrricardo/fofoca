Status: done
Branch: moacyrricardo/spec-025-mic-speaker-separation-build

# 025 — Speaker separation on the mic track too

> **Design reference:** [`025-assets/mic-speakers-mock.html`](025-assets/mic-speakers-mock.html), the
> Speakers tab with step 2 applied (source of truth for the UI).

## Context

Speaker separation (003, fixed by 022) runs only on `system.wav`, the call track. Every line from
the mic track is labelled **You** (`speakers::assign` returns early for `Track::You`). Since 020,
the saved transcript is built from each track separately, so the split between the tracks is fixed
by design.

That's right for a call with headphones. It's wrong when **several people share the mic**:

- an **in-room meeting**: everyone is around the laptop and nobody is on the call. Today every
  voice comes out as **You**, and separation finds nothing on the silent call track;
- a **room plus remote people**: the room is on the mic, the remote people are on the call. Today
  only the remote people are separated.

`diarize::separate` takes plain samples and doesn't care which track they came from. It runs on
the CPU at about 0.03× real time (003), so running it on a second track costs seconds. The tracks
hold different people (headphones assumed, as in 020), so each track is separated on its own and
no voice is matched across them.

You usually know who was in the room only once the meeting is over, so this is switched on
**after recording**, on a meeting that already exists.

Related: 003 / 022 (separation), 012 (imports: one Call track), 020 (per-track transcript,
`Store::base_transcript`; echo gap), 011 (no audio → no re-run).

## Decision

1. **The call track is always separated, as today.** Per meeting, the mic track **can be
   separated too**: `MeetingMeta.separate_mic: bool`, off by default. One option covers both
   cases. In an in-room meeting the call track finds no voices, so only the room's voices appear.
2. **When it's on:** the mic lines are split into voices exactly as the call lines are. Nobody is
   labelled **You**: the user is one of the mic voices and renames themself in the Speakers tab.
3. **Keys per track:** call voices keep the existing keys `s1`, `s2`, … (no migration). Mic voices
   are `m1`, `m2`, …. Names are kept by key on re-runs, as today. Turning the option on or off
   never touches call voices' names.
4. **One numbering for display:** unnamed voices show *Person N* (*Pessoa N*). A call voice keeps
   its own number, as before this spec (`s3` is *Person 3*), so existing meetings and the notes and
   exports already written from them read the same. Mic voices come after the highest call voice:
   with `s1`, `s2` and `m1`–`m3` the meeting shows *Person 1–5*. Colours follow the same number.
5. **The choice is stored,** so every later run of the speakers step uses it (re-run button,
   `Job::Retranscribe`, `transcript use`). It can only be **turned on** while the meeting has its
   mic audio (not an import, `mic.wav` still stored); otherwise it's refused and nothing is saved.
   **Turning it off needs no audio:** the mic voices and their names are dropped at once and the
   mic lines are **You** again. If the mic audio disappears while the option is on, the next run
   still separates the call, turns the option off and says why.
6. **Built in two steps, each its own commit:**
   - **Step 1, CLI:** `fofoca-cli diarize <id> --mic` (and `--no-mic` to turn it off). This is
     what gets measured first.
   - **Step 2, UI:** an **Also separate voices on the mic** checkbox in the Speakers tab, and the
     voices grouped by track.
7. **Out of scope:** a choice when the recording starts, recognising the user's own voice, and
   matching one person across the two tracks.

## Implementation

### Model (`model.rs`)

- `MeetingMeta.separate_mic: bool`, `#[serde(default, skip_serializing_if = "is_false")]`. Older
  `meta.json` files read as off and are written unchanged.

### Labelling (`speakers.rs`)

- `pub const MIC_PREFIX: &str = "m"`. Call keys stay `key(n)` = `s{n}`. Add `mic_key(n)` = `m{n}`.
- `assign(segments, call: &[Turn], mic: Option<&[Turn]>)`:
  - `Track::Call` segments go through the existing per-word assignment and splitting with `call`,
    giving `s` keys (today's behaviour).
  - `Track::You` segments: with `mic = None`, `Some(YOU)` (today). With `Some(turns)`, they go
    through the same assignment and splitting, giving `m` keys.
  - Factor the per-segment split into one function that takes the turns and the key function, so
    both tracks share it.
- `roster` is unchanged: it skips `you` and keeps every other key, `s` and `m` alike. Names come
  from the previous `speakers.json` by key.
- `display_name(seg, speakers, language)`: an unnamed `s` or `m` key shows *Person N* /
  *Pessoa N*. `N` comes from `display_index(key, speakers)` (new, pure): an `s` key's own
  number; an `m` key's number plus the highest `s` number in the roster.
- `app/src/lib/format.ts`: `speakerName` and `speakerColor` use the same ordering (a
  `displayIndex` helper with a test), so the transcript, Speakers tab and notes agree.

### The step (`pipeline.rs`)

- `separate_speakers(store, cfg, id)`:
  - Call track: as today, `system.wav` is required, else `Skipped`.
  - If `meta.separate_mic`: `mic.wav` is run through `diarize::separate` with the same options.
    If the mic can't be separated any more (no `mic.wav`), the call is still separated, the option
    is turned off and `Done.note` says why ("mic not separated: the mic audio is no longer
    stored"), so a meeting never stays stuck on a choice it can't honour.
  - Nothing is written until the separation succeeded, and then in an order that a failure at any
    point leaves recoverable by running again: the choice (when turned off), the transcript, the
    speaker list, the step mark. Never names gone while the choice still says on.
  - `speakers::assign(&base, &call_turns, mic_turns.as_deref())`, then the roster and files as
    today.
- `set_separate_mic(store, id, on: bool) -> Result<()>` (new): turning on fails without the mic
  audio (import, or no `mic.wav`) and saves nothing; turning off drops the `m` keys and their names
  right away (mic lines back to `you`) and needs no audio. Callers run it, then
  `separate_speakers`.
- `StepResult::Done` reports the voices per track: `Done { call: usize, mic: Option<usize>,
  took_s, note: Option<String> }`; `note` says why the mic wasn't separated when it was asked for.
  Update the callers that print or show the count (session notice, job event, CLI,
  Tauri toast).
- Everything that already calls `separate_speakers` (session end, `Job::Retranscribe`, imports,
  `transcript use`) reads the stored flag, with no change at the call site. Imports have no
  `mic.wav` and never set it.

### Step 1: CLI (`fofoca-cli.rs`)

- `fofoca-cli diarize <id> [--mic | --no-mic]`: with a flag, `set_separate_mic` first. With
  neither, it uses the stored flag (today's behaviour for every existing meeting).
- It prints the named transcript to stdout, as 0.2.0 did, and the counts and time to stderr:
  `2 voices on the call, 3 on the mic, 4.2s` (changed for 0.3.1; see Implementation Notes).
- Update the module doc comment's usage list.

### Step 2: UI

- **Mock:** `specs/025-assets/mic-speakers-mock.html` (AGENTS.md: mock before any `.svelte` edit).
- Tauri: `separate_speakers(id, separate_mic: Option<bool>)`. `Some(b)` → `set_separate_mic`, then
  separate. `None` → today's behaviour. Refused while the meeting is recording, as today.
  The command **holds the meeting** (`jobs::Jobs::hold`) from saving the choice until the result is
  written: while it's held, a second speakers run and queued processing for that meeting are
  refused, and a meeting with queued processing can't be held.
- `api.ts`: `separateSpeakers(id, separateMic?)`. `fake.ts` mirrors it: it stores
  `meta.separate_mic` and, when on, splits the fake meeting's You lines into two `m` voices.
- `types.ts`: `MeetingMeta.separate_mic?: boolean`.
- Speakers tab (`MeetingView.svelte`):
  - Under the voices, next to *Separate again*: a checkbox **Also separate voices on the mic**,
    with the faint hint "for a meeting in a room" (the `.keep` checkbox style). Changing it runs
    separation at once, with the button's *Separating voices…* state. It's hidden when the meeting
    has no `mic.wav` (imports) and disabled under the same conditions as *Separate again*.
  - Once the audio is deleted (retention, spec 011) it stays visible but **disabled**, with the
    reason under it: "The audio of this meeting was deleted, so the mic can't be separated. To keep
    audio longer, change Settings → Storage." If the option was already on, it can still be
    unticked (turning off needs no audio).
  - Turning it **off** when any mic voice has a name asks first, inline, like *Delete audio now*:
    "Names given to voices on the mic will be cleared. Stop separating the mic? Stop · Cancel".
  - When it's on, the voices are grouped under **🎧 On the call** and **🎙 On the mic**. A group
    with no voices says so in one faint line ("No voices on the call track.").
  - When it's off, the call track has no voices and the audio is still stored, the empty state
    adds: "In a room with several people? Separate the voices on the mic too."
  - The toast names both counts: "Found 2 voices on the call and 3 on the mic."
- Grouping, labels and button states go in `app/src/lib/*.ts` with tests, not in the `.svelte`
  file.

### Tests

Rust:

- `assign` with `mic = Some(turns)`: You lines split into `m` keys, Call lines into `s` keys, no
  `you` key. With `mic = None`: today's tests pass unchanged.
- `display_index`: `s1, s2, m1` → 1, 2, 3; a room-only meeting (`m1, m2`) → 1, 2; `s2, s3` keep
  2, 3; `s1, s3, m1, m2` → 1, 3, 4, 5; numbering follows key number, not insertion order.
- The flag: refused without the mic audio and not saved; turned off without any audio, with the
  `m` names dropped and the `s` names kept.
- Turning the flag off then re-running drops the `m` keys and their names, and keeps `s` names.
  Turning it on keeps `s` names.
- `meta.json` round trip with the flag on and off; an old file without the field reads as off.
- `separate_mic` on with no `mic.wav`: the call is separated, the option is turned off and
  `Done.note` names the mic track; a run that fails before writing changes nothing, and a write
  that fails partway leaves the mic off with the names intact (each write broken in turn, then a
  retry).
- The ignored real-model test (`speakers_step_on_a_real_recording`) gains a variant with the WAV
  also copied as `mic.wav`, fake lines on both tracks, and the flag on.

TS (`npm test`): `displayIndex`, `speakerName` and `speakerColor` across `s` and `m` keys; the
Speakers tab's grouping and checkbox state.

### Acceptance (counts only; AGENTS.md "Privacy")

1. **Synthetic room:** `diarize-mix` builds a mix of 3–4 known voices. Put it as `mic.wav` (with a
   silent `system.wav`) in a scratch meetings folder, then run `fofoca-cli diarize <id> --mic`.
   Report the voices found on each track and the speech-correct % (`diarize-score` on the mix).
2. **Synthetic room plus call:** two different mixes as `mic.wav` and `system.wav`. Report the voices
   per track. Expected: each track finds its own voices and the display numbering runs 1…N.
3. **Real in-room recording,** named by the user when the test runs and read in place: report the
   voices per track and the time on the reference laptop, compared with the real number of people.
   No transcript text, names or ids go anywhere.
4. **On and off:** `--no-mic` brings back **You** lines with call names untouched. `--mic` twice
   keeps mic names.
5. **The chain keeps the flag:** `fofoca-cli retranscribe <id>` on the scratch meeting from 1 ends
   with the mic separated again.
6. **UI (browser preview, fake backend):** the checkbox separates the mic, the groups and the
   *Person N* numbering appear, and turning it off asks first when a mic voice has a name.
7. **Default retention:** with `[audio]` at its default and the after-call steps done, the meeting's
   audio is deleted; `diarize <id> --mic` is refused and saves nothing, and the Speakers tab shows
   the checkbox disabled with the reason (preview: *Delete audio now*, then the Speakers tab).
8. All checks pass (`cargo test -p fofoca-core`, `cargo clippy --workspace --all-targets`,
   `npm run check`, `npm test`, `npm run build`).

## Known Gaps

- **Echo (no headphones):** remote voices leak into the mic, so with the option on they also show
  up as mic voices, duplicating people from the call. Same root cause as the echo gap in 020.
- **Distant voices:** a laptop mic in a room picks up quieter, more reverberant voices than
  headphones. The 0.4 threshold (022) was tuned on call audio. Acceptance 3 measures it, and
  re-tuning is a follow-up if needed.
- **No choice at start:** the option is turned on after recording. Live lines during an in-room
  meeting still say **You**.
- **The user isn't recognised:** they appear as one of the mic voices until renamed.
- **Mic numbers can shift:** a re-run that finds a higher call voice renumbers the mic voices
  (they come after it). Call voices never shift, and names are kept by key.
- **Default retention deletes the audio first.** `AudioConfig` defaults to
  `AfterProcessing`: once the after-call chain succeeds, `mic.wav` and `system.wav` are deleted,
  before the user opens the meeting. Under default settings the option can't be turned on for a
  recorded meeting; the Speakers tab says so and points to Settings → Storage. The same default
  already blocks replay (014) and re-runs (020, 022). #50 (spec-011) makes new installs keep audio
  7 days by default; existing installs keep their saved setting until changed in Settings →
  Storage.
- **The CLI and the app writing one meeting at the same moment** can overwrite each other's
  `meta.json` change: the meta lock is per process. This predates 025 and applies to every
  meeting write; nothing here makes it more likely.
- **A failed write leaves a partial update.** Each file is replaced atomically, but a speakers
  update writes several in turn, and nothing rolls back. What a failure at each step leaves:
  - *turning the mic on*: the choice is saved before the run, so if the run fails the choice stays
    on with the old voices;
  - *the choice, when turned off*: nothing has changed;
  - *the transcript*: the mic says off; the old lines and names stay;
  - *the speaker list*: the new lines with the old list. Names stay by key, a voice new to the
    list shows as *Person N*, and names of mic voices that are gone stay in the file;
  - *the step mark*: everything is written, but the step reads as not done.

  Running again finishes the update in each case. This only happens on a disk error partway
  through, so it is recorded here rather than specified further.
- **The notes prompt** loses the "You" labels when the option is on. Notes see names, or
  *Person N*, as for call voices.

## Implementation Notes

Built as specified, in the two steps as separate commits (core + CLI, then UI), each with its
tests. Where the build differed:

- **Skip order.** `separate_speakers` now checks the audio files (`system.wav`, then `mic.wav` when
  the flag is on) before the models. The "no `mic.wav`" skip is then testable without models. A
  missing-audio message now wins over a missing-models one.
- **`CALL_PREFIX`** (`"s"`) sits next to the spec's `MIC_PREFIX`, so the per-track counts and the
  display order don't hard-code the letters. `pipeline::voice_counts(call, mic)` builds the
  counts text ("2 voices on the call, 3 on the mic") for the CLI and the chain report.
- **`display_index` for a key not in the roster** counts it as if it were there (the spec was
  silent). Rust `speakers::display_index` and TS `format.displayIndex` do the same. Because
  *Person N* is now a position, a call-only meeting whose voices are e.g. `s2, s3` now shows
  *Person 1, 2* (was *Person 2, 3*).
- **The CLI no longer prints the named transcript** after `diarize`, only counts and time, per
  the spec (reversed for 0.3.1, see below). A skipped run still goes to stderr with exit 0, as before. Any arguments other than
  one `--mic` or `--no-mic` are a usage error.
- **UI.** The checkbox is hidden when the meeting has no mic track: an import, or the audio-tracks
  call reports no mic. It is disabled like *Separate again* and while the inline question is open.
  *Separate again* gains the mock's spinner. If a run with a changed choice fails or is skipped
  (the choice is already saved), the tab reloads the meeting so the checkbox shows what is stored.
  The logic is in the new `app/src/lib/speakers.ts`. The replay lane and legend (`Player.svelte`)
  use the new colour order too.
- **Fake backend.** `separate_speakers` stores `separate_mic`. When it's on, the You lines
  alternate between `m1` and `m2`. Names are kept by key, and keys that disappear lose them.

### Measured (reference laptop, i7-10510U, release build; counts only)

The 022 mixes were built from real meetings and can't be reused, so the synthetic runs use
pyannote-rs's public `6_speakers.wav` (40.7 s, 6 speakers). They ran in a scratch meetings folder
under a temp dir, with invented lines.

| Run | Voices | Time |
|---|---|---|
| Ignored test, call track only | 4 on the call | 3.5 s |
| Ignored test, same WAV also as `mic.wav`, flag on | 4 on the call, 4 on the mic | 5.1 s |
| Acceptance 1, in-room: WAV as `mic.wav`, silent `system.wav`, `diarize --mic` | 0 on the call, 4 on the mic | 1.3 s |
| Acceptance 2, room + call: first half on the mic, second half on the call | 2 on the call, 3 on the mic | 1.8 s |
| Acceptance 5, `retranscribe` of the in-room meeting (Whisper on the GPU) | You 19, Call 0 lines → 0 on the call, 4 on the mic | tracks 19.2 s |

Acceptance 4 (on/off): `--mic` keeps the call voice's name, `--mic` twice keeps the mic voice's
name, and `--no-mic` leaves only `s` keys, keeps the call name, turns 5/5 mic lines back into
You and doesn't write `separate_mic` to `meta.json`. Turning it on again brings the mic voices
back unnamed.

Acceptance 6 (UI) ran in the **browser preview only** (fake backend, headless Chromium). The
checkbox separates the mic, the 🎧 / 🎙 groups and *Person 1–4* appear, and the toast names both
counts. Unticking with a named mic voice asks inline: *Cancel* keeps it on, *Stop* turns it off.
The transcript shows You again.

### Review fixes (2026-12-09)

The Dec 4 review of #47/#48 (S1, S2, numbering) was checked against the code; all three held.

- **S2, the flag lifecycle.** `set_separate_mic(true)` refused nothing and the flag was saved
  before the run. With the flag on and no `mic.wav` the whole step was skipped, call track
  included, so `processed` stayed false and retention never ran; `--no-mic` couldn't undo it
  without audio. Now: turning on is refused without the mic audio (nothing saved); turning off
  drops the mic voices at once, no audio needed (the Tauri command returns the meeting even when
  the re-run that follows is skipped); a run that finds the mic audio gone separates the call,
  turns the option off and reports it in `Done.note` (CLI prints it, the chain report appends it).
  The models check now comes before that, so the option is only turned off on a run that really
  separates. This replaces the "skip order" note above.
- **Numbering.** *Person N* as a position renumbered existing meetings (`s2, s3` showed *Person
  1, 2*). Notes are written with these display names (`notes.rs`), so earlier notes, tasks and
  exports no longer matched the transcript. Call voices now keep their own number; mic voices
  follow the highest call voice (Decision 4). Rust and TS changed together.
- **S1.** When the audio is deleted the checkbox stays visible but disabled, with the reason and a
  pointer to Settings → Storage; it can still be unticked. The "in a room?" hint is hidden once
  the audio is gone. The retention default itself is changed in #50 (Known Gaps).
- **Measured:** `cargo test -p fofoca-core` 95 passed (5 ignored); the 3 ignored real-model speaker
  tests pass on pyannote-rs's public `6_speakers.wav`, including the new
  `speakers_step_when_the_mic_audio_is_gone`; `npm test` 32 passed; clippy clean; build OK.

### Re-review fixes (2026-12-11)

The re-review of #48 (`bd447b0`) confirmed the deleted-audio reason and the call numbering, and
found three more, all reproduced and fixed with a test each:

- **S2, mic names left behind:** turning the mic off returned early when no line carried a mic key
  any more (e.g. after `transcript use live`), so a named mic voice stayed in `speakers.json`.
  `drop_mic_voices` now always removes the `m` entries (call entries kept) and is safe to repeat.
- **S3, lines out of time order:** splitting a mic line into voices could leave its later pieces
  after earlier-starting call lines when the tracks overlap (starts 0, 4, 2), so replay picked the
  wrong line. `speakers::assign` now sorts its output by start (stable). This one predates the
  review fixes (original build commit).
- **S4, a failed fallback erased names:** with the mic audio gone, the option was turned off and
  the mic names dropped before the call was separated, so a failed run had already changed them.
  The call is now separated first; transcript, speaker list and, last, the flag are written only
  after it succeeds.
- **Measured:** `cargo test -p fofoca-core` 98 passed (5 ignored); the 3 ignored real-model speaker
  tests pass on the public `6_speakers.wav`; clippy clean; `npm test` 32 passed; build OK.

### Second re-review fix (2026-12-12)

- **S4, a failed write after the call is separated:** each file is replaced atomically, but the
  three writes (transcript, speaker list, choice) aren't one transaction. The order now makes any
  failure recoverable: the choice is turned off first; only then are the transcript and speaker
  list replaced (dropping the mic voices and names); the step mark comes last. A failure leaves
  either nothing changed or the mic off with the names intact, and the next run (mic off) finishes
  the same way. `set_separate_mic(false)` follows the same order. Tests break each write in turn
  (its temp path made a directory) and retry. 100 tests pass (5 ignored).
- **Concurrency:** superseded by the third re-review fix below. This note said a speakers run
  can't run twice on a meeting in the app; the command only refused while the meeting recorded.

### Third re-review fix (2026-12-15)

- **S5, two speakers runs on one meeting:** leaving the meeting and opening it again while a run
  was still out re-enabled the tab's buttons, and the command had no per-meeting guard. Each run
  reads the mic choice before inference and writes after, so an older call-only run could write
  over a newer mic result with the choice still on; a queued `Retranscribe` job could overlap a run
  the same way. The reviewer reproduced it in the browser preview; here it was confirmed in the
  code, and `fake.test.ts` sends the second request while the first is out. Now `Jobs::hold` reserves the meeting in the queue's own pending set:
  the command holds it from the choice through the writes, a second run or a queued job is refused
  with "this meeting is already being processed", and a held meeting can't be queued. The hold is
  released when the run ends, also on failure. Export, which already refuses a pending meeting,
  now also waits for a speakers run. The fake backend mirrors the hold. Tests:
  `jobs::a_held_meeting_takes_no_second_run_and_no_job_until_released` and the app's
  `fake.test.ts`. The tab doesn't learn about a run started before it was reopened; the second
  click gets the refusal as an error toast. A CLI run at the same time as the app is still the
  cross-process gap in Known Gaps.
- **Measured:** `cargo test -p fofoca-core` 101 passed (5 ignored); clippy clean; `npm run check`
  clean; `npm test` 33 passed; build OK.

### Spec review follow-up (#47 S1, 2026-12-15)

- **The deleted-audio state, written down and in the mock.** The Dec 9 fixes built it (disabled
  checkbox, reason, no "in a room?" hint) but the spec described it only in Known Gaps. Step 2 UI
  now describes it, the mock has an "audio already deleted" scenario, and acceptance 7 runs under
  the default retention.
- **Acceptance 7, measured:** in a scratch data folder with no config file (default `[audio]`,
  `AfterProcessing`), a finished, processed meeting with invented lines and placeholder audio:
  `fofoca-cli retention` deleted both tracks; `diarize <id> --mic` exited 1 with "the mic audio is
  no longer stored" and left `meta.json` without `separate_mic`. In the browser preview (fake
  backend), *Delete audio now* then the Speakers tab: checkbox shown and disabled, the reason shown,
  the "in a room?" hint hidden.
- The mock's new scenario was only syntax-checked; it wasn't rendered.

### Fourth re-review fix (2026-12-16)

- **S6, a refused mic switch stayed ticked:** the checkbox is bound one way from the stored
  choice, and Svelte skips writing a value that didn't change. When a click was refused (the
  meeting busy, S5), the stored choice was still off, so the box stayed ticked over a choice that
  was never saved. Confirmed in Svelte's `set_checked`, which returns early when the value is
  unchanged. `speakers::switchMic` now takes the requested value from the click, puts the box back
  to the saved choice at once, and shows the stored choice once the run ends: the result after
  success, the reloaded meeting after an error. Test: `fake.test.ts` "a refused mic switch stays
  off and one retry turns it on" (fails with the old handler).
- **Measured:** `cargo test -p fofoca-core` 101 passed (5 ignored); clippy clean; `npm run check`
  clean; `npm test` 34 passed; build OK.

### CLI output restored for 0.3.1 (2026-12-16)

- **The "counts only" choice is reversed.** Step 1 had `diarize` print only `<voice counts>, Xs`
  to stdout and treat extra arguments as a usage error. But the `fofoca-cli` commands are a
  contract (AGENTS.md "Versions and releases"): 0.2.0 printed the named transcript to stdout and
  `N voices on the call, Xs` to stderr, and ignored extra arguments. Changing that needs a major
  version, so 0.3.1 restores it. stdout is the transcript again, exactly as 0.2.0 printed it
  (`prompts::transcript_text`), and it names mic voices when the option is on. The counts line and
  the `Note:` go to stderr (`2 voices on the call, 3 on the mic, 4.2s`). The counts keep 0.2.0's
  literal plural for every number (`1 voices on the call`), unlike the app's report, so a parser
  of the 0.2.0 line still matches. The privacy concern behind
  "never text" doesn't apply here: the user runs this command on their own meeting, in their own
  terminal. The privacy rule is about what goes into the repo and specs, and the acceptance runs
  still report counts only.
- **`--mic` / `--no-mic` stay** as additive flags. **Other unknown arguments are ignored again**,
  with a `warning: ignoring unknown argument …` line on stderr. A 0.2.0 invocation with extra
  arguments must still run in 0.3.x, and the warning means a typo such as `--mics` isn't silent.
- **The exception: `--mic` and `--no-mic` are now reserved.** 0.2.0 ignored every extra argument,
  these two included. So on 0.3.x, an old invocation that happened to pass `--mic` or `--no-mic`
  now saves the mic choice, and one that passed both is a usage error. Reserving them is the
  feature spec 025 adds, so this is accepted as the one deliberate difference from 0.2.0's
  argument handling.
- **Test:** the CLI has no harness that runs the binary, so the bin's unit tests cover the two pure
  parts, with invented lines: `diarize_report` (transcript only on stdout, counts and note on
  stderr) and `diarize_flags`.
- **Measured** (reference laptop, release build, one real meeting read in place: 28 lines, already
  separated, no names given; stdout counted with `wc -l` only). Plain, `--mic`, `--no-mic` and
  `--bogus` each printed 28 lines to stdout and exited 0. stderr held only the counts line:
  `0 voices on the call` in 0.9 s, `…, 1 on the mic` in 3.4 s, then 1.2 s and 0.8 s. `--bogus`
  also printed its warning. Afterwards the per-line speaker keys and `separate_mic` were the same
  as before the runs.

### Not verified yet

- **Acceptance 1's speech-correct %**: it needs `diarize-mix` built from single-speaker WAVs
  that aren't real meeting audio. Only voice counts were measured, and the public file finds 4
  of its 6 speakers (the call-track-only run finds the same 4).
- **Acceptance 3, a real in-room recording**: it needs the user to name one, so it wasn't run.
  The 0.4 threshold on distant, reverberant room voices is still unmeasured (Known Gaps).
- **The UI in the real desktop app** (`cargo tauri dev`): only the browser preview was driven.
  The Tauri command's new `separate_mic` argument compiles and passes clippy but wasn't called
  from the native window. The review fixes' UI states (reason text, unticking after deletion)
  were checked by tests only, not driven in the preview.

### Change division

There is no `CONTRIBUTING.md`, so I followed AGENTS.md "Specs and process". The build PR is
stacked on the spec PR (#47). The commits are: the `todo → doing` rename alone, then core + CLI
(step 1, with Rust tests), then UI (step 2, with TS tests), then one eval fix (stale doc comments
on the speaker keys), then this close-out. Every commit passed all five checks before its push.
No version bump, per "Versions and releases". No API Diff: CLAUDE.md lists no API modules.
