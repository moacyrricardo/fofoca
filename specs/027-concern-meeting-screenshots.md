Status: concern
Branch: moacyrricardo/spec-027-meeting-screenshots

# 027 — Screenshots taken during a meeting

> **Design reference:** [`027-assets/screenshots-mock.html`](027-assets/screenshots-mock.html), a
> clickable facsimile of the meeting page and Settings → Storage with only this change applied.
> Its "ⓘ annotations" mark what's invented. `#shots`, `#viewer`, `#transcript` and `#settings` land on each
> screen. The pictures in it are generated shapes, not real screenshots.

## Problem

During a call people take screenshots: a slide, a shared spreadsheet, a chat message. They end up
in `~/Pictures/Screenshots/` with no link to the meeting. Afterwards, the transcript says "as you
can see on this slide" and the slide is somewhere else.

The idea: fo-foca finds the screenshots taken while a meeting was running, by time, and shows them
with that meeting. The user can exclude any of them ("not part of this call"). It's a setting: on or
off, and the folder can be changed.

This concern explores how to match (§1), when (§2), where the result lives (§3), how it looks (§4)
and how it fits the code (§5). It ends with a recommendation and the questions only the user can
answer.

## What exists today

- **Meeting times** (`model.rs` `MeetingMeta`): `started_at` (RFC 3339 local, with offset),
  `duration_s` (meeting time, pauses excluded), and `pauses: [{at_s, from, to}]` with wall-clock
  `from`/`to` (spec 010). There is **no `ended_at`**. It can be derived as `started_at + duration_s +
  Σ pause lengths`. That's exact only if `duration_s` tracks the wall clock, which spec 021 questions
  (below).
- **Meeting time is the timeline everything uses**: transcript lines, summary refs, pause markers
  and replay (014) are all in seconds from the start, with pauses cut out.
- **Spec 021 (todo, PR #27)** records per-track wall-clock checkpoints (`timing.json`) and maps
  track time to wall time through them. A screenshot has a wall-clock time, so it needs the reverse:
  **wall → meeting time**. 021's checkpoints give exactly that mapping. Until 021 lands, the simple
  formula (`wall − started_at − closed pauses before it`) is right to within the drift 021 measures.
  The transcript clock follows the longer track (the call track in 6 of 8 surveyed meetings), so in
  practice the error is a few seconds.
- **Imports (012)** set `started_at` from the file's creation time (`lib.rs`, `info.created_at`),
  which may not be when the call happened.
- **Serving files to the web view**: the CSP is `img-src 'self' data:`. Audio is served by
  `fofoca_core::media::MediaServer`, a loopback HTTP server with a per-run token that only resolves
  paths through the `Store` (spec 014 fix). There's no image serving and no `image` crate.
- **Settings → Storage** holds `StorageCard` (audio retention, 011) and the file paths card. A
  folder picker exists: `pick_export_folder` (023).
- **Export (023)** writes `<dest>/<YYYY-MM-DD Title>/` with parts the user ticks.
- No file-watching crate (`notify`) is in the dependencies.

## Survey of the screenshot folder (2026-12-10, names and timestamps only)

The reference laptop's `~/Pictures/Screenshots/` was listed in place. No picture was opened. Only
the PNG header's text keys and its `Creation Time` value were read, and only to compare times.

- **161 files, all PNG, all named `Screenshot From YYYY-MM-DD HH-MM-SS.png`** (GNOME Shell, local
  time, no offset). Size: median ~145 KB, max ~1.6 MB, 32 MB in all.
- **Every file has a PNG `tEXt` `Creation Time`** (and `Software`), written by GNOME. It's a
  locale-formatted date *with* an offset (`Thu 10 Dec 2026 02:03:22 PM -03` pattern). It matches the
  name to within 0–2 s for all 161 (the name truncates seconds).
- **File times can't be trusted alone.** Birth time (`statx` btime) equals the name time (≤ 1 s) for
  115 files. For **46 (29 %) it is hours to days later**, and mtime equals btime for all of them. The
  folder was evidently copied or restored at some point, so those files carry the copy's time.
  Matching by mtime would put these 46 into whatever meeting ran when they were copied.
- No EXIF: GNOME's PNGs have none. JPEG/WebP tools may have it, but it isn't seen here.

## 1. Matching: when was a screenshot taken?

### Options for the timestamp

| Source | Reliability | Notes |
|---|---|---|
| **A. File name pattern** | Exact on GNOME (161/161) | Local time without offset. Needs a parser per tool. GNOME and KDE Spectacle (`Screenshot_YYYYMMDD_HHMMSS`) cover most Linux desktops. Survives copies. |
| **B. PNG `Creation Time` text** | Exact (161/161), with offset | Locale-dependent format (GLib `%c`). Parse a few known shapes, else skip. Survives copies. Reads only the header chunks before `IDAT`, never pixels. |
| **C. Birth time (btime)** | Right unless the file was copied (71 %) | `std::fs::Metadata::created()` (statx). Not on every filesystem. |
| **D. mtime** | Same as C here, and worse after edits | Changes when a screenshot is cropped or annotated in place. |
| E. EXIF `DateTimeOriginal` | Not present (GNOME) | Would need a parser crate. Skip. |

**Recommendation: A → B → C → D**, first that works, and record which one was used (`source`) so
the UI can say "time from the file date" when it fell back. The name is preferred over B because it's
cheaper (no file read) and the same within 2 s.

**Timezone.** Name times are local without an offset. Interpret them in the system's local zone *at
that date* (`chrono::Local.from_local_datetime`), which handles DST. In an ambiguous fall-back hour,
take the earlier time. B carries its own offset. Compare instants, not strings, against `started_at`
(which has an offset). If the zone changed between the meeting and the screenshot (travel), A is off
by the difference and B is right. That's rare enough to accept.

### Window, pauses and margin

- **Window:** `[started_at − before, ended_at + after]`. Add **`ended_at`** (RFC 3339) to
  `MeetingMeta` at stop. It's cheap and avoids deriving the end from `duration_s`. For older meetings,
  derive it as above.
- **Margin:** screenshots just before the call (the agenda being prepared) or just after (the chat
  scrolled back) often belong to it. Recommend **1 min before, 3 min after**, fixed (not a setting at
  first). Margin matches are placed at 00:00 / at the end and tagged "just before" / "just after".
- **Pauses (010):** a pause means "this part isn't the meeting". Recommend **not matching**
  screenshots taken while paused, consistent with the audio being dropped. (Alternative: match them,
  place them at the pause marker and tag them "while paused". See Q3.)
- **Meeting time:** `at_s = (t − started_at) − Σ (to − from)` over pauses that ended before `t`,
  clamped to `[0, duration_s]`. Once 021 lands, use its wall → meeting map instead. It's one
  function, `screenshots::meeting_time(meta, timing, t)`, so the swap is local.
- **Back-to-back meetings:** a file inside one meeting's core window and another's margin belongs
  to the core match only. Two margins: the nearer meeting.
- **Which files:** `.png`, `.jpg`/`.jpeg`, `.webp` directly in the folder (not recursive). Hidden
  and partial files (`.*`, `~`) are skipped.
- **Imports (012):** no automatic matching. `started_at` is the file's creation time, not
  necessarily the call's. (Later: a manual "Find screenshots from …" if wanted. See Q5.)

## 2. When to match

| Option | Pros | Cons |
|---|---|---|
| **A. At stop** (in the finish path, before `Finished`) | One scan, result ready when the page opens; a snapshot that survives a later folder change | Misses screenshots in the after-margin (taken after Stop) |
| **B. When the meeting is opened** | Always current; picks up the after-margin and files added later; nothing to keep in sync | Re-scans each time (cheap: one `readdir` of ~160 names, ms); if the folder setting changed, old meetings look elsewhere |
| **C. Live (inotify / `notify` crate)** | Could show "📷 2" on the Live screen during the call | New dependency and a watcher thread for a counter; the meeting page isn't shown while recording anyway |

**Recommendation: A + B.** Scan at stop and write the result (§3), then re-scan when the meeting is
opened. The re-scan adds new matches (the after-margin) and marks files that disappeared. The scan
reads names and `stat`s. It falls back to B's header read only for files whose name doesn't parse.
It's milliseconds and runs off the UI thread. Live (C) is deferred. If a counter on the Live screen
is wanted later, a 10 s `readdir` poll during recording is enough. It needs no new crate.

## 3. Storage

### Reference in place vs. copy

| Option | Pros | Cons |
|---|---|---|
| **A. Reference in place** (path + time in the meeting folder) | No duplicate of sensitive images; excluding hides without deleting anything; no disk cost | The user deleting or moving a screenshot removes it from the meeting; a folder setting change orphans nothing (paths are absolute) but new scans look in the new folder |
| **B. Copy into `<meeting>/screenshots/`** | The meeting is self-contained; export and retention handle one folder | Doubles sensitive content; excluding must delete the copy; fo-foca owns the user's images now and needs a retention rule (011) for them |
| C. Hard link | No extra disk, survives deletion of the original | Same filesystem only (often not: `~/.local/share` vs a custom folder on another disk); behaves like B for privacy |

**Recommendation: A, reference in place.** Screenshots are the user's own files in the user's own
folder. fo-foca shows them and never moves, copies or deletes them, the same rule as imported
originals (011). A missing file shows as "moved or deleted" once and is then dropped from the list.
Copying happens only on **export** (§5), when the user asks for it.

### What's stored

`<meeting>/screenshots.json`, written at stop and updated by re-scans and exclusions:

```json
{ "folder": "~/Pictures/Screenshots",
  "items": [ { "path": "~/Pictures/Screenshots/Screenshot From 2026-12-10 14-03-22.png",
               "taken_at": "2026-12-10T14:03:22-03:00", "source": "name",
               "at_s": 1102.0, "where": "during", "excluded": false } ] }
```

(Invented example. `where` is `before` / `during` / `after`; paths are stored with `~` collapsed, as
`config.rs` does for the export folder.)

- **Exclusion lives here, as `excluded: true`**. The item is kept, not removed, so a re-scan
  doesn't re-add it. Undo flips it back. Storing it in `meta.json` would work too, but it would grow
  the file every list view reads (`Store::list`) for data only the meeting page needs.
- No image data, no thumbnails, no content-derived fields.
- **Retention (011)** deletes audio only. Nothing here changes: the JSON holds paths, and the
  images aren't fo-foca's to delete.

## 4. UI

### Meeting page

- **A "📷 Screenshots N" tab** after Transcript (mock `#shots`): a grid of thumbnails in time order,
  each with its meeting time (`12:34`, or "just before"/"just after"). Click one to open a viewer
  with prev/next, the time, "Show in transcript" (jumps to the line at that time, like a summary time
  chip) and **"Not part of this call"**.
- **Exclude** hides it at once and shows a toast with **Undo**. The tab footer says "1 excluded ·
  show" to list and restore excluded ones. Also reachable from a hover button on each thumbnail.
- **Inline in the transcript** (mock `#transcript`): a small row of thumbnails between the lines at
  its time, styled like the existing "— paused at 12:00 —" marker. That's where "as you can see on
  this slide" is read. Clicking opens the same viewer.
- **Replay (014):** no change beyond the inline row scrolling with Follow. Popping the picture up as
  playback passes it is possible later, but it's intrusive. Out of scope.
- The tab is hidden when the feature is off and the meeting has no `screenshots.json`. When it's on
  and nothing matched, the tab doesn't show either. An empty tab is noise.

### Settings → Storage

A **Screenshots** card under the audio card (mock `#settings`):
- "Add screenshots taken during a meeting" (toggle).
- Folder: `~/Pictures/Screenshots` with **Choose folder…** (reuses the 023 folder picker) and
  "Use the default".
- A status line from a dry scan: "161 pictures in this folder" or "Folder not found". Changing the
  folder applies to meetings opened from then on. Already-matched items keep their paths.
- One sentence on privacy: "They stay where they are — fo-foca only shows them with the meeting."

### Out of scope

- **Notes / summary (005)** using the screenshots: the summary model is text-only, so this would
  need a vision model and GPU budget (MX230, spec 015). Not trivial, so it's left out.
- OCR of screenshots, screen recordings (`~/Videos/Screencasts`), clipboard-only screenshots.
- Adding pictures to a meeting by hand (drag & drop). It would be a natural follow-up (Q6).

## 5. Fit with the code

- **core `screenshots.rs`** (new, pure where possible):
  - `taken_at(path) -> Option<(DateTime<FixedOffset>, Source)>`: name patterns, then the PNG
    `tEXt Creation Time` (header chunks only), then `created()`, then `modified()`.
  - `meeting_time(meta, t) -> Placement { at_s, where } | None` (pauses, margins; later 021's map).
  - `scan(folder, meta) -> Vec<Item>` and `merge(existing, scanned)`, which keeps `excluded`, marks
    missing files and adds new matches. Unit tests cover the naming patterns, DST, pauses, margins,
    back-to-back meetings and exclusion surviving a re-scan.
- **`model.rs`**: `MeetingMeta.ended_at: Option<String>` (set by `session.rs` at stop).
  **`store.rs`**: `screenshots(id)` / `save_screenshots(id, …)`.
- **`config.rs`**: `[screenshots] enabled = true, dir = "~/Pictures/Screenshots"`, written with
  `toml_edit` like `[audio]`.
- **`media.rs`**: serve `/<token>/<id>/shot/<n>` only for a non-excluded item listed in that
  meeting's `screenshots.json` whose file still exists, with the right `Content-Type`. Add
  `http://127.0.0.1:*` to `img-src` in the CSP. That's the same trust boundary as audio, and narrower
  than opening the asset protocol to an arbitrary folder. Full-size PNGs scaled by CSS with
  `loading="lazy"`; no thumbnail generation (median 145 KB).
- **`export.rs` (023)**: a **Screenshots** part. Non-excluded files are copied to
  `screenshots/<mm-ss>.png` (meeting time, with `(2)` on collision), and `transcript.md` gets an
  image link at each one's place. It's disabled with a reason when none are matched.
- **Tauri**: `meeting_screenshots(id)` (re-scan + list with URLs), `set_screenshot_excluded(id, n,
  bool)`, `screenshot_settings()` / `set_screenshot_settings(enabled, dir)`, and
  `pick_screenshot_folder` (or a generalized `pick_folder`).
- **UI**: `app/src/lib/screenshots.ts` (pure: grouping by line, labels, the inline-row placement)
  with tests. `MeetingView.svelte` gets the tab and the inline rows, plus a `ScreenshotViewer.svelte`.
  `ScreenshotsCard.svelte` goes in the Storage tab.
- **`fake.ts`**: fakes for all the commands above, returning generated SVG data-URI pictures (like
  `tone()` fakes audio).
- **CLI**: `fofoca-cli screenshots <id> [--rescan]` prints count, times and sources (no paths by
  default).
- **GPU budget:** none. A folder listing and a few header reads.

## Recommendation

Match by **file name first** (then the PNG creation time, birth time, mtime) in the local zone, in a
window of **1 min before to 3 min after**, skipping pauses. **Scan at stop and re-scan on opening.**
**Reference files in place** in `screenshots.json` with `excluded` flags. Never copy or delete them,
except a copy on export. Show them in a **Screenshots tab** with a viewer and in a **small inline
row in the transcript**. Add a **Screenshots card in Settings → Storage** (toggle + folder). Serve
the pictures through the existing loopback media server. Build `wall → meeting time` as one
function, so spec 021's map slots in when it lands.

## Open questions for the user

1. **Default on or off?** On is useful from the first call and nothing leaves the folder. Off is
   the cautious default for a folder full of other people's messages. (Recommend: **on**, since the
   pictures are only shown inside fo-foca and are never copied.)
2. **Margins**: are 1 min before / 3 min after right, and should they be a setting?
3. **Screenshots taken while paused**: skip them (recommended, like the audio) or show them at the
   pause marker?
4. **Copy instead of reference?** Is "the meeting loses a screenshot if I delete it from the folder"
   acceptable? Or should there be a per-meeting "Keep copies with this meeting"?
5. **Imports**: never match, or offer a manual "Find screenshots from <date, time>"?
6. **Add a picture by hand** (drag & drop onto the meeting) as a follow-up, or not needed?
7. **Inline row in the transcript**: wanted, or the tab alone?
