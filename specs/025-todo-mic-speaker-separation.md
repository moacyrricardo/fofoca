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
- It prints counts and time, never text: `2 voices on the call, 3 on the mic, 4.2s`.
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
