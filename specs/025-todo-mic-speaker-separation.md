# 025 — Speaker separation on the mic track

> **Design reference:** [`025-assets/mic-speakers-mock.html`](025-assets/mic-speakers-mock.html), the
> Speakers tab with step 2 applied (source of truth for the UI).

## Context

Speaker separation (003, fixed by 022) runs only on `system.wav`, the call track. Every line from
the mic track is labelled **You** (`speakers::assign` returns early for `Track::You`). Since 020,
the saved transcript is built from each track separately, so the split between the tracks is fixed
by design.

That's right for a call with headphones. It's wrong for an **in-room meeting**: several people
around the laptop, all on the mic, nobody on the call. Today every voice comes out as **You**, and
separation finds nothing because `system.wav` holds only silence or system sounds.

`diarize::separate` takes plain samples and doesn't care which track they came from. The work is
choosing the track and labelling the lines. You usually know a meeting was in-room only once it's
over, so this is chosen **after recording**, on a meeting that already exists, not at the start.

Related: 003 / 022 (separation), 012 (imports already separate their single track, as Call),
020 (per-track transcript, `Store::base_transcript`), 011 (no audio → no re-run).

## Decision

1. **Per-meeting choice of the track to separate:** `MeetingMeta.speakers_source` = `call`
   (the default, today's behaviour) or `mic`. It is stored, so every later run of the speakers step
   uses the same track (re-run button, `Job::Retranscribe`, `transcript use`).
2. **With `mic`:** separation runs on `mic.wav`. The mic lines are split into *Pessoa 1, 2, …*
   exactly as the call lines are today. Nobody is labelled **You**: the user is one of the voices
   and renames themself in the Speakers tab. The call lines keep plain **Call** (`speaker: None`).
3. **Changing the source clears the names** in `speakers.json`. The keys `s1`, `s2`, … would
   otherwise attach call voices' names to mic voices. Re-running with the **same** source keeps
   names by key, as today.
4. **Built in two steps, each its own commit:**
   - **Step 1, CLI:** `fofoca-cli diarize <id> --mic` (and `--call` to switch back). This is what
     gets measured first.
   - **Step 2, UI:** a **Separate voices on the mic** action in the Speakers tab, and its mirror
     for switching back.
5. **Out of scope:** a choice when the recording starts, separating both tracks at once (a room
   plus remote people), and recognising the user's own voice.

## Implementation

### Model (`model.rs`)

- `enum SpeakersSource { Call, Mic }`, serde `snake_case`.
- `MeetingMeta.speakers_source: Option<SpeakersSource>`, `#[serde(default, skip_serializing_if =
  "Option::is_none")]`. `None` reads as `Call`, so older `meta.json` files are unchanged.

### Labelling (`speakers.rs`)

- `assign(segments, turns, source: SpeakersSource)`: the segments of the separated track
  (`Track::Call` for `Call`, `Track::You` for `Mic`) go through the existing per-word
  assignment and splitting. The other track keeps its fixed label: `Some(YOU)` for mic lines when
  the source is `Call` (today), and `None` for call lines when the source is `Mic`. `display_name`
  already shows `None` on a Call line as *Call / Chamada*.
- `roster` is unchanged: it already skips `you` and takes every `sN` key.

### The step (`pipeline.rs`)

- `separate_speakers(store, cfg, id)` reads `meta.speakers_source` and picks `mic.wav` or
  `system.wav`. The skip message names the missing track ("the mic audio is no longer stored").
- `set_speakers_source(store, id, source) -> Result<()>` (new): if the source differs from the
  stored one (`None` = `Call`), it saves the new value and clears the names in `speakers.json`.
  Otherwise it does nothing. Callers run it, then `separate_speakers`.
- Everything that already calls `separate_speakers` (session end, `Job::Retranscribe`, imports,
  `transcript use`) picks the stored track with no change at the call site. Imports never set it,
  so they stay `Call`.
- `StepResult::Done { speakers, took_s }` stays as it is.

### Step 1: CLI (`fofoca-cli.rs`)

- `fofoca-cli diarize <id> [--mic | --call]`: with a flag, `set_speakers_source` first. With
  neither flag, it uses the stored source (today's behaviour for every existing meeting).
- It prints the voice count and time as today, with the track: `3 voices on the mic, 4.2s`.
- Update the module doc comment's usage list.

### Step 2: UI

- **Mock:** `specs/025-assets/mic-speakers-mock.html` (AGENTS.md: mock before any `.svelte` edit).
- Tauri: `separate_speakers(id, source: Option<String>)`. `Some("mic" | "call")` →
  `set_speakers_source` then separate. `None` → today's behaviour. Refused while the meeting is
  recording, as today.
- `api.ts`: `separateSpeakers(id, source?)`. `fake.ts` mirrors it: it sets
  `meta.speakers_source`, splits the fake meeting's You lines into two voices, leaves Call lines
  unlabelled, and clears names when the source changes.
- Speakers tab (`MeetingView.svelte`), next to *Separate again*:
  - source `call` (or unset): a ghost button **Separate voices on the mic**, with
    `title="For a meeting in a room: several people on the laptop's mic"`.
  - source `mic`: the main button reads **↻ Separate again (mic)**, and a ghost button
    **Separate the call instead** switches back.
  - Both are disabled under the same conditions as *Separate again* (separating, processing, audio
    deleted). Changing the source asks for confirmation when any speaker has a name ("Speaker
    names will be cleared").
- Any logic that picks labels or button states goes in `app/src/lib/*.ts` with a test, not in the
  `.svelte` file.

### Tests

Rust:

- `assign` with `Mic`: You lines split by turns, Call lines get `speaker: None`, and no `you` key
  appears. With `Call`: today's tests pass unchanged.
- `set_speakers_source`: same source → names kept; a different source → names cleared and meta
  saved; `None` treated as `Call`.
- `meta.json` round trip with and without `speakers_source`; an old file without the field reads
  as `None`.
- `separate_speakers` with source `Mic` and no `mic.wav` → `Skipped` naming the mic track, and
  files untouched.
- The ignored real-model test (`speakers_step_on_a_real_recording`) gains a mic variant: the WAV
  copied as `mic.wav`, the fake lines as `Track::You`, source `Mic`.

TS (`npm test`): the Speakers tab's button labels and enabled state for each source.

### Acceptance (counts only; AGENTS.md "Privacy")

1. **Synthetic room:** `diarize-mix` builds a mix of 3–4 known voices. Put it as `mic.wav` (with a
   silent `system.wav`) in a scratch meetings folder, then run `fofoca-cli diarize <id> --mic`.
   Report the voices found and their speech-correct % (`diarize-score` on the same mix).
2. **Real in-room recording,** named by the user when the test runs and read in place: report the
   voice count and the time on the reference laptop, compared with the real number of people.
   No transcript text, names or ids go anywhere.
3. **Switch back:** `--call` on the same meeting brings back **You** lines and Call voices, with
   names cleared. Running `--mic` twice keeps the names.
4. **The chain keeps the source:** `fofoca-cli retranscribe <id>` on the scratch meeting from 1
   ends with the mic separated again.
5. **UI (browser preview, fake backend):** the button switches the source, the transcript shows
   *Pessoa N* on mic lines, and the confirmation appears when speakers have names.
6. All checks pass (`cargo test -p fofoca-core`, `cargo clippy --workspace --all-targets`,
   `npm run check`, `npm test`, `npm run build`).

## Known Gaps

- **Distant voices:** a laptop mic in a room picks up quieter, more reverberant voices than
  headphones. The 0.4 threshold (022) was tuned on call audio. Acceptance 2 measures it, and
  re-tuning is a follow-up if needed.
- **No choice at start:** the meeting is recorded as a call and switched afterwards. Live lines
  during an in-room meeting still say **You**.
- **One track at a time:** a room plus remote people is separated on one side only.
- **The user isn't recognised:** they appear as one of the *Pessoa N* until renamed.
- **The notes prompt** loses the "You" line labels on mic-separated meetings. Notes see names, or
  *Pessoa N*, as for call voices.
