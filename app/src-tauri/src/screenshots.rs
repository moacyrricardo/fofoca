//! Meeting screenshots (spec 027): the review, viewer and settings commands over
//! `fofoca_core::screenshots`. Pictures are served by the media server; the UI gets their URLs.

use fofoca_core::config::{collapse_home, config_path, default_screenshots_dir, expand, Config, ScreenshotsConfig};
use fofoca_core::screenshots::{self, Choice, Place, ShotList, Source, Suggestion};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::{err, AppState, CmdResult};

#[derive(Serialize)]
pub struct ShotItemView {
    /// Index in `screenshots.json`, used by the other commands.
    n: usize,
    url: String,
    taken_at: String,
    at_s: f64,
    place: Place,
    source: Source,
    choice: Option<Choice>,
    /// Phase 2 (D12); always `null` until auto-triage is built.
    suggestion: Option<Suggestion>,
}

#[derive(Serialize)]
pub struct ShotView {
    items: Vec<ShotItemView>,
    /// Done was pressed at least once.
    reviewed: bool,
    /// Pictures waiting for a review: the banner shows when > 0.
    pending: usize,
    /// The setting is on (with it off, the tab hides for meetings with nothing listed).
    enabled: bool,
}

fn view_of(state: &AppState, id: &str, list: Option<ShotList>) -> ShotView {
    let enabled = state.cfg().screenshots.enabled;
    let Some(list) = list else { return ShotView { items: Vec::new(), reviewed: false, pending: 0, enabled } };
    let pending = screenshots::review_pending(&list);
    let reviewed = list.reviewed_at.is_some();
    let items = list
        .items
        .into_iter()
        .enumerate()
        .map(|(n, i)| ShotItemView { n, url: state.media.shot_url(id, n), taken_at: i.taken_at, at_s: i.at_s, place: i.place, source: i.source, choice: i.choice, suggestion: i.suggestion })
        .collect();
    ShotView { items, reviewed, pending, enabled }
}

/// The meeting's screenshots, re-scanning the folder first (D5) when the setting is on and the
/// meeting isn't being recorded. Off the UI thread: the scan reads the folder.
#[tauri::command]
pub async fn meeting_screenshots(app: AppHandle, id: String) -> CmdResult<ShotView> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let recording = state.session.lock().unwrap().as_ref().is_some_and(|s| s.meeting.id == id);
        let list = if recording {
            state.store.screenshots(&id)
        } else {
            screenshots::refresh(&state.store, &state.cfg().screenshots, &id, chrono::Local::now().fixed_offset()).map_err(err)?
        };
        Ok(view_of(&state, &id, list))
    })
    .await
    .map_err(err)?
}

/// Change the list and save it; an error when the meeting has none or `n` isn't in it.
fn change(state: &AppState, id: &str, f: impl FnOnce(&mut ShotList) -> bool) -> CmdResult<ShotView> {
    let mut found = false;
    let list = state
        .store
        .update_screenshots(id, |l| {
            let mut l = l?;
            found = f(&mut l);
            found.then_some(l)
        })
        .map_err(err)?;
    if !found {
        return Err("that screenshot isn't listed for this meeting any more".into());
    }
    Ok(view_of(state, id, list))
}

/// Keep, leave out, or clear the choice (`null`) for item `n`.
#[tauri::command]
pub fn set_screenshot_choice(state: State<AppState>, id: String, n: usize, choice: Option<Choice>) -> CmdResult<ShotView> {
    change(&state, &id, |l| l.items.get_mut(n).map(|i| i.choice = choice).is_some())
}

/// Keep all: every picture marked Keep (the review stays open until Done).
#[tauri::command]
pub fn keep_all_screenshots(state: State<AppState>, id: String) -> CmdResult<ShotView> {
    change(&state, &id, |l| {
        l.items.iter_mut().for_each(|i| i.choice = Some(Choice::Keep));
        true
    })
}

/// Done: untouched pictures take the suggestion, or are kept without one (D7, A2).
#[tauri::command]
pub fn finish_screenshot_review(state: State<AppState>, id: String) -> CmdResult<ShotView> {
    let now = chrono::Local::now().to_rfc3339();
    change(&state, &id, |l| {
        screenshots::finish_review(l, &now);
        true
    })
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
