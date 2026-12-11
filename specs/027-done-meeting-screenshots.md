Status: done
Branch: moacyrricardo/spec-027-meeting-screenshots-build

# 027 — Meeting screenshots

> **Design reference:** [`027-assets/screenshots-mock.html`](027-assets/screenshots-mock.html), the
> meeting page (review step, Screenshots tab, viewer, transcript with replay) and Settings → Storage
> with this change applied. It is the **source of truth for the UI**. Its "ⓘ annotations" list the
> decided behaviours A1–A8 (D7–D9, D12 below). `#review`, `#shots`, `#viewer`, `#replay`,
> `#transcript` and `#settings` land on each screen. The pictures in it are generated shapes, not
> real screenshots.
>
> **Two phases.** Phase 1 (this build) is everything except auto-triage. In the mock it's the state
> "screenshots on · suggestions off". Phase 2, auto-triage with a local vision model (D12), is built
> only after a bake-off on invented images, in its own branch.

## Context

During a call people take screenshots: a slide, a shared spreadsheet, a chat message. They land in
`~/Pictures/Screenshots/` with no link to the meeting. Afterwards the transcript says "as you can
see on this slide", and the slide is somewhere else. fo-foca should find the screenshots taken
while a meeting ran, let the user choose which belong to it, and show them with the transcript and
during replay.

What exists (read on `main` `3e939c5`):
- **Meeting times** (`model.rs` `MeetingMeta`): `started_at` (RFC 3339 with offset), `duration_s`
  (meeting time, pauses cut out), and `pauses: [{at_s, from, to}]` with wall-clock `from`/`to`
  (spec 010). There is **no `ended_at`**.
- **Meeting time is the timeline everything uses**: transcript lines, summary refs, pause markers
  and replay (014).
- **Spec 021** (PR #27, being reshaped) adds per-track wall-clock timing. A screenshot has a
  wall-clock time, so it needs **wall → meeting time**. 021 will provide that map; until then a
  simple formula is right to within the drift 021 measures.
- **Imports (012)** take `started_at` from the file's creation time (`lib.rs`, `info.created_at`),
  which need not be when the call happened.
- **Serving files**: the CSP is `img-src 'self' data:`. Audio is served by
  `fofoca_core::media::MediaServer`: loopback HTTP, a per-run token, and paths resolved only through
  the `Store`. There's no image serving and no `image` crate.
- **Settings → Storage** holds `StorageCard` (audio retention, 011) and the file paths card. A
  folder picker exists, `pick_export_folder` (023).
- **Export (023)** writes `<dest>/<YYYY-MM-DD Title>/` from the parts the user ticks.
- **Post-call steps** (`pipeline.rs`) record themselves in `steps_done`. The notes server
  (`servers.rs`) starts `llama-server` without `--mmproj`, so it is text-only.

**Survey of the reference laptop's screenshot folder (2026-12-10).** Only names and timestamps were
read, plus the PNG header's text keys; no picture was opened.
- 161 files, all PNG, all named `Screenshot From YYYY-MM-DD HH-MM-SS.png` (GNOME Shell, local time,
  no offset). Median ~145 KB, max ~1.6 MB.
- Every file has a PNG `tEXt` `Creation Time` (GLib `%c`, *with* offset, e.g. `Thu 10 Dec 2026
  02:03:22 PM -03`). It matches the name to within 0–2 s for all 161.
- **File dates can't be trusted alone.** Birth time equals the name time (≤ 1 s) for 115 files. For
  **46 (29 %) it's hours to days later**, and mtime equals birth time for those: the folder was
  copied or restored. Matching by mtime would put them into whatever meeting ran at copy time.
- No EXIF (GNOME PNGs carry none).

## Decision

### Matching

- **D1 · When a screenshot was taken**, first source that works:
  1. the **file name** (GNOME `Screenshot From YYYY-MM-DD HH-MM-SS`; KDE Spectacle
     `Screenshot_YYYYMMDD_HHMMSS`);
  2. the **PNG `tEXt` `Creation Time`** (header chunks before `IDAT` only, never pixels; a few known
     `%c` shapes; anything else is skipped);
  3. the file's **birth time** (`Metadata::created()`, statx);
  4. its **mtime**.

  The source used is recorded (`name` / `png` / `created` / `modified`) and shown in the viewer
  ("Matched by the time in its file name."). Name times are local without an offset. They are read
  in the system zone *at that date* (`chrono::Local`, DST-aware; in an ambiguous fall-back hour,
  the earlier time). Instants are compared, not strings.
- **D2 · Window: 1 min before `started_at` to 3 min after `ended_at`.** It's fixed, not a setting.
  Matches in the margins are tagged **just before** / **just after** and placed at 00:00 / at the
  end. Screenshots **taken while paused are not matched**, like the dropped audio.
  - **Back-to-back meetings:** a file in one meeting's core window and another's margin belongs to
    the core match. In two margins, it goes to the nearer meeting.
  - **Files:** `.png`, `.jpg`/`.jpeg`, `.webp` directly in the folder (not recursive). Hidden files
    are skipped.
  - **Imports (012) are not matched.**
- **D3 · One conversion function**, `screenshots::meeting_time(meta, t) -> Option<Placement>`:
  `at_s = (t − started_at) − Σ(to − from)` over pauses that ended before `t`, clamped to
  `[0, duration_s]`. Spec 021's wall → meeting map replaces its body when it lands. Nothing else
  computes screenshot times.
- **D4 · `ended_at`** (RFC 3339) is added to `MeetingMeta` and set at stop. For older meetings it's
  derived as `started_at + duration_s + Σ pause lengths`.
- **D5 · When:** scan **at stop** (in the session's finish path, before `Finished`) and **re-scan
  each time the meeting is opened**. The re-scan adds the after-margin and later files, and drops
  files that are gone. There's no live file watching. A scan is a `readdir` plus `stat`, and a header
  read only for names that don't parse. It runs off the UI thread.

### Storage

- **D6 · Reference in place; never copy, move or delete the user's screenshots.** The only copy is
  an export (D11). `<meeting>/screenshots.json` holds the list and the user's choices (format in
  Implementation). A file that's gone at a re-scan is dropped from the list. Audio retention (011)
  doesn't touch it.

### Review, viewing and replay (the mock's A1–A3, A5–A7)

- **D7 · Review step (A1–A3).**
  - **A1:** when a finished meeting has unreviewed screenshots, a **banner** on the meeting page
    says "*N* screenshots matched this call. Choose which ones stay" with **Review**. It opens the
    **Screenshots tab in review mode**. The tab keeps a **Review again** button. If a re-scan adds
    pictures after review, the banner returns for the new ones.
  - **Review mode:** a grid with **✓ Keep / ✕ Leave out** per picture, **Keep all** and **Done**.
    A summary line reads "*k* keep · *o* leave out · *n* not chosen yet".
  - **A2:** **before Done nothing is hidden.** Unreviewed pictures show everywhere, as kept.
    **Done applies the choices, and pictures the user didn't touch take the triage suggestion**
    (phase 2). Without a suggestion they're kept. **Keep all** marks every picture Keep.
  - **A3:** a suggestion is drawn **dashed** (a dashed note with the reason, and a dashed outline
    on the suggested button). The user's choice is a **filled** button (teal Keep, coral Leave out)
    with "Your choice" under it, plus "— differs from the suggestion" when it does. The choice always
    wins. Clicking the chosen button again clears the choice.
  - **After review**, the tab is the kept grid, with a hover **✕** per picture. A footer reads
    "*N* left out · show", listing them with **Put back**.
- **D8 · Viewer.** Click any picture (grid, inline row, replay panel) to open the viewer. It has the
  meeting time and its tag, "taken 2:09 PM", "*i* of *n*", prev/next (← →, Esc), the time-source
  line, **Show in transcript** (jumps to the first line at or after that time) and **✕ Not part of
  this call**. In the viewer that's **↩ Put back** for a picture already left out. Leaving one out
  outside review is immediate, with a toast: "Left out of this meeting — the file stays in its
  folder. **Undo**".
- **D9 · Transcript and replay (A5–A7).**
  - **Inline rows:** each kept screenshot sits in a row before the first line at or after its
    meeting time: a 96×60 thumbnail and "📷 09:45", styled like the pause marker. "just before" goes
    above the first line and "just after" below the last.
  - **A5:** **during replay**, a **panel inside the transcript card, under the full-width player**,
    sticky while scrolling. It shows the **most recent kept screenshot at the playback time**, with
    its time, "taken …", "Next at …", "*i* of *n*" and progress dots. It fades in when a new one
    arrives. Its inline row and thumbnail are **highlighted**. The player's bar gets **peach ticks**
    at each kept screenshot's time, and the legend gets a "screenshot" entry.
  - **A6:** **just scrolling, with no playback, shows no panel**, only the inline rows. The panel
    appears once replay has started.
  - **A7:** **left-out screenshots never appear**: not in the inline rows, the panel or the ticks.

### Settings and export

- **D10 · Settings → Storage → Screenshots card** (mock `#settings`), under the audio card:
  - **"Add screenshots taken during a meeting"**, **on by default**.
  - **Folder**, default `~/Pictures/Screenshots`, with **Choose folder…** (native picker) and
    **Use the default** (shown only when it differs).
  - A status line: "*N* pictures in this folder · newest …", "Folder not found — …" or the off
    text. A changed folder applies to meetings opened from then on; matched items keep their paths.
  - With the setting off, no scan runs and the tab is hidden for meetings without
    `screenshots.json`. Existing lists stay.
- **D11 · Export (023): a "Screenshots" part.** Kept pictures are copied into `screenshots/`:
  - named `mm-ss.<ext>` by meeting time, `before.<ext>` / `after.<ext>` for the margins, with
    `(2)` on collision;
  - `transcript.md` gets `![](screenshots/09-45.png)` at each one's inline position;
  - the part is disabled with "No screenshots kept" when there are none.

  This adds a row to the existing 023 dialog in the style of its Audio row. It isn't drawn in the
  027 mock.

### Phase 2: auto-triage (A4, A8) — built only after the bake-off

- **D12 · Design, kept here; not part of this build.**
  - Per screenshot, the image and the transcript lines within ±90 s (≤ 40 lines) go to a **local
    vision model**. The answer is JSON `{keep, reason}` at temperature 0.
  - It **suggests only**: it never sets a choice and never touches files.
  - It runs as its own post-call step after notes (`STEP_TRIAGE = "screenshots"` in `steps_done`),
    with the same job queue. It **doesn't gate `processed`** (011). It's skipped with a notice when
    nothing matched.
  - **A4:** the reason is shown, one line, under the suggestion.
  - **A8:** a second toggle in the Screenshots card, **"Suggest which screenshots to keep (uses the
    local vision model)"**, **off by default**, needing the main toggle on. Its note: "Reads each
    picture with the lines said around it and suggests keep or leave out — you decide. Needs the
    vision file for Qwen3.5-2B (637 MB) · found. Runs on this computer after the notes. Off by
    default." When the file is missing, "found" becomes a link to the Models tab.
  - **Variants** for the bake-off (rationale in the concern history, commit `110d9af`):
    - **A:** Qwen3.5-2B + its projector (F16, 637 MB). It's the notes model, so nothing new to
      download.
    - **B:** GLM-OCR (~0.9 GB + 0.46 GB) to read the text, with text-only Qwen3.5-2B judging it.
    - **C:** Qwen3.5-0.8B + its 195 MB projector.
    - **D:** LFM3-VL-2B.
    - **Baseline:** keep everything.
  - **Running it:** start a triage server once per meeting with `--mmproj`, `-c 8192` and
    `--image-max-tokens`, even when notes use 32K. Use `--no-mmproj-offload` where the GPU is full or
    on the CPU-only layout (spec 015).
    - **Memory:** Qwen3.5-2B is ~1,414 MiB at 8K, and the projector adds up to ~640 MB, so about
      2 GB, at the MX230's limit. Whisper never shares the GPU with it.
    - **Tokens:** one screenshot is ~1,000–3,000 image tokens.
  - **Bake-off, before any build. Invented inputs only**, never a real screenshot:
    - **Test set:** ~30 generated screenshots in `specs/027-assets/triage-bench/`, each with an
      invented pt-BR or English snippet and an expected label. They cover related, unrelated and
      hard cases.
    - **Runner:** `fofoca-cli triage-bench <dir> --variant … [--image-max-tokens N]
      [--cpu-projector]`.
    - **Measures:**
      - precision and recall of "leave out", with wrongly leaving out a relevant picture counted as
        the worse error;
      - reasons judged wrong, checked by hand;
      - seconds per image (encode / prompt / generate), on the GPU vs the CPU projector;
      - server load time;
      - peak VRAM and RAM at 8K and 32K;
      - accuracy vs `--image-max-tokens` 512 / 1024 / 2048;
      - repeat stability and JSON validity;
      - total step time for 1, 6 and 20 pictures.
  - **Privacy:** images and lines go only to the local server on 127.0.0.1. The reason text is
    derived from other people's content, so it's stored only in `screenshots.json`. It is never
    logged (the triage server never runs with llama-server's verbose or prompt-logging flags; its
    output goes to `logs/llama-server.log`), never printed by the CLI by default, and never
    exported.

## Implementation

### Core (`fofoca-core`)

- **`screenshots.rs`** (new; pure functions with unit tests):
  - `taken_at(path) -> Option<(DateTime<FixedOffset>, Source)>`: D1, with a minimal PNG chunk
    reader (signature, chunk walk to `IDAT`, `tEXt` key `Creation Time`). No new crate.
  - `meeting_time(meta, t) -> Option<Placement { at_s, place: Before|During|After }>`: D2–D4.
    Returns `None` in a pause or outside the window.
  - `scan(dir, meta) -> Vec<Item>`; `merge(existing, scanned) -> (Vec<Item>, added)`. The merge
    keeps choices and suggestions, drops gone files and appends new ones with `added_at`.
  - `review_pending(list) -> usize`: items without a choice that were never reviewed, i.e. all of
    them when `reviewed_at` is unset, otherwise those added after it.
  - `finish_review(list, now)`: D7 A2. Each item without a choice takes `suggestion.keep`, else
    keep. Sets `reviewed_at`.
  - `kept(list)`: items whose effective choice isn't leave-out (unreviewed counts as kept).
- **`screenshots.json`** (meeting folder):

  ```json
  { "version": 1, "folder": "~/Pictures/Screenshots", "reviewed_at": null,
    "items": [ { "path": "~/Pictures/Screenshots/Screenshot From 2026-12-10 14-09-45.png",
                 "taken_at": "2026-12-10T14:09:45-03:00", "source": "name",
                 "at_s": 585.0, "place": "during", "added_at": "2026-12-10T14:32:10-03:00",
                 "choice": null, "suggestion": null } ] }
  ```

  (An invented example.)
  - `choice`: `null` | `"keep"` | `"leave_out"`.
  - `suggestion` (phase 2): `{ "keep": bool, "reason": str, "model": str, "at": str }`.
  - Paths are stored with `~` collapsed (as `config.rs` does for the export folder).
  - No image data, no thumbnails, no content-derived fields in phase 1.
- **`model.rs`**: `MeetingMeta.ended_at: Option<String>`. **`session.rs`** sets it at stop, then
  runs the scan if enabled (D5).
- **`store.rs`**: `screenshots(id) -> Option<ShotList>` and `save_screenshots(id, &ShotList)`
  (atomic write, like `save_meta`).
- **`config.rs`**: `[screenshots] enabled = true`, `dir = "~/Pictures/Screenshots"`, written with
  `toml_edit` like `[audio]`. Phase 2 adds `suggest = false`.
- **`media.rs`**: `/<token>/<id>/shot/<n>` serves item `n` of that meeting's `screenshots.json`
  when the file exists, with `Content-Type` from the extension (`image/png|jpeg|webp`). It's
  resolved through the `Store` like the audio. Leave-out items are served too (the review grid and
  Put back need them); the UI decides what to show.
- **`export.rs`** (023): the `screenshots` part (D11). `PartsAvailability` gets `screenshots_kept`.
  Image links go into `transcript_md`.
- **CLI**: `fofoca-cli screenshots <id> [--rescan] [--json]` prints counts, times, sources and
  choices (no paths unless `--json`). `fofoca-cli export … --parts …,screenshots`.

### Tauri (`app/src-tauri`)

- `meeting_screenshots(id) -> ShotView { items: [{ n, url, taken_at, at_s, place, source, choice,
  suggestion }], reviewed: bool, pending: usize }`. It re-scans and merges first (D5), only when the
  setting is on and the meeting isn't recording.
- `set_screenshot_choice(id, n, choice: Option<"keep"|"leave_out">) -> ShotView`;
  `keep_all_screenshots(id)`; `finish_screenshot_review(id)`.
- `screenshot_settings() -> { enabled, dir, default_dir, exists, count, newest }`;
  `set_screenshot_settings(enabled, dir)`.
- **The folder picker:** `pick_export_folder` is generalized to `pick_folder(start)`, and the
  export dialog uses it too.
- **CSP:** `img-src 'self' data: http://127.0.0.1:*`.

### UI (`app/src`)

- **`lib/screenshots.ts`** (pure, type-only imports, with tests):
  - `placeInline(segments, items)`: which row goes before which line, plus before/after;
  - `currentAt(items, t)`: the replay panel's picture, next, and index;
  - `ticks(items, duration)`;
  - `reviewSummary(items, hasSuggestions)`;
  - `effectiveAfterDone(items)`;
  - `label(item)`: `09:45` / "just before" / "just after".
- **`MeetingView.svelte`**:
  - the review banner;
  - the 📷 Screenshots tab, with its count;
  - inline rows in the transcript;
  - the replay panel inside the transcript card when replay is active (`active` already exists);
  - opening the viewer.
- **`Player.svelte`**: a `shots: number[]` prop for the ticks, and the legend entry.
- **New:** `ScreenshotsTab.svelte` (review mode and kept mode), `ScreenshotViewer.svelte`,
  `ScreenshotPanel.svelte`, `ScreenshotsCard.svelte` (in the Storage tab).
- **`ExportDialog.svelte`**: the Screenshots row.
- **`lib/types.ts` / `lib/api.ts`**: the types and calls above.
- **`lib/fake.ts`**: a fake for every new command. Pictures are generated SVG data URIs, like
  `tone()` for audio. Two fake meetings have matches (one reviewed, one not) and one has none.

### Tests

- **Core unit tests:**
  - both name patterns, the `%c` creation time with offset, and the fallback order;
  - DST (spring gap, fall-back ambiguity);
  - pause skipping, margins and back-to-back meetings;
  - `meeting_time` around pauses;
  - merge keeps choices, drops gone files and flags new ones;
  - `finish_review` with and without suggestions;
  - media serves listed shots only (an unlisted path or another meeting's index gives 404);
  - an export with screenshots (names, collisions, md links).
- **UI tests:** `screenshots.test.ts` for placement, `currentAt`, ticks and the review summary.
- **Fixtures:** generated PNGs only, written by the tests into temp dirs. No real screenshot is
  used.
- **Checks:** `cargo test -p fofoca-core`, `cargo clippy --workspace --all-targets` (no warnings),
  and in `app/`: `npm run check && npm test && npm run build`.
- **Live check** (real binaries, reference laptop): record a short meeting, take screenshots before,
  during, while paused and after, then check the matches, review, replay and export. Report counts
  and timings only.

## Known Gaps

- **Auto-triage (D12)** isn't built here. The **bake-off and the variant choice** come first, and
  phase 2 gets its own branch. Until then the review has no suggestions: untouched pictures are
  kept on Done.
- **Margins are fixed** (1 min / 3 min). Making them a setting is open.
- **Deleted or moved screenshots vanish from the meeting** at the next re-scan, since files are
  referenced, not copied. A per-meeting "keep copies" option is open.
- **Imports (012) aren't matched.** A manual "Find screenshots from <date, time>" is open.
- **Timezone changes** (travel) between meeting and screenshot: name times are off by the
  difference. The PNG creation time is right but comes second.
- **Other screenshot tools** fall back to the creation time or file dates. Only the GNOME and KDE
  name patterns are parsed.
- **No live matching** during the recording. A counter on the Live screen could poll later.
- **Spec 021:** until its wall → meeting map lands, placement uses the simple formula (D3), which is
  off by the track drift 021 measures. In practice that's seconds.
- **Summaries (005)** don't use screenshots. Screen recordings, OCR search and adding pictures by
  hand are out of scope.

## Implementation Notes

Phase 1 was built on `moacyrricardo/spec-027-meeting-screenshots-build` (PR #52, stacked on the spec PR #51).
Auto-triage (D12) **is not built**. `screenshots.json` and `ShotView` keep a nullable
`suggestion` that nothing writes yet, and the review shows no suggestions, so untouched pictures
are kept on Done.

### How the build differed from the spec

- **D1:** a file name inside a spring-forward gap gives no name time, so the next source (the PNG
  creation time, then file dates) is used. Older GNOME's `Screenshot from …` and a ` (2)` copy
  suffix are accepted. The PNG `Creation Time` shapes read are GLib `%c` in English and
  Portuguese, RFC 3339 and RFC 2822. A time without an offset is skipped.
- **D2:** when a picture is exactly as far from one meeting's end as from the next one's start,
  the **earlier** meeting takes it. Found in the eval; before that fix both meetings matched it.
- **D2, a meeting still recording (review fix):** only finished meetings used to claim pictures.
  So a meeting opened while the next call was recording took that call's early pictures, and
  the stop scan took them as well: both matched. Now an unfinished meeting that isn't an import
  and started less than **12 h** ago counts as recording. It claims every picture from its start,
  plus its own 1-min margin before it on the nearer-margin rule. Its end isn't known yet
  (`duration_s` is written only at Stop). An older unfinished meeting never stopped cleanly and
  claims nothing, so it can't swallow later calls' margin pictures.
- **D5 / D6:** when the folder is missing (e.g. unmounted), the list is left as it is instead of
  dropping every item, so choices aren't lost. Single files that are gone are still dropped.
  Items from a previously set folder stay while their files exist. **On a re-scan, an item the
  user hasn't chosen that the scan no longer matches is dropped** when it's in the scanned folder,
  so a picture another meeting has since claimed leaves this one. Items chosen Keep or Leave out
  are never dropped, and Done gives every reviewed picture a choice. A picture taken in the
  minute before the next call starts can still stay with the earlier meeting. That happens if the
  earlier meeting was scanned before the next call existed and the user chose it before the next
  call's scan. No `screenshots.json` is
  written for a meeting where nothing ever matched. Since the eval fix, the file isn't rewritten
  when a re-scan changes nothing.
- **D10:** the default folder is `<XDG pictures dir>/Screenshots`, which is `~/Pictures/Screenshots`
  on an English system.
- **D11:** the export part starts **unticked**, like Audio, so copies are made only when asked.
  The links in `transcript.md` are written only when the pictures go along. A name with a space
  (`09-45 (2).png`) uses the `![](<…>)` form. Pictures are stored uncompressed in the zip.
- **Tauri:** `ShotView` also carries `enabled` (the UI needs it to hide the tab when the setting
  is off). `pick_folder(start, title)` takes a window title and expands `~` in `start`.
- **UI:** in review mode, "Not part of this call" in the viewer sets the choice without the toast;
  outside review it's immediate with Undo, which restores the previous choice (possibly "not
  chosen"). The tab's note links to Settings → Storage (`Settings` takes an `initialTab`).
  Browser-preview routes: `#review`, `#shots` (a reviewed meeting), `#viewer`, `#replay` and
  `#storage` (the mock's `#settings`).
- **CLI:** `screenshots <id> --rescan` scans even when the setting is off.

### What was measured and checked

- `cargo test -p fofoca-core`: 106 passed (19 new, two of them from the review fix: a meeting
  scanned while the next one records, with the control order; and the re-scan dropping what a
  recording meeting claimed). `npm test`: 32 passed (10 new). Clippy and
  `svelte-check` have no warnings. All fixtures are invented: PNGs written byte by byte in temp
  folders, and generated SVG pictures in the fake backend.
- **Browser preview only** (fake backend, headless Chromium): each route was rendered and compared
  with the mock. That found three cosmetic issues (a missing space, a wrapping export row, a
  lowercased "PM"), all fixed.

### Not verified yet

- Nothing has run in the **desktop app**. Not checked: image serving through the CSP in
  WebKitGTK, the native folder picker, the stop scan inside a real session, and scan time on a
  real folder.
- The spec's **live check** on the reference laptop (record, take screenshots before, during,
  while paused and after, then review, replay and export) has not been done. No real screenshots
  or meetings were used.
- `fofoca-cli screenshots` was not run (it would read the real config).
- Clicks and keys (review buttons, viewer keys, Undo) are covered by the logic's unit tests and by
  reading the code. They weren't driven in a browser.

### Deferred

- Localized screenshot folder names (GNOME translates "Screenshots"): the user picks the folder
  once.
- A kept picture deleted between opening the export dialog and pressing Export fails the export,
  as audio does. It could be skipped instead.
- Auto-triage (D12, phase 2), after the bake-off.

### Change division

There's no `CONTRIBUTING.md`; this follows AGENTS.md. The renames are their own commits
(todo→doing, doing→done). The enabling refactor (`pick_export_folder` → `pick_folder`) comes
first. Then one logical change per commit, each checked and pushed: `ended_at`, matching, the stop
scan, media serving, export, CLI, Tauri commands, UI logic, UI. The two eval fixes have their own
`spec-027` commits. One divergence: the last UI commit also carries the two-line `~` expansion in
`pick_folder`. No version bump: versions change in their own release PR.
