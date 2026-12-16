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
  - **Back-to-back meetings:** one arbiter decides which meeting owns a picture (D13). A core
    match beats a margin match, and in two margins the nearer meeting wins.
  - **Files:** `.png`, `.jpg`/`.jpeg`, `.webp` directly in the folder (not recursive). Hidden files
    are skipped.
  - **Imports (012) are not matched.**
- **D3 · One conversion function**, `screenshots::meeting_time(meta, t) -> Option<Placement>`:
  `at_s = (t − started_at) − Σ(to − from)` over pauses that ended before `t`, clamped to
  `[0, duration_s]`. Spec 021's wall → meeting map replaces its body when it lands. Nothing else
  computes screenshot times.
- **D4 · Wall-clock times come from the moment a control is pressed.**
  - **New recordings:** Stop, Pause and Resume each carry the wall-clock time read when the user
    pressed them (in the command handler, before the command is queued). The session stores *that*
    time. It never stores the time the capture worker handled the command, so a worker busy with
    transcription or a summary can't stretch the window. `ended_at` (RFC 3339, new in
    `MeetingMeta`) is Stop's time.
  - **Stop while paused:** the open pause is closed at Stop's time (`to = ended_at`). So the
    meeting's last stretch is a pause: pictures in it aren't matched, and the after-margin starts at
    `ended_at`.
  - **Legacy meetings** (no `ended_at`), conservative:
    - **all pauses closed:** the end is `started_at + duration_s + Σ pause lengths`;
    - **ended inside an open pause** (`to` missing): the true stop time is unknowable, so matching
      **stops at that pause's `from`**. Nothing after it is matched: no pause, no after-margin.
- **D5 · When:** scan **at stop** (in the session's finish path, after `ended_at` and `finished`
  are written, before `Finished`), and **re-scan each time the meeting is opened** and before an
  export.
  - The re-scan adds the after-margin and later files, re-checks ownership (D13) and files (D15,
    D16).
  - **The setting is read at the moment of each automatic folder read**, from the live config, not
    a copy taken at session start. When it's off, no folder is read: not at stop, not on open, not
    for the Settings status line.
  - There's no live file watching. A scan is a `readdir` plus `stat`, a header read only for names
    that don't parse, and a hash of new or changed files (D16). It runs off the UI thread, under the
    meeting's lock (D14).

### Storage

- **D6 · Reference in place; never copy, move or delete the user's screenshots.** The only copy is
  an export (D11). `<meeting>/screenshots.json` holds the list and the user's choices (format in
  Implementation). An item leaves the list only by the rules of D13 (another meeting owns it) and
  D15 (its file is confirmed gone). Audio retention (011) doesn't touch it.

### Review, viewing and replay (the mock's A1–A3, A5–A7)

- **D7 · Review step (A1–A3).**
  - **A1:** when a finished meeting has unreviewed screenshots, a **banner** on the meeting page
    says "*N* screenshots matched this call. Choose which ones stay" with **Review**. It opens the
    **Screenshots tab in review mode**. The tab keeps a **Review again** button. If a re-scan adds
    pictures after review, the banner returns for the new ones.
  - **Review mode:** a grid with **✓ Keep / ✕ Leave out** per picture, **Keep all** and **Done**.
    A summary line reads "*k* keep · *o* leave out · *n* not chosen yet · Changes apply when you
    press Done."
  - **A2, the review is a draft:**
    - Keep, Leave out and Keep all change a **draft** held by the meeting page. Nothing is written
      and **nothing is hidden** before Done. The transcript, replay panel, ticks and kept grid keep
      showing the saved choices, and unreviewed pictures show as kept.
    - **Done applies the whole draft in one write** (D14). Drafted pictures take their drafted
      choice. Pictures the user didn't touch take the triage suggestion (phase 2), or Keep without
      one. `reviewed_at` is set in the same write.
    - **Leaving review:** switching tabs on the meeting page keeps the draft, and coming back shows
      it. Leaving the meeting page or closing the app discards it. Nothing was written, so nothing
      changes.
    - **Reopening** (Review again, or the banner after new pictures): the draft starts from the
      saved choices.
    - **A draft edit is tied to the bytes it was made on:** the picture's id *and* its sha256 as
      listed when the edit was made.
    - **If the list changed meanwhile** (a re-scan; Done gets "stale", D14): the page reloads the
      list.
      - It **keeps** the draft for pictures still present with the same sha256.
      - It **drops** the draft for pictures that are gone, and for pictures whose bytes changed.
        Those show with no choice and the label "Changed since your review" (they're held back,
        D16).
      - A notice says what happened ("The list changed. *n* of your choices were for pictures that
        changed or left and were cleared. Check them and press Done again."), and nothing is
        applied until the user presses Done again.
    - **The server checks it too:** each draft entry sent with Done carries its sha256. An entry
      whose picture's current sha256 differs refuses the whole Done as `stale`, and nothing is
      written. So an old Keep can't land on new bytes even if a page skipped the reload filter.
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
  outside review is immediate: one revisioned write (D14), then a toast "Left out of this meeting —
  the file stays in its folder. **Undo**" (another write). **Inside review mode the viewer edits the
  draft** (A2) like the grid buttons, and nothing is written.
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
  - A status line: "*N* pictures in this folder · newest …", "Folder not found — …",
    "Folder can't be read — …" or the off text.
  - **A changed folder** applies to scans from then on. Items already matched keep their path and
    their own recorded folder, and are re-checked file by file (D15). The change never removes an
    item by itself.
  - With the setting off, no scan runs and the tab is hidden for meetings without
    `screenshots.json`. Existing lists stay.
- **D11 · Export (023): a "Screenshots" part.** Kept pictures are copied into `screenshots/`:
  - named `mm-ss.<ext>` by meeting time, `before.<ext>` / `after.<ext>` for the margins, with
    `(2)` on collision;
  - `transcript.md` gets `![](screenshots/09-45.png)` at each one's inline position;
  - the part is disabled with "No screenshots kept" when there are none.

  This adds a row to the existing 023 dialog in the style of its Audio row. It isn't drawn in the
  027 mock.

### Ownership, identity and integrity (concurrency-safe by construction)

- **D13 · One arbiter decides who owns a picture.**
  - **Arbiter:** `owner(t, candidates) -> Option<(meeting, Placement)>` is the only place meetings
    are compared. It runs inside every scan of every meeting, on the full candidate set read under
    that meeting's lock.
  - **Candidates:**
    - every finished, non-imported meeting (with its D4 window);
    - plus the one meeting **recording now** (D17), whose window is "from its start on", with its
      own 1-min before-margin. Its pauses so far count. An open pause covers everything after its
      `from`, so nobody gets those pictures yet.
    - Other meetings' `meta.json` are read without their locks. Meta writes are whole-file atomic
      replaces, so a read sees one consistent version.
    - Unfinished meetings that aren't recording (a crash) are not candidates.
  - **Claims for `t`:**
    - **core:** inside a meeting's window, at or after its start and at or before its end. If `t`
      falls in one of that meeting's pauses, the claim is still a core claim, but it yields no item:
      nobody gets the picture;
    - **margin:** within 1 min before a start or 3 min after an end, at a distance in seconds.
  - **Ranking:** core beats margin. Between margins, the smaller distance wins. Exact ties (also
    two overlapping cores) go to the earlier `started_at`, then the smaller meeting id. So the order
    is total, and exactly one meeting, or nobody, owns each picture.
  - **A meeting's list holds only pictures it owns.** Every scan re-checks ownership of all its
    items, not just new files. An item now owned by another meeting is removed **with its choice**,
    even a reviewed Keep or Leave out. Examples: a later meeting's core covers it, or a nearer margin
    appears. The choice was about a picture of the other call. The other meeting picks it up,
    unreviewed, at its own next scan.
  - **Both opening orders converge.**
    - **A opened first:** A may list a margin picture while B doesn't exist yet. Once B is recording
      or finished, A's next scan drops it, and opening and export both scan first. B's scan adds it.
    - **B scanned first:** A never adds it.
    - Either way, once both have been scanned after B started, the result is the same.
  - **Ownership removals need a complete candidate set.** If any meeting's `meta.json` can't be
    read during the scan, nothing is removed or added for ownership reasons (D15).
  - **Export eligibility** is decided again at export time, under the meeting's lock, right before
    anything is written:
    - **Matching on:** export runs the re-scan (D5). Only a **complete** scan lets the screenshots
      part go ahead.
    - **Matching off:** no folder is read. The arbiter is run again on the saved items, against all
      meetings' records and the recording probe (D17). That needs no folder.
    - **Per picture:** in both cases a picture is exported only if all of these hold:
      - the arbiter gives **this** meeting for its saved time **now**;
      - it's kept (not left out, not held back and fingerprinted, D16);
      - its bytes verify (D16).
    - **Ownership can't be established** (a meeting's record can't be read, or the scan is
      incomplete): **only the screenshots part is skipped.** The export writes everything else
      (transcript, notes, tasks, audio) and copies no screenshot. No `screenshots/` folder is
      written and no image link goes into `transcript.md`. The export result and the dialog's done
      state say why ("Screenshots not exported: can't confirm which belong to this meeting —
      <reason>"), next to the existing "changed since review — not exported" count. The decision is
      still made under the meeting's lock, before the temp folder is created.
    - **A meeting that finished since the last scan** is judged by its final window. A picture the
      arbiter now gives to another meeting, or to **nobody** (it falls in that meeting's final pause,
      say), isn't exported. The next complete scan removes it from the list.
- **D14 · Stable identity, revisions and one writer at a time.**
  - **Identity:** each item gets an `id` (u64) from the list's `next_id` when it's added. Ids are
    **never reused** within a meeting. A file that leaves and comes back gets a new id. URLs,
    commands and the UI address pictures by `(meeting id, item id)`, never by list position. A
    picture's URL also names the fingerprint it's listed with (D16), so a URL from an older view
    never serves bytes that replaced the ones it showed.
  - **Revisions:** every write increments the list's `revision`. Commands that change choices
    (a choice outside review, Undo, Put back, Done) carry the revision the UI last loaded.
    - A different current revision → **`stale`**, and nothing is written.
    - An id that isn't in the list → **`no such picture`**, and nothing is written.
    - So an old viewer can't act on a neighbour, and a stale command can't overwrite newer state.
  - **Serialization:** every read-modify-write of `screenshots.json` holds an exclusive advisory
    lock (`flock`) on `<meeting>/screenshots.lock` from before the read until after the rename. That
    covers scan + merge (folder read included), a choice, and Done. The lock is shared by every
    process (app and CLI). Waiting is bounded (10 s, then an error with nothing written).
  - **Atomic replace:** the new list goes to a **unique** temp file in the meeting folder (pid and a
    random suffix), is fsynced, then renamed over `screenshots.json`. A reader without the lock sees
    the old or the new file, never a partial one.
- **D15 · An incomplete scan changes nothing; deletion must be confirmed.**
  - **Complete scan:** the folder is a readable directory, every entry was listed and stat'd without
    error, and every candidate meeting was read (D13). Anything else is **incomplete**: the list is
    left exactly as it is (no additions, removals or ownership changes), and the status says why
    ("Folder can't be read", "Folder not found").
  - **Confirmed gone:** an item (and its choice) is removed only when all three hold:
    1. `stat` on the item's own path says *not found*;
    2. its parent directory can be listed;
    3. that directory is **the same directory the item was matched in**. The item records its
       folder's identity, `folder_id = {dev, ino}` (device and inode), when it's added, and the
       parent's current `{dev, ino}` must equal it.

    Anything else keeps the item. That covers unmounted, permission-denied or erroring paths. It
    also covers **a mount point whose volume is unavailable**: the empty directory underneath can be
    listed, but it's another inode on another device, so absence there isn't deletion.
  - **Items without `folder_id`** (lists from before this rule) get it recorded the first time
    their file is found present, which proves the directory is the real one. Until then their
    absence is never taken as deletion.
  - **Items from a previous folder** are re-checked one by one by their own path, with the same
    rules and D16. A folder change never removes anything by itself.
- **D16 · A Keep authorizes the reviewed file only.**
  - **Fingerprint:** each item records a fingerprint `{size, mtime_ns, sha256}` of the file's bytes
    when it's added, and its own **`folder`** (the canonical directory it was matched in).
  - **Changed content:** each scan compares size and mtime, and re-hashes when they differ. A
    different hash means the file was replaced. The item takes the new fingerprint, **its choice is
    cleared**, `added_at = now` and `replaced_at = now`. So it's back in review and the banner
    returns. Unlike a brand-new picture (A2), a **replaced picture is held back until it's chosen
    again**. The review grid and its viewer show it, with "Changed since your review". It doesn't
    appear in the transcript, the replay panel, the ticks or an export. A Keep or Leave out, or Done,
    clears `replaced_at`.
  - **Serving and export verify the bytes.** They open the path and refuse it when:
    - its canonical path's parent isn't the item's recorded folder (a symlink or `..` escaping it);
    - it isn't a regular file;
    - it's larger than 32 MB.

    Otherwise they **read the bytes once**, hash them, and compare with the recorded sha256. A
    mismatch gives a 404, or for export "changed since review — not exported" with that picture
    skipped. **The verified bytes are the ones sent or written**, with no second read, so a swap
    between check and use can't slip through.
  - **The scan** skips candidates that are symlinks resolving outside the folder.
- **D17 · "Recording now" is a held lock, not a flag in `meta.json`.**
  - **The lock:** the recording session takes an exclusive `flock` on `<meeting>/recording.lock`
    when it creates the meeting. It holds the lock until it has written `ended_at` and `finished`,
    and only then releases it. The kernel releases it if the process dies.
  - **The probe:** "is meeting M recording now?" means M is unfinished and a non-blocking lock
    attempt on its `recording.lock` fails. A missing file means no.
  - **Results:** a crashed or stopped recording can never claim later pictures. The probe gives the
    same answer to the app and the CLI. Between the stop write and the release, the meeting already
    counts as finished, so the probe isn't needed.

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
  - `meeting_time(meta, t) -> Option<Placement { at_s, place: Before|During|After }>`: D2–D4,
    including the legacy open-pause rule. Returns `None` in a pause or outside the window.
  - `owner(t, candidates) -> Option<(MeetingId, Placement)>`: D13. It's pure, with a total order.
  - `scan(dir, meta, candidates) -> Scan { complete: bool, items }`. It keeps a file only if
    `owner` is `meta`.
  - `merge(existing, scan, check) -> Merged`. It applies D13, D15 and D16, and is pure given the
    `check` results for each existing item's path (`Present(fingerprint) | Gone | Unknown`).
  - `review_pending(list) -> usize`: items without a choice that were never reviewed, i.e. all of
    them when `reviewed_at` is unset, otherwise those added after it.
  - `apply_review(list, revision, drafts: [(id, sha256, choice)], now) ->
    Result<(), Stale|NoSuchPicture>`: D7 A2 in one step, under the write lock. An entry whose
    sha256 isn't the item's current fingerprint (empty for a row never fingerprinted) refuses the
    whole draft as `Stale`.
  - `set_choice(list, revision, id, choice)`: the same errors.
  - `kept(list)`: items not left out, **not held back** (D16: `choice` unset with `replaced_at`
    set) **and fingerprinted** (a row with `fingerprint: null` has no bytes a choice covers yet,
    whatever its choice). A brand-new unreviewed picture counts as kept (A2); a replaced one
    doesn't. The transcript, the replay panel, the ticks and export all use this one predicate (the UI's
    `kept()` mirrors it). Only the review grid and its viewer list held-back items.
  - `read_verified(item) -> Result<Vec<u8>, Refused>`: D16, used by both media and export.
- **`screenshots.json`** (meeting folder):

  ```json
  { "version": 2, "revision": 7, "next_id": 4, "folder": "~/Pictures/Screenshots",
    "reviewed_at": null,
    "items": [ { "id": 3, "path": "~/Pictures/Screenshots/Screenshot From 2026-12-10 14-09-45.png",
                 "folder": "~/Pictures/Screenshots",
                 "fingerprint": { "size": 148213, "mtime_ns": 1797000000000000000,
                                  "sha256": "9f…" },
                 "taken_at": "2026-12-10T14:09:45-03:00", "source": "name",
                 "at_s": 585.0, "place": "during", "added_at": "2026-12-10T14:32:10-03:00",
                 "choice": null, "suggestion": null } ] }
  ```

  (An invented example.)
  - `choice`: `null` | `"keep"` | `"leave_out"`.
  - `suggestion` (phase 2): `{ "keep": bool, "reason": str, "model": str, "at": str }`.
  - Paths are stored with `~` collapsed (as `config.rs` does for the export folder).
  - No image data and no thumbnails. The only content-derived field is the sha256 (D16).
  - A version-1 file (from a pre-release build) is upgraded on its first locked write: ids are
    assigned in list order and the fingerprints computed. A v1 choice was never tied to bytes, so
    at the **first fingerprint**:
    - **Leave out** stays. It authorizes nothing.
    - **Keep**, or no choice: the choice is cleared and `replaced_at` is set, so the row is **held
      back** until it's chosen again on the bytes just fingerprinted.
    - **A file that can't be fingerprinted yet** keeps its row with `fingerprint: null` and its v1
      choice. It's never served, exported or counted as kept. When a later scan fingerprints it,
      the rules above apply then.
- **`model.rs`**: `MeetingMeta.ended_at: Option<String>`.
- **`session.rs`** (D4, D17):
  - `Command::Stop { at }`, `Pause { at }` and `Resume { at }` carry the press time;
  - takes `recording.lock` at creation and releases it after the stop write;
  - runs the stop scan with the setting read then (D5).

  The session gets a config **provider** (a closure that reads the live config: the app's
  `RwLock`, or the config file for the CLI), not a copy.
- **`store.rs`**:
  - `screenshots(id) -> Option<ShotList>` (an unlocked read: always a whole file);
  - `update_screenshots(id, f)`: the `flock` read-modify-write with a unique temp file (D14);
  - `recording_now(id) -> bool`, the D17 probe.

  `flock` comes from `libc`, already a dependency.
- **`config.rs`**: `[screenshots] enabled = true`, `dir = "~/Pictures/Screenshots"`, written with
  `toml_edit` like `[audio]`. Phase 2 adds `suggest = false`.
- **`media.rs`**: `/<token>/<meeting>/shot/<item id>/<sha256>` serves the item with that id
  through `read_verified` (D16), only while `<sha256>` is its listed fingerprint, with
  `Content-Type` from the extension (`image/png|jpeg|webp`). Unknown ids, another sha256 (an
  older URL after a replacement), a row never fingerprinted and refused files give a 404.
  Leave-out items are served too (the review grid and Put back
  need them); the UI decides what to show.
- **`export.rs`** (023): the `screenshots` part (D11). It re-scans first (D5) and copies the
  verified bytes. A refused picture is skipped and reported. `PartsAvailability` gets
  `screenshots_kept`. Image links go into `transcript_md`.
- **CLI**: `fofoca-cli screenshots <id> [--rescan] [--json]` prints counts, times, sources and
  choices (no paths unless `--json`). `fofoca-cli export … --parts …,screenshots`.

### Tauri (`app/src-tauri`)

- `meeting_screenshots(id) -> ShotView { revision, items: [{ id, url, sha256, taken_at, at_s,
  place, source, choice, suggestion, replaced }], reviewed: bool, pending: usize, scan: "complete" |
  "incomplete" | "off" }`.
  - `replaced` is true while the item is held back (D16). The UI hides it everywhere but the review
    grid and its viewer, which label it "Changed since your review".
  - `url` names the listed bytes (it ends in their sha256), so an older view can't load replacement
    bytes. `sha256` is the same value, for the draft (D7).
  - A row never fingerprinted (`fingerprint: null`) has `sha256: ""` and a URL that serves
    nothing. It's never kept, so the UI shows it only in the review grid. Without a choice it
    counts in `pending` like any other unreviewed picture.
  - It re-scans and merges first (D5), only when the setting (read now) is on and the meeting isn't
    recording.
  - Errors are typed: `stale` and `no_such_picture` (D14).
- `set_screenshot_choice(id, item, choice: Option<"keep"|"leave_out">, revision) -> ShotView`:
  outside review, Undo and Put back.
- `apply_screenshot_review(id, revision, drafts: [{ item, sha256, choice }]) -> ShotView`: Done.
  A draft entry whose sha256 isn't the item's current one refuses the whole Done as `stale` (D7).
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
  - `reviewSummary(items, draft, hasSuggestions)`;
  - the draft helpers: `draftChoose`, `draftKeepAll`, `draftAfterReload` (keep an entry only
    while its id is still listed **with the same sha256**; the rest are dropped and counted), and
    `effectiveAfterDone(items, draft)`;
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
  - merge keeps choices, drops confirmed-gone files and flags new ones;
  - `apply_review` with and without suggestions, a stale revision and an unknown id;
  - **D13:** `owner` for core vs margin, nearer margin, ties and pauses. Both opening orders (A
    then B; B then A; A while B records) give the same final lists. A reviewed margin item moves to
    a later core owner;
  - **D4:** a press time carried through a delayed worker; a stop during a pause; the legacy
    open-pause rule;
  - **D14:** ids never reused after a file leaves and returns. Two writers (threads with separate
    store handles, and a second process) interleave choices and re-scans with no update lost.
    A stale revision is rejected;
  - **D15:** an unreadable folder, a missing folder, a changed folder and an unreadable `meta.json`
    each leave the list unchanged. A confirmed deletion drops its item;
  - **D16:** a replaced file goes back to review. A symlink escaping the folder is refused.
    Media and export refuse changed bytes;
  - **D17:** a held lock makes a meeting a candidate; a released one (crash) doesn't;
  - media serves listed shots by id and current sha256 only (an unknown or another meeting's id,
    or an older URL after a replacement, gives 404);
  - an export with screenshots (names, collisions, md links).
- **UI tests:** `screenshots.test.ts` for placement, `currentAt`, ticks, the review summary and
  the draft (nothing hidden before Done; the draft kept across a reload for ids still present
  with the same sha256, a replaced picture's entry dropped beside an unchanged sibling's).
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
- **Deleted or moved screenshots vanish from the meeting** at the next re-scan once the deletion is
  confirmed (D15), since files are referenced, not copied. A per-meeting "keep copies" option is
  open.
- **A folder deleted and recreated** under the same path is another directory (D15). Its old items
  are never confirmed gone. They stay listed, unserved because their bytes can't be read, until
  the user leaves them out by hand.
- **A meeting that never stopped cleanly** (crash) matches no screenshots: its end is unknown, and
  it holds no recording lock (D17).
- **A meeting that stops during an export's metadata walk** can lose one edge picture to its
  neighbour. If the walk reads meeting B as unfinished, then B saves its end and releases its
  recording lock before the probe, B looks crashed (D17) and is left out of the candidates. A
  picture in another meeting's margin that B would win can then be exported with that meeting.
  It takes a Stop inside a window of milliseconds, with a picture in both meetings' windows.
  Re-reading an unfinished record after a free probe would close it.
- **A CLI export reads the config file again while it waits for the meeting's lock** (D5). If the
  file is deleted in that wait, it's recreated with the defaults, so matching is on with the
  default folder, and pictures from that folder can be copied. If matching was off when the export
  started and is turned on during the wait, the read under the lock is skipped: the saved pictures
  are exported without a re-scan. The app is not affected: it reads the live setting. Reading the existing file
  without creating it, a failed read counting as off, would close it.
- **A review draft** lives only while the meeting page is open (D7). Leaving the page discards it.
- **Imports (012) aren't matched.** A manual "Find screenshots from <date, time>" is open.
- **Timezone changes** (travel) between meeting and screenshot: name times are off by the
  difference. The PNG creation time is right but comes second.
- **Other screenshot tools** fall back to the creation time or file dates. Only the GNOME and KDE
  name patterns are parsed.
- **No live matching** during the recording. A counter on the Live screen could poll later.
- **Advisory locks** protect fo-foca's own processes only (D14, D17). Another program editing
  `screenshots.json` by hand isn't coordinated. That's covered by the revision and full-file
  replace, not by the lock.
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
- **D13, one arbiter (second review round):** `owner(t, candidates)` replaced the pairwise
  "claimed elsewhere" check and the interim 12-hour heuristic for unfinished meetings. Ties go to
  the earlier start, then the smaller id. Every scan re-checks ownership of all its items. An
  item now owned by another meeting leaves **with its choice**, even a reviewed Keep: the
  first-round rule "never drop a chosen item" was replaced, as the spec now says.
- **D4:** Stop, Pause and Resume read the clock in `Session::stop/pause/resume`, which the Tauri
  command, the tray and the CLI call directly when pressed, before the command is queued.
  `session::close_meeting` writes `ended_at` and closes a pause still open at Stop.
- **D17:** the recording lock is taken in `Store::create_recording` before `meta.json` exists,
  and dropped by the session right after the stop write. Its probe takes a **shared** lock for an
  instant, so two probes never block each other.
- **D14:** the lock wait is a blocking `flock` on a helper thread, bounded by a channel timeout.
  The first version polled with try-lock and sleep. Under load a writer thread starved past the
  10 s bound, and the two-writer test caught it. An abandoned wait takes the lock for an instant
  and releases it. A v1 list from a pre-release build gets ids in list order on read, persisted
  by the next write. Temp files come from `tempfile` (unique names), are fsynced, then renamed.
- **D15:** `Store::list_strict` fails on any unreadable `meta.json` (`list` skips them). The scan
  status reaches the UI as `ShotView.scan`, and the Screenshots tab says when the list wasn't
  updated.
- **D16:** the scan reuses a known fingerprint while size and mtime are unchanged, and re-hashes
  otherwise. Export re-scans first, so a picture replaced **before** the export is already back in
  review. It's **held back** (`replaced_at`, `held_back()`): `kept()` in the core and the UI leaves
  it out of the transcript, the replay panel, the ticks and the export until a new Keep or Leave
  out, or Done. The review grid shows it with "Changed since your review". (The first build of this
  round exported it as an ordinary unreviewed picture. Caught in self-review and fixed, with the
  spec, in its own commit.) "Changed since review — not exported" (`skipped_screenshots`, shown in
  the export dialog) covers bytes that change between that re-scan and the copy. Items without a
  fingerprint (pre-release lists) are neither served nor exported until a scan fingerprints them.
- **D5 / D6:** no `screenshots.json` is written for a meeting where nothing ever matched, and the
  file isn't rewritten when a re-scan changes nothing.
- **D10:** the default folder is `<XDG pictures dir>/Screenshots`, which is `~/Pictures/Screenshots`
  on an English system.
- **D11:** the export part starts **unticked**, like Audio, so copies are made only when asked.
  The links in `transcript.md` are written only when the pictures go along. A name with a space
  (`09-45 (2).png`) uses the `![](<…>)` form. Pictures are stored uncompressed in the zip.
- **Tauri:** `ShotView` also carries `enabled` (the UI needs it to hide the tab when the setting
  is off). `pick_folder(start, title)` takes a window title and expands `~` in `start`.
- **UI:** the review draft lives in the meeting page (`MeetingView`), keyed by item id. In review
  mode the viewer edits the draft. Outside review, "Not part of this call" is immediate with Undo,
  which restores the previous choice (possibly "not chosen"); the toast appears only when the write
  succeeded. `set_screenshot_choice(id, item, choice, revision)` and
  `apply_screenshot_review(id, revision, drafts)` replaced the per-index commands and
  `keep_all`/`finish`. The tab's note links to Settings → Storage (`Settings` takes an `initialTab`).
  Browser-preview routes: `#review`, `#shots` (a reviewed meeting), `#viewer`, `#replay` and
  `#storage` (the mock's `#settings`).
- **CLI:** `screenshots <id> --rescan` scans even when the setting is off.
- **Third review round:**
  - **D5:** a scan reads the setting again under the list lock, right before listing the folder
    (`refresh_live`). A scan that waited for the lock while matching was turned off reads
    nothing. The CLI's stop scan treats an unreadable config file as off.
  - **D13:** a listed file whose size or mtime changed since its fingerprint is owned by the time
    it holds now, not the saved one. A replacement with another time moves to that meeting
    instead of staying in both. An untouched file keeps its saved time.
  - **D16:** media URLs are `/<token>/<meeting>/shot/<id>/<sha256>`. A superseded version is
    refused, and a re-listed picture gets a new URL, so the grid reloads it.
  - **v1 lists:** an item never fingerprinted keeps a Leave out at its first fingerprint. Anything
    else is held back until chosen again: the bytes the choice was made on are unknown.
- **Fourth review round** (one commit per finding; spec text cherry-picked from #51 first):
  - **#52 S9, header read errors** ("A header read error keeps a listed picture and its choice"):
    `taken_at_checked` / `png_creation_time_checked` keep an I/O error apart from "no time" (a
    truncated or non-PNG file is still "no time"). Re-timing a rewritten listed file keeps its
    saved time on an error. The scan **skips** a candidate whose time or bytes can't be read right
    now, per file: it no longer abandons the whole scan, and no longer dates the file by its mtime.
    A listed picture whose file is briefly unreadable keeps its row and its Leave out, v1 rows
    included.
  - **#52 S2, export reads the live setting** ("Export reads the screenshot setting when it
    re-scans"): `export::run` takes a settings source. The app passes its live config. The CLI
    re-reads the config file, and an unreadable file counts as off. The setting is read up front
    and again under the lock, which decides. `fofoca-cli screenshots --rescan` is unchanged.
  - **#51 S1, export eligibility** ("Export copies only pictures this meeting owns now"):
    `export_eligible` decides under the meeting's lock before anything is written.
    - With matching on, the re-scan must be complete. With it off, no folder is read.
    - Either way the arbiter runs again on each kept picture's saved time, against all meetings'
      records and the recording probe. A picture whose time can't be parsed isn't eligible.
    - If ownership can't be established, the export first stopped with "can't confirm which
      screenshots belong to this meeting: …". **Changed by the user's decision afterwards** ("Skip
      only the screenshots when export can't establish ownership"): `export_eligible` returns
      `Eligible::Unconfirmed(why)`. The export then writes every other part, copies and links no
      screenshot, and reports `screenshots_unconfirmed` in the result, the Tauri event, the dialog
      ("Screenshots not exported: …") and the CLI. With only Screenshots ticked it fails with the
      reason and writes nothing. A busy lock or a write error still fails the whole export.
      Regression test: `export_copies_only_pictures_this_meeting_owns_now`, case (a).
    - **S5 (recreated folder counts as a different directory)** was accepted by the user as it is;
      it stays a Known Gap.
    - The re-scan body moved into `rescan_locked`, shared with `refresh_live`.
  - **#51 S5, folder identity** ("Absence is a deletion only in the directory a picture was
    matched in"): items record `folder_id` (`dev`, `ino`) when added. `file_state(item)` confirms
    a deletion only in that same directory, so an empty mount point isn't one. Older rows learn
    the identity when their file is next seen (inside the locked re-scan).
  - **#51 S6, kept needs a fingerprint** ("A row never fingerprinted is never shown as kept"):
    `kept()` in the core and the UI also excludes rows with no fingerprint. `ShotItemView` carries
    `sha256` (empty when none). The hold-back (`replaced`) and the v1 rules were already in.
  - **#51 S7, draft tied to bytes** ("A review draft edit is tied to the bytes it was made on"):
    - draft entries are `{ choice, sha256 }`;
    - `draftAfterReload` keeps an edit only for a picture listed with the same sha256, and counts
      the dropped ones;
    - the page shows "The list changed. *N* of your choices were for pictures that changed or left
      and were cleared — check them and press Done again.";
    - `apply_review` refuses a Done as `stale` when an entry's sha256 isn't the picture's current
      one, with nothing written.
  - **#51 S8, discard on leaving** (no code change): `App.svelte` mounts `MeetingView` only while
    the meeting screen is shown, and the draft is that component's state. Leaving for Settings, by
    the nav or the tab's link, unmounts it and the draft goes. Switching tabs keeps it.
  - **Test robustness** ("The two-writer tests retry a busy lock like a stale revision"): at load
    average above 20, with slow fsyncs, a queued writer in the four-thread test could pass the
    10 s lock bound. A busy refusal writes nothing, so the test helper now retries it like a stale
    one. The claim checked is unchanged.

### What was measured and checked

- `cargo test -p fofoca-core`: 129 passed, 4 ignored (3 need real models; the 4th is the second
  writer process, which its test runs itself). `npm test`: 36 passed. Clippy and `svelte-check`
  have no warnings. The second review round added tests for:
  - the press time through a late worker, a stop during a pause, and the legacy open pause;
  - the setting read at each folder read;
  - a held vs a dropped recording lock;
  - stable ids and the v1 upgrade, and refusals that write nothing;
  - **four writer threads and a second writer process** with no lost update (the final revision
    equals the number of writes), and no leftover temp files;
  - the arbiter's ranking, and **A first, B first, A while B records** ending with the same lists;
  - missing and unreadable folders, an unreadable `meta.json`, confirmed deletion and folder
    changes;
  - replaced bytes, links escaping the folder, and media and export refusing changed bytes;
  - the UI draft;
  - (third round) the setting turned off while a scan waits for the lock, a replacement whose time
    falls in another meeting, a v1 Leave out surviving its first fingerprint, and old URLs refused
    after a re-listing. The lock test no longer probes during an abandoned waiter's instant: it
    failed once in about ten runs;
  - (fourth round) `an_unreadable_header_keeps_the_row_and_its_leave_out` (the reviewer's case,
    fingerprinted and v1; skipped as root), `png_header_errors_are_not_missing_times`,
    `export_reads_the_live_screenshot_setting`, `export_copies_only_pictures_this_meeting_owns_now`
    (an unreadable record stops the export before writing; a later meeting's core and its pause;
    the normal case), `absence_is_deletion_only_in_the_same_directory` (an empty directory at the
    same path, a real deletion, a row without `folder_id`), `kept_needs_a_choice_that_covers_known_bytes`,
    `a_draft_edit_on_replaced_bytes_refuses_done`, and the npm tests for a never-fingerprinted row
    and a reload clearing a replaced picture's edit.

  All fixtures are invented: PNGs written byte by byte in temp folders, and generated SVG pictures
  in the fake backend.
- **Browser preview only** (fake backend, headless Chromium): each route was rendered and compared
  with the mock. That found three cosmetic issues (a missing space, a wrapping export row, a
  lowercased "PM"), all fixed. In the second round (headless Firefox): a Leave out in review kept
  all five inline pictures until Done, the draft survived a tab switch, and four were left after
  Done.

### Not verified yet

- Nothing has run in the **desktop app**. Not checked: image serving through the CSP in
  WebKitGTK, the native folder picker, the stop scan inside a real session, and scan time on a
  real folder.
- The spec's **live check** on the reference laptop (record, take screenshots before, during,
  while paused and after, then review, replay and export) has not been done. No real screenshots
  or meetings were used.
- `fofoca-cli screenshots` was not run (it would read the real config).
- Viewer keys, Undo and the stale-Done path are covered by the logic's unit tests, the fake and
  reading the code. Only the review draft was driven in a browser.
- Locks on network filesystems: `flock` over NFS or SMB may not exclude other machines. A
  meetings folder shared between computers isn't supported.
- Fourth round, not checked in a browser: the reload notice after a stale Done, and leaving the
  meeting with a draft (verified by reading `App.svelte` and `MeetingView.svelte`). A real
  unmounted volume (the test uses a directory renamed away). `chmod`-based tests are skipped as
  root.

### Deferred

- Localized screenshot folder names (GNOME translates "Screenshots"): the user picks the folder
  once.
- A kept picture deleted between opening the export dialog and pressing Export fails the export,
  as audio does. It could be skipped instead.
- Auto-triage (D12, phase 2), after the bake-off.

### Concurrency

Why each change can't race or leave a partial state:
- **One writer at a time:** every read-modify-write of `screenshots.json` (scan + merge with the
  folder read inside, a choice, Done) runs under an exclusive `flock` on `screenshots.lock`. That
  lock is shared by the app, the CLI, and any two handles in one process. Writes go to a unique
  fsynced temp file renamed over the old one, so readers without the lock see a whole old or new
  file.
- **Stale UI state can't write:** the revision is checked under that lock, ids are never reused,
  and a refusal writes nothing.
- **Recording is a held lock:** the kernel drops it when the process dies, so a crash can't leave
  a "recording" claim behind. The lock is taken before `meta.json` exists and released after
  `finished` is written, so there's no window in which an unfinished meeting looks abandoned.
- **Ownership doesn't depend on order:** it's a pure total order over the candidates. Scans
  differ only in when they see a meeting, and every later scan converges, with opening and export
  scanning first.
- **Verified bytes:** media and export read the bytes once, hash them, and send or write those
  same bytes, so a swap between check and use is caught.
- **Times are taken when pressed:** the worker only writes values it was handed.
- **Export decides under the lock (fourth round):** eligibility is computed inside the same locked
  read-modify-write as a re-scan, so no writer can change the list or the setting between the
  decision and the snapshot the export copies from. The copy then sends only verified bytes.
- **Draft edits name their bytes:** the sha256 check runs under the lock with the revision check,
  so a Done can't apply an edit to bytes it wasn't made on, whatever ran in between.
- **Deletion needs the same directory:** `folder_id` is compared at the moment of the check. A
  volume coming back later finds its rows untouched.

### Change division

There's no `CONTRIBUTING.md`; this follows AGENTS.md. The renames are their own commits
(todo→doing, doing→done). The enabling refactor (`pick_export_folder` → `pick_folder`) comes
first. Then one logical change per commit, each checked and pushed: `ended_at`, matching, the stop
scan, media serving, export, CLI, Tauri commands, UI logic, UI. The two eval fixes have their own
`spec-027` commits. One divergence: the last UI commit also carries the two-line `~` expansion in
`pick_folder`. The second review round added one commit per finding, after cherry-picking the spec
changes from #51:
- press times;
- the live setting;
- the recording lock;
- locked, revisioned lists;
- the lock wait;
- the arbiter;
- incomplete scans;
- a test-folder fix;
- fingerprints;
- the review draft.

The third round added one commit per finding (the live setting under the lock, v1 exclusions,
replaced-picture ownership, versioned URLs), one for the flaky lock test, and this note. The fourth
round added one commit per finding (#52 S9, S2; #51 S1, S5, S6, S7), one test-only commit for the
two-writer test under load, and this note. #51 S8 needed no code change. The fifth round changed
no code. It brought the spec text on versioned image URLs, the fingerprint in `kept` and the
draft reload in line with the build (#51 S6, S7). It recorded two races as Known Gaps, by the
user's decision (#52 S2; #52 S10 with #51 S1), and fixed the mock's `#settings` route (#51 S8).
These were cherry-picked from #51, and this note was added.

No version bump: versions change in their own release PR.
