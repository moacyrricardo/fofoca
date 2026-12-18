Status: done
Branch: moacyrricardo/spec-014-replay

# 014 — Replay: listen to a meeting with the transcript following along

> **Design reference:** [`014-assets/replay-mock.html`](014-assets/replay-mock.html) — clickable mock
> of the meeting page's Transcript tab (audio simulated; toggle "ⓘ annotations" for what's invented).

## Context

The transcript, speakers (003) and checked notes (005) all point at moments in the call, but there
is no way to *hear* those moments. Checking a doubtful line ("did she really say 87.500?"), or
catching tone the text loses, means opening `mic.wav` / `system.wav` in another player and seeking
by hand. The notes' time chips already jump to the transcript line; they should be able to play it.

Bounds from earlier specs: audio may be deleted by the retention policy (011), so replay must
degrade cleanly; paused stretches (010) are not in the files, so the audio timeline equals the
transcript timeline; imports (012) have only a call track.

## Decision

- **Player bar** pinned at the top of the Transcript tab: play/pause, **↺ 10 s** (hear it again),
  current time / duration, speed (1× → 1.25× → 1.5× → 2×), **mute You** and **mute Call**, and
  **Follow** (auto-scroll to the playing line, on by default).
- **The bar is a speaker lane** (who spoke when, in the transcript's speaker colours, with a tick
  per pause) and it is the seek control: click or drag anywhere; hover shows the time. No waveform.
- **Following along**: the playing line is shaded, the playing word is boxed, words already said
  brighten. Word timing comes from the stored words (interpolated live; precise when a later pass
  writes them).
- **Click a line** to play from its start. Keyboard: Space play/pause, ←/→ 5 s.
- **Muting** a track drops it from what you hear and dims its lines (call voices = Call track).
  Imports have no mic track, so the You toggle is hidden there.
- If you scroll away while Follow is on, auto-scroll pauses and **"Back to playing line"** appears.
- **Time chips** in Summary and Tasks play from that moment (switching to the Transcript tab).
- Switching tabs while playing keeps a **mini player** (play/pause, progress, current line, "go to
  transcript") at the bottom of the meeting page. Leaving the meeting page stops playback.
- **No audio** (deleted by 011, or never recorded): the bar is replaced by one line — "The audio of
  this meeting was deleted on … — the transcript stays, replay isn't available." Time chips keep
  jumping to the line without playing.

## Implementation

- **Serving audio** — Tauri's asset protocol (`tauri` feature `protocol-asset`), scope granted at
  startup to the meetings folder only (`app.asset_protocol_scope().allow_directory(meetings_dir,
  true)`, since `meetings_dir` is configurable). The webview loads
  `convertFileSrc(<meeting dir>/mic.wav)`; the protocol serves HTTP `Range`, so long files stream
  instead of loading into memory. New command `audio_tracks(id) -> { mic: Option<path>, call:
  Option<path> }` (only files that exist), so the UI never builds paths itself.
- **Two `<audio>` elements, one clock** — `mic` and `call` play together; the call element is the
  master. Every 250 ms, if `|mic.currentTime − call.currentTime| > 0.15 s`, set
  `mic.currentTime` to the master's, but never while either element is seeking or buffering
  (`seeking`, `readyState < 3`: its `currentTime` is stale) and at most once per 3 s (a user seek
  counts). The first rule (0.08 s, no cooldown) could seek in a loop under load. Speed =
  `playbackRate` on both; seek sets both.
- **Off the desktop's media controls** — the elements are `muted` and heard through Web Audio:
  one `AudioContext`, each element through `createMediaElementSource` → a `GainNode` per track →
  the destination. Mute = that track's gain at 0. `resume()` on play, `suspend()` on pause,
  `close()` on unload. Play waits on `resume()` and then the elements' `play()`, so each play
  is a numbered request (`lib/playback.ts`). Pause, unload and any later play invalidate older
  ones. A request plays only the context and tracks captured when it began, and it re-checks
  ownership after each await and on failure. One overtaken while waiting does nothing: it doesn't
  start another meeting's track, set the player playing or show its error. Why: WebKitGTK publishes every audible `<audio>` element as its own MPRIS
  player (`org.mpris.MediaPlayer2.<app id>.Sandboxed.instance-<n>`, one D-Bus connection each)
  and moves "now playing" between them as playback changes. Two freezes of the GNOME desktop
  (gnome-shell's main thread at 100%, cleared only by reloading the shell's extensions) came
  right after fo-foca's two players registered and re-registered second by second, while a
  meeting was played and its transcript scrolled. fo-foca has its own player bar, so it
  registers nothing.
  - Measured on WebKitGTK 2.52, in a sealed harness: a private D-Bus session, a Broadway display,
    no audio server, polling `busctl --user list`.
    - The built UI's real player (`#replay`: play, mute, pause/resume, skip): 0 of 99 polls had
      an MPRIS name. The previous player: 77 of 96.
    - Plain elements: the name appears at play and stays through follower seeks. A pause/resume
      flips it between the two elements' names.
    - Unmuted elements routed through Web Audio still register after a pause/resume. Muted ones
      never do, and an `AnalyserNode` shows their sound at full level.
    - The `MediaSession` web feature off (WebKitSettings feature API) and an untitled page did
      not stop the registration.
  - The media server is another origin, so the elements are `crossOrigin = "anonymous"` and audio
    responses carry `Access-Control-Allow-Origin` for the app's page origins only
    (`tauri://localhost`, dev `http://localhost:1420`; wry's scheme sends that origin, measured).
    Without it the elements fail with a CORS error. No preflight was seen: `Range` GETs only.
  - Streaming is kept: no decoding into buffers (that would cost ~460 MB of RAM per hour of
    meeting).
- **State** in `app/src/lib/player.svelte.ts` (meeting id, time, playing, rate, muted, follow) so
  the Transcript tab, the mini player and time chips share one player. `Player.svelte` (bar + lane),
  `MiniPlayer.svelte`; `MeetingView.svelte` renders words as spans (`data-start`/`data-end`) and
  marks `now`/`said` from the player time on `timeupdate` + `requestAnimationFrame` while playing.
- **Speaker lane** drawn from segments (start/end/speaker colour via `speakerColor`) and
  `meta.pauses[].at_s` ticks; pointer events with capture for dragging.
- **Follow**: `scrollIntoView({block: "center"})` on line change unless the user scrolled the
  container since the last programmatic scroll (wheel/touch/keyboard scroll sets a flag; "Back to
  playing line" clears it).
- **Fake backend**: `audio_tracks` returns a short generated WAV (data URL) so the browser preview
  plays real sound.
- **Tests**: the sync/drift rule, current line/word lookup (binary search over segment starts) and
  lane geometry as pure TS functions; Rust: `audio_tracks` returns only existing files and refuses
  ids outside the store. Manual: a real recording, both tracks, mute each, 2×, seek by drag, a
  meeting whose audio was deleted, an import.

## Known Gaps

- No waveform; no per-speaker mute (only You / Call tracks exist as audio).
- Playing while recording another meeting isn't blocked (it only uses the speakers, not the GPU).
- Word highlight drifts within long lines while word timings are interpolated.
- The Web Audio route (no MPRIS) was measured only in the sealed WebKitGTK 2.52 harness, with the
  built UI on the fake backend and no audio server. Still to check on the reference laptop: the
  packaged app plays a real meeting audibly (CORS from `tauri://localhost` to the media server),
  mute/2×/seek sound right, and `busctl --user list` shows no fo-foca `org.mpris` name while
  playing and scrolling. Why gnome-shell stayed stuck after fo-foca was killed is a shell-side
  question this doesn't answer.

## Implementation Notes

- **Core**: `Store::audio_tracks(id)` (store.rs) returns the `mic.wav` / `system.wav` that exist and
  refuses any id that isn't a plain folder name (letters, digits, `-`, `_`) with a `meta.json`, so
  `..`, absolute paths and folders outside the store are rejected. The Tauri command is a thin
  wrapper. Tauri: `protocol-asset` feature, `assetProtocol.enable` with an empty static scope, the
  meetings folder allowed at startup, and `media-src 'self' asset: http://asset.localhost` in the CSP.
- **UI**: `lib/replay.ts` (pure: `resync`, `nextRate`, `lineAt`, `wordTimes`, `wordAt`,
  `timeAtX`, `laneBlocks`), `lib/player.svelte.ts` (shared state + the two `Audio` elements),
  `Player.svelte`, `MiniPlayer.svelte`, wiring in `MeetingView.svelte`.
- **Tests**: `npm test` in `app/`. The distro's Node 22 is built without TypeScript stripping, so the
  script bundles `*.test.ts` with the esbuild that ships with Vite into `app/.test-build/`
  (gitignored) and runs Node's built-in test runner — no new dependency. Test files are excluded
  from `svelte-check` (no `@types/node`). Rust: `audio_tracks` test (existing files, refused ids).
- **Differences from the spec**:
  - Only the *playing* line is rendered as word spans; the other lines stay plain text, so a word
    change re-renders one line instead of every word in the meeting.
  - "Scrolled away" is detected from wheel, touch and PageUp/PageDown/Home/End; dragging the
    scrollbar doesn't count (see Known Gaps).
  - Space / ← / → are ignored while focus is in a field or on a button (a focused button takes
    Space itself).
  - The fake backend serves generated WAVs as blob URLs (not data URLs): a hum with syllable-like
    bursts where each track speaks, one pitch per voice.
  - No bar for an unfinished meeting (the files are still being written). A finished meeting with
    no audio files that retention didn't delete says "No audio was kept for this meeting".
  - The mini player is fixed to the bottom of the content area; App exposes `--side-w` (sidebar
    width) so it centres without hard-coding it.
- **Verified**: browser preview driven headlessly (Chromium over CDP): play, word highlight, click a
  line to play from it, mute Call dims its 5 lines, Space toggles, mini player on the Summary tab,
  "go to transcript", deleting the audio swaps the bar for the deleted line.
- **Not verified yet**: the real Tauri webview (WebKitGTK) streaming `mic.wav` / `system.wav`
  through the asset protocol, drift between the two tracks over a long call, and an import (call
  track only) — needs `cargo tauri dev` with a real meeting.
- Known gap added: dragging the scrollbar while Follow is on doesn't pause auto-scroll; the next
  line change scrolls back.

### Fix: replay in the AppImage (2026-12-15)

- **Symptom:** replay in the 0.2.0 AppImage logged `GStreamer element appsink not found` and
  `autoaudiosink not found`, though the system had both.
- **Cause:** the AppImage bundled the 10 core `libgst*` libraries but no plugins, and linuxdeploy's
  path rewrite had mangled the plugin directory compiled into the bundled `libgstreamer`
  (`/usr/lib/x86_64-86_64-linux-gnu`). The bundled GStreamer found **no plugins at all**: the
  system's `gst-inspect-1.0` with the bundled library reports no `appsink`. In a WebKitGTK harness
  with the plugin path emptied the same way, both elements are "not found" and the web process
  terminates.
- **Fix:** `bundle.linux.appimage.bundleMediaFramework: true`. linuxdeploy's GStreamer plugin now
  copies the build machine's plugins and `gst-plugin-scanner` into the AppDir, and its hook
  sets `GST_PLUGIN_SYSTEM_PATH_1_0`, `GST_PLUGIN_PATH_1_0` and `GST_PLUGIN_SCANNER_1_0` to them.
  The bundle step needs `patchelf` on the build machine.
- **Size:** 98.3 MiB → 169.0 MiB with base, good, ugly and libav (121 plugins) → 194.6 MiB once
  the build machine also had plugins-bad (274 plugins). The plugin copies every installed plugin,
  with their libraries. A curated `GSTREAMER_PLUGINS_DIR` could shrink it; not done.
- **plugins-bad:** WebKitGTK asks for `fakevideosink` (plugins-bad) on every media element, and
  logs "not found" when it's missing. Its package lists plugins-bad only as *Suggests*.
  - In the harness, two `<audio>` elements played, seeked, changed rate and paused correctly
    without it: about 15 runs on the system stack and 3 on the AppImage's own WebKit and
    GStreamer.
  - It's **recommended**, not required: the `.deb` now *recommends* `gstreamer1.0-plugins-bad`;
    README Install, `docs/` and `fofoca-setup.sh` (a non-fatal check) list it.
  - The AppImage bundles it only if the build machine has it installed. The rebuild of
    2026-12-16 had it: `fakevideosink` (`libgstdebugutilsbad.so`) and `webvttenc`
    (`libgstsubenc.so`) resolve from the bundle with the hook's variables.
- **Not reproduced:** the plain binary's `free(): corrupted unsorted chunks` crash after
  `fakevideosink not found`. No harness run crashed. Whether plugins-bad avoids it is **not
  verified**.
- **Verified:**
  - the bundled GStreamer resolves `appsink`, `autoaudiosink`, `pulsesink`, `pipewiresink`,
    `playbin`, `wavparse` and `audioconvert` with the hook's variables;
  - the harness plays two invented tracks with the AppImage's own WebKit and GStreamer, run from
    `$APPDIR/usr` with the hook's variables;
  - the rebuilt AppImage starts cleanly against a temporary data folder holding one invented
    meeting.
- **Test setup trap:** the first test meeting was marked processed, so with the default
  `keep = "after_processing"` retention deleted its audio on startup and the meeting had nothing
  to play. The relaunch keeps the audio (`keep = "always"` in the temporary config).
- **Verified by ear (2026-12-16):** the user pressed Play in the rebuilt AppImage (plugins-bad
  bundled) on the invented meeting in the temporary data folder. Both tracks played, and seeking
  worked.

