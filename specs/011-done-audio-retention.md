Status: done
Branch: moacyrricardo/spec-011-audio-retention

# 011 — Audio retention

## Context

Every meeting keeps `mic.wav` and `system.wav` forever (~115 MB per hour at 16 kHz mono s16 ×2).
Audio is the most sensitive artefact — other people's voices — and after transcription,
speaker separation (003) and the grounded summary (005) it is rarely needed. Keeping it should be
a choice, not the default by accident.

## Decision

> **Update (2026-12-10):** new installs default to `days` with N = 7, so the audio is still there to
> replay or re-run. `after_processing` stays available. A config file that already exists but has
> no `[audio]` table (written before this spec) keeps `after_processing` / 30, the policy it ran
> with, until the user picks one in Settings → Storage: switching it to 7 days would delete, at
> the next startup, the audio of older meetings whose steps failed, which is all there is to retry
> them with.

- Setting **Keep meeting audio**: `always` | `after_processing` (**default**) | `days` (N, default
  30).
  - `after_processing`: audio is deleted once the post-call pipeline (transcription drain, 003
    speaker separation, 005 summary) has finished successfully. If a step failed, audio is kept so
    it can be retried.
  - `days`: deleted N days after the meeting started, checked at app start and after each meeting.
- **Per meeting**: "Keep audio" toggle (overrides the global setting, e.g. for a call that must be
  re-listened) and "Delete audio now".
- Transcript, summaries, labels and speakers are **never** deleted by this setting.
- Imported recordings (012): the original file outside fofoca's folder is never touched.

## Implementation

- `fofoca-core`
  - `config.rs`: `[audio] keep = "after_processing" | "always" | "days"`, `keep_days = 30`.
  - `model.rs`: `MeetingMeta.keep_audio: Option<bool>` (per-meeting override),
    `audio_deleted_at: Option<String>`, `processed: bool` (all post-call steps succeeded).
  - `retention.rs`: `apply(store, cfg, now) -> Vec<(id, freed_bytes)>` — pure decision function
    (`should_delete(meta, cfg, now)`) + deletion of `*.wav` and recording `audio_deleted_at` via
    `Store::update_meta`. Unit tests for every policy/override combination.
  - Post-call pipeline sets `processed = true` and calls `retention::apply` for that meeting.
- Tauri: run `retention::apply` at startup (background thread); commands `set_keep_audio(id, bool)`,
  `delete_audio(id)`; Settings → Storage section with the policy and total audio size.
- UI: meeting page shows "Audio kept" / "Audio deleted on …" and the two controls; actions that
  need audio (re-run speakers, precise words) are disabled once it's gone.
- CLI: `fofoca-cli retention [--dry-run]`.

## Known Gaps

- No compression (e.g. Opus) as a middle ground — later if people want to keep audio cheaply.
- No secure-erase; files are unlinked normally.

## Implementation Notes

- **"Processed" is conservative**: set at the end of a recording only if speaker separation
  returned *Done* (a skip because the models are missing counts as not done) and the final notes
  step produced grounded notes or no summary was requested / too little was said. Any failure,
  fallback summary or skip keeps the audio so the step can be re-run.
- **Existing meetings are untouched**: they predate the `processed` flag (defaults to false), so
  "after processing" never deletes them; only "after N days" would.
- The policy is applied for the meeting that just finished (before `Finished` is emitted, with a
  notice) and to all meetings in a background thread at app start. Settings changes apply at once.
- Settings writes only the `[audio]` table with **`toml_edit`**, keeping the user's comments and
  layout; the app's config is now behind a `RwLock` so the change takes effect without restarting.
- Per-meeting `keep_audio` is `Some(true)` or absent ("follow the setting"); the spec's "keep" toggle
  maps to that. "Delete audio now" asks for confirmation inline.
- "Separate again" is disabled once audio is gone; "Write checked notes" still works (it only needs
  the transcript).
- Tests: every policy/override combination; apply deletes only `*.wav`, records the time, dry run
  deletes nothing, idempotent; saving the policy keeps a hand-written comment in config.toml.
- UI checked in the browser preview (Settings → Storage, meeting audio line). Not yet tried with
  real recordings.

### Review fixes (#50, 2026-12-15)

- **S1, an upgrade deleted retry audio:** a config without an `[audio]` table picked up the new
  7-day default, so a finished, unprocessed meeting older than a week lost both tracks at startup
  (after-processing had kept them for a retry). Such a file now reads as `after_processing` / 30
  (`AudioConfig::before_days`); a new install, with no file, is written with `days` / 7. Tests:
  `config::new_installs_keep_audio_a_week_and_existing_files_keep_their_policy`,
  `retention::an_upgrade_keeps_the_audio_of_old_unprocessed_meetings` (fails without the fix).
- **S2, a test that expired:** `apply_deletes_only_audio` used the default policy, counted from
  the meeting's real creation time, against a fixed date, so it failed from 2026-12-13 15:00 UTC.
  It now names an after-processing policy.
- **S3, two tests shared a folder (re-review):** the S1 config test used the same temp folder
  name as `saving_the_audio_policy_keeps_the_rest_of_the_file`; run in parallel, one deleted the
  other's file (10 of 10 runs failed). Both now take their own `tempfile::tempdir()` (0 of 10).
