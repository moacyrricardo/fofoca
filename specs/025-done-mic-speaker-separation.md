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
4. **One numbering for display:** unnamed voices show *Person N* (*Pessoa N*), numbered across both
   tracks: call voices first, then mic voices, each by key number. A meeting with 2 call voices and
   3 mic voices shows *Person 1–5*. Colours follow the same index.
5. **The choice is stored,** so every later run of the speakers step uses it (re-run button,
   `Job::Retranscribe`, `transcript use`).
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
  *Pessoa N*. `N` comes from `display_index(key, speakers)` (new, pure): the 1-based position of
  the key in the roster, ordered `s` keys first, then `m` keys, each by number.
- `app/src/lib/format.ts`: `speakerName` and `speakerColor` use the same ordering (a
  `displayIndex` helper with a test), so the transcript, Speakers tab and notes agree.

### The step (`pipeline.rs`)

- `separate_speakers(store, cfg, id)`:
  - Call track: as today, `system.wav` is required, else `Skipped`.
  - If `meta.separate_mic`: `mic.wav` is required too, else `Skipped("the mic audio is no longer
    stored")`. It's run through `diarize::separate` with the same options.
  - `speakers::assign(&base, &call_turns, mic_turns.as_deref())`, then the roster and files as
    today.
- `set_separate_mic(store, id, on: bool) -> Result<()>` (new): saves the flag. Callers run it,
  then `separate_speakers`. When it's turned off, the `m` keys disappear from the roster on the
  next run, and so do their names.
- `StepResult::Done` reports the voices per track: `Done { call: usize, mic: Option<usize>,
  took_s }`. Update the callers that print or show the count (session notice, job event, CLI,
  Tauri toast).
- Everything that already calls `separate_speakers` (session end, `Job::Retranscribe`, imports,
  `transcript use`) reads the stored flag, with no change at the call site. Imports have no
  `mic.wav` and never set it.

### Step 1: CLI (`fofoca-cli.rs`)

- `fofoca-cli diarize <id> [--mic | --no-mic]`: with a flag, `set_separate_mic` first. With
  neither, it uses the stored flag (today's behaviour for every existing meeting).
- It prints counts and time, never text: `2 voices on the call, 3 on the mic, 4.2s`.
- Update the module doc comment's usage list.

### Step 2: UI

- **Mock:** `specs/025-assets/mic-speakers-mock.html` (AGENTS.md: mock before any `.svelte` edit).
- Tauri: `separate_speakers(id, separate_mic: Option<bool>)`. `Some(b)` → `set_separate_mic`, then
  separate. `None` → today's behaviour. Refused while the meeting is recording, as today.
- `api.ts`: `separateSpeakers(id, separateMic?)`. `fake.ts` mirrors it: it stores
  `meta.separate_mic` and, when on, splits the fake meeting's You lines into two `m` voices.
- `types.ts`: `MeetingMeta.separate_mic?: boolean`.
- Speakers tab (`MeetingView.svelte`):
  - Under the voices, next to *Separate again*: a checkbox **Also separate voices on the mic**,
    with the faint hint "for a meeting in a room" (the `.keep` checkbox style). Changing it runs
    separation at once, with the button's *Separating voices…* state. It's hidden when the meeting
    has no `mic.wav` (imports) and disabled under the same conditions as *Separate again*.
  - Turning it **off** when any mic voice has a name asks first, inline, like *Delete audio now*:
    "Names given to voices on the mic will be cleared. Stop separating the mic? Stop · Cancel".
  - When it's on, the voices are grouped under **🎧 On the call** and **🎙 On the mic**. A group
    with no voices says so in one faint line ("No voices on the call track.").
  - When it's off and the call track has no voices, the empty state adds: "In a room with several
    people? Separate the voices on the mic too."
  - The toast names both counts: "Found 2 voices on the call and 3 on the mic."
- Grouping, labels and button states go in `app/src/lib/*.ts` with tests, not in the `.svelte`
  file.

### Tests

Rust:

- `assign` with `mic = Some(turns)`: You lines split into `m` keys, Call lines into `s` keys, no
  `you` key. With `mic = None`: today's tests pass unchanged.
- `display_index`: `s1, s2, m1` → 1, 2, 3; a room-only meeting (`m1, m2`) → 1, 2; numbering
  follows key number, not insertion order.
- Turning the flag off then re-running drops the `m` keys and their names, and keeps `s` names.
  Turning it on keeps `s` names.
- `meta.json` round trip with the flag on and off; an old file without the field reads as off.
- `separate_mic` on with no `mic.wav` → `Skipped` naming the mic track, files untouched.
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
7. All checks pass (`cargo test -p fofoca-core`, `cargo clippy --workspace --all-targets`,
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
- **Display numbers can shift:** *Person N* is a position, so a re-run that finds a different
  number of call voices renumbers the mic voices. Names are kept by key and don't shift.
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
  the spec. A skipped run still goes to stderr with exit 0, as before. Any arguments other than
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

### Not verified yet

- **Acceptance 1's speech-correct %**: it needs `diarize-mix` built from single-speaker WAVs
  that aren't real meeting audio. Only voice counts were measured, and the public file finds 4
  of its 6 speakers (the call-track-only run finds the same 4).
- **Acceptance 3, a real in-room recording**: it needs the user to name one, so it wasn't run.
  The 0.4 threshold on distant, reverberant room voices is still unmeasured (Known Gaps).
- **The UI in the real desktop app** (`cargo tauri dev`): only the browser preview was driven.
  The Tauri command's new `separate_mic` argument compiles and passes clippy but wasn't called
  from the native window.

### Change division

There is no `CONTRIBUTING.md`, so I followed AGENTS.md "Specs and process". The build PR is
stacked on the spec PR (#47). The commits are: the `todo → doing` rename alone, then core + CLI
(step 1, with Rust tests), then UI (step 2, with TS tests), then one eval fix (stale doc comments
on the speaker keys), then this close-out. Every commit passed all five checks before its push.
No version bump, per "Versions and releases". No API Diff: CLAUDE.md lists no API modules.
