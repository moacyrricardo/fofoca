//! Meeting screenshots (spec 027): the review, viewer and settings commands over
//! `fofoca_core::screenshots`. Pictures are served by the media server; the UI gets their URLs.

use fofoca_core::config::{collapse_home, config_path, default_screenshots_dir, expand, Config, ScreenshotsConfig};
use fofoca_core::screenshots::{self, Choice, Place, ShotList, Source, Suggestion};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::{err, AppState, CmdResult};

#[derive(Serialize)]
pub struct ShotItemView {
    /// Stable within the meeting, never reused (D14): the other commands address pictures by it.
    id: u64,
    url: String,
    taken_at: String,
    at_s: f64,
    place: Place,
    source: Source,
    choice: Option<Choice>,
    /// Phase 2 (D12); always `null` until auto-triage is built.
    suggestion: Option<Suggestion>,
    /// The file was replaced since it was first seen and isn't chosen again yet (D16): shown only
    /// in the review grid.
    replaced: bool,
    /// The sha256 of the bytes it was listed with (also the end of `url`), empty when it was never
    /// fingerprinted: such a row is never shown as kept. Review draft edits carry it (D7).
    sha256: String,
}

#[derive(Serialize)]
pub struct ShotView {
    /// The list's revision: changes carry it back and are refused when it's no longer current.
    revision: u64,
    items: Vec<ShotItemView>,
    /// Done was pressed at least once.
    reviewed: bool,
    /// Pictures waiting for a review: the banner shows when > 0.
    pending: usize,
    /// The setting is on (with it off, the tab hides for meetings with nothing listed).
    enabled: bool,
    /// How the scan behind this view went (D15); an incomplete one changed nothing.
    scan: screenshots::ScanStatus,
}

fn view_of(state: &AppState, id: &str, list: Option<ShotList>, scan: screenshots::ScanStatus) -> ShotView {
    let enabled = state.cfg().screenshots.enabled;
    let Some(list) = list else { return ShotView { revision: 0, items: Vec::new(), reviewed: false, pending: 0, enabled, scan } };
    let pending = screenshots::review_pending(&list);
    let reviewed = list.reviewed_at.is_some();
    let items = list
        .items
        .into_iter()
        .map(|i| {
            let replaced = screenshots::held_back(&i);
            let sha256 = i.fingerprint.as_ref().map(|f| f.sha256.clone()).unwrap_or_default();
            ShotItemView { id: i.id, url: state.media.shot_url(id, &i), taken_at: i.taken_at, at_s: i.at_s, place: i.place, source: i.source, choice: i.choice, suggestion: i.suggestion, replaced, sha256 }
        })
        .collect();
    ShotView { revision: list.revision, items, reviewed, pending, enabled, scan }
}

/// The meeting's screenshots, re-scanning the folder first (D5) when the setting, read now, is on
/// and the meeting isn't being recorded. Off the UI thread: the scan reads the folder.
#[tauri::command]
pub async fn meeting_screenshots(app: AppHandle, id: String) -> CmdResult<ShotView> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let recording = state.session.lock().unwrap().as_ref().is_some_and(|s| s.meeting.id == id);
        let (list, scan) = if recording {
            (state.store.screenshots(&id), screenshots::ScanStatus::Off)
        } else {
            screenshots::refresh_live(&state.store, &|| state.cfg().screenshots, &id, chrono::Local::now().fixed_offset()).map_err(err)?
        };
        Ok(view_of(&state, &id, list, scan))
    })
    .await
    .map_err(err)?
}

/// Change the list under its lock (D14); a refusal (`stale: …`, `no_such_picture: …`) writes
/// nothing and is returned as the error, which the UI matches on.
fn change(state: &AppState, id: &str, f: impl FnOnce(&mut ShotList) -> Result<(), screenshots::Refused>) -> CmdResult<ShotView> {
    let mut refused = None;
    let list = state
        .store
        .update_screenshots(id, |l| {
            let Some(mut l) = l else {
                refused = Some("no_such_picture: this meeting has no screenshots listed".to_string());
                return None;
            };
            let unchanged = l.clone();
            match f(&mut l) {
                Ok(()) => Some(l),
                Err(e) => {
                    refused = Some(e.to_string());
                    Some(unchanged) // equal to what's on disk: nothing is written
                }
            }
        })
        .map_err(err)?;
    if let Some(e) = refused {
        return Err(e);
    }
    // a choice doesn't scan: the view reports the scan as complete (nothing was skipped)
    Ok(view_of(state, id, list, screenshots::ScanStatus::Complete))
}

/// Keep, leave out, or clear (`null`) one picture's choice, outside the review: the viewer's
/// "Not part of this call", Undo and Put back (D8). `revision` is the one the UI last loaded.
#[tauri::command]
pub fn set_screenshot_choice(state: State<AppState>, id: String, item: u64, choice: Option<Choice>, revision: u64) -> CmdResult<ShotView> {
    change(&state, &id, |l| screenshots::set_choice(l, revision, item, choice))
}

#[derive(serde::Deserialize)]
pub struct DraftEntry {
    item: u64,
    /// The sha256 of the bytes the edit was made on (D7); a replacement since refuses the Done.
    #[serde(default)]
    sha256: String,
    choice: Option<Choice>,
}

/// Done (D7 A2): the review draft applied in one write; untouched pictures take the suggestion,
/// or Keep without one.
#[tauri::command]
pub fn apply_screenshot_review(state: State<AppState>, id: String, revision: u64, drafts: Vec<DraftEntry>) -> CmdResult<ShotView> {
    let now = chrono::Local::now().to_rfc3339();
    let drafts: Vec<screenshots::DraftEdit> = drafts.into_iter().map(|d| (d.item, d.sha256, d.choice)).collect();
    change(&state, &id, |l| screenshots::apply_review(l, revision, &drafts, &now))
}

#[derive(Serialize)]
pub struct ShotSettings {
    enabled: bool,
    /// With `~` for the home folder.
    dir: String,
    default_dir: String,
    exists: bool,
    count: usize,
    newest: Option<String>,
}

fn settings_of(cfg: &ScreenshotsConfig) -> ShotSettings {
    // With the setting off the folder isn't read (D5).
    let st = screenshots::settings_status(cfg).unwrap_or(screenshots::FolderStatus { exists: false, count: 0, newest: None });
    ShotSettings { enabled: cfg.enabled, dir: collapse_home(&cfg.dir), default_dir: collapse_home(&default_screenshots_dir()), exists: st.exists, count: st.count, newest: st.newest }
}

/// Settings → Storage → Screenshots (D10), with the folder's status line.
#[tauri::command]
pub async fn screenshot_settings(app: AppHandle) -> CmdResult<ShotSettings> {
    tauri::async_runtime::spawn_blocking(move || settings_of(&app.state::<AppState>().cfg().screenshots)).await.map_err(err)
}

/// Turn matching on or off and set the folder (`~` allowed). Meetings opened from now on use it;
/// pictures already matched keep their paths.
#[tauri::command]
pub async fn set_screenshot_settings(app: AppHandle, enabled: bool, dir: String) -> CmdResult<ShotSettings> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let dir = dir.trim();
        let shots = ScreenshotsConfig { enabled, dir: if dir.is_empty() { default_screenshots_dir() } else { expand(std::path::Path::new(dir)) } };
        Config::save_screenshots(&config_path(), &shots).map_err(err)?;
        state.cfg.write().unwrap().screenshots = shots.clone();
        Ok(settings_of(&shots))
    })
    .await
    .map_err(err)?
}
