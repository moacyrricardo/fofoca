//! Post-call steps (spec 003; 005 and 012 add to it). Each step records itself in
//! `meta.steps_done` when it succeeds, so a failed one can be re-run alone.

use anyhow::{Context, Result};
use std::time::Instant;

use crate::config::Config;
use crate::model::Segment;
use crate::store::Store;
use crate::{audio, diarize, speakers};

mod tracks;
pub use tracks::*;

pub const STEP_SPEAKERS: &str = "speakers";
pub const STEP_NOTES: &str = "notes";

/// Record a finished step in `meta.steps_done`.
pub fn mark_done(store: &Store, id: &str, step: &str) -> Result<()> {
    store.update_meta(id, |m| {
        if !m.steps_done.iter().any(|s| s == step) {
            m.steps_done.push(step.into());
        }
    })?;
    Ok(())
}

pub enum StepResult {
    /// Voices found per track: `mic` is `None` when the mic track isn't separated (spec 025).
    /// `note` says why the mic wasn't separated although the meeting asked for it.
    Done { call: usize, mic: Option<usize>, took_s: f64, note: Option<String> },
    /// Nothing to do or not possible right now — the message says why (shown as a notice).
    Skipped(String),
}

pub const STEP_CONVERT: &str = "converting";
pub const STEP_TRANSCRIBE: &str = "transcribing";

/// Callbacks for long offline work (imports, spec 012).
pub struct Hooks<'a> {
    /// `(step, fraction done 0..=1)`.
    pub progress: &'a dyn Fn(&str, f64),
    /// True while a live recording needs the GPU: model servers are stopped until it's false.
    pub yield_gpu: &'a dyn Fn() -> bool,
}

impl Hooks<'_> {
    pub(crate) fn wait_for_gpu(&self) {
        while (self.yield_gpu)() {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
}

/// Import a recording, then run the same chain as an explicit retranscription.
pub fn run_import(store: &Store, cfg: &Config, id: &str, src: &std::path::Path, hooks: &Hooks) -> Result<()> {
    (hooks.progress)(STEP_CONVERT, 0.0);
    let wav = store.dir(id).join("system.wav");
    crate::import::convert(src, &wav)?;
    let duration = hound::WavReader::open(wav)?.duration() as f64 / audio::SAMPLE_RATE as f64;
    store.update_meta(id, |m| m.duration_s = duration)?;
    let progress = |step: &str, p| (hooks.progress)(if step == STEP_TRACKS { STEP_TRANSCRIBE } else { step }, p);
    retranscribe(store, cfg, id, &Hooks { progress: &progress, yield_gpu: hooks.yield_gpu })?;
    Ok(())
}

pub struct ChainReport {
    pub tracks: TrackCounts,
    pub speakers: String,
    pub notes: String,
}

/// Called by the queue and the CLI. Explicit requests ignore the automatic transcript toggle.
pub fn retranscribe(store: &Store, cfg: &Config, id: &str, hooks: &Hooks) -> Result<ChainReport> {
    store.update_meta(id, |m| m.processed = false)?;
    let counts = match transcribe_tracks(store, cfg, id, None, hooks)? {
        TrackResult::Skipped(reason) => anyhow::bail!(reason),
        TrackResult::Done(counts) => counts,
    };
    let (speakers, notes) = finish_transcript(store, cfg, id, hooks, true)
        .with_context(|| format!("You {}, Call {}, tracks {:.1}s", counts.you, counts.call, counts.took_s))?;
    Ok(ChainReport { tracks: counts, speakers, notes })
}

/// Drop citations from the previous transcript before running optional consumers.
/// Even a disabled or failing notes step must not display obsolete checked notes.
pub fn finish_transcript(store: &Store, cfg: &Config, id: &str, hooks: &Hooks, apply_retention: bool) -> Result<(String, String)> {
    store.clear_transcript_results(id)?;
    let mut ok = true;
    let mut speakers = String::from("off");
    if cfg.workflow.speakers_after && (apply_retention || store.dir(id).join("system.wav").is_file()) {
        hooks.wait_for_gpu();
        (hooks.progress)(STEP_SPEAKERS, 0.);
        match separate_speakers(store, cfg, id) {
            Ok(StepResult::Done { call, mic, note, .. }) => {
                speakers = voice_counts(call, mic);
                if let Some(note) = note {
                    speakers = format!("{speakers} ({note})");
                }
            }
            Ok(StepResult::Skipped(reason)) => { ok = false; speakers = reason; }
            Err(e) => { ok = false; speakers = format!("failed ({e})"); }
        }
    }
    let mut notes = String::from("off");
    if cfg.workflow.notes_after {
        let words: usize = store.load(id)?.segments.iter().map(|s| s.text.split_whitespace().count()).sum();
        if words < crate::session::MIN_WORDS_TO_SUMMARIZE {
            notes = String::from("too few words");
        } else {
            hooks.wait_for_gpu();
            (hooks.progress)(STEP_NOTES, 0.);
            match write_notes(store, cfg, id) {
                Ok(()) => notes = String::from("written"),
                // Model parse errors may contain generated text. This chain also powers the counts-only CLI.
                Err(_) => { ok = false; notes = String::from("failed to write checked notes"); }
            }
        }
    }
    store.update_meta(id, |m| {
        if apply_retention { m.finished = true; }
        m.processed = ok;
    })?;
    anyhow::ensure!(ok, "Speakers {speakers}, notes {notes}");
    if apply_retention {
        crate::retention::apply(store, &cfg.audio, chrono::Local::now().fixed_offset(), Some(id), false)?;
    }
    Ok((speakers, notes))
}

/// Load the summary model and write checked notes (+ the Markdown copy as the final summary).
pub fn write_notes(store: &Store, cfg: &Config, id: &str) -> Result<()> {
    use crate::model::{Summary, SummaryKind};
    use crate::servers::{Kind, ModelServer};
    let m = store.load(id)?;
    let server = ModelServer::start(Kind::Llm, cfg, cfg.workflow.notes_device)?;
    let n = crate::notes::extract(&crate::llm::LlmClient::new(&server.base_url)?, &m.segments, &m.speakers, &m.meta, cfg)?;
    drop(server);
    store.save_notes(id, &n)?;
    let text = crate::notes::to_markdown(&n, &cfg.language);
    store.add_summary(id, &Summary { kind: SummaryKind::Final, at_s: m.meta.duration_s, text, model: n.model.clone(), gen_tokens_per_s: n.gen_tokens_per_s })?;
    mark_done(store, id, STEP_NOTES)
}

/// "2 voices on the call" / "2 voices on the call, 3 on the mic" — counts only, never names.
pub fn voice_counts(call: usize, mic: Option<usize>) -> String {
    let call = format!("{call} voice{} on the call", if call == 1 { "" } else { "s" });
    match mic {
        Some(n) => format!("{call}, {n} on the mic"),
        None => call,
    }
}

/// Why the mic track of a meeting can't be separated, if it can't: an import has no mic track,
/// and the mic audio may have been deleted (spec 011).
fn mic_unavailable(store: &Store, id: &str) -> Result<Option<&'static str>> {
    if store.load(id)?.meta.imported_from.is_some() {
        return Ok(Some("an imported recording has no mic track"));
    }
    if !store.dir(id).join("mic.wav").is_file() {
        return Ok(Some("the mic audio is no longer stored"));
    }
    Ok(None)
}

/// Save whether a meeting separates the voices on the mic track too (spec 025). Turning it on
/// needs the mic audio. Turning it off needs no audio: the mic voices and their names are dropped
/// at once and the mic lines are You again. Callers run [`separate_speakers`] next when the audio
/// is there.
pub fn set_separate_mic(store: &Store, id: &str, on: bool) -> Result<()> {
    if on {
        if let Some(why) = mic_unavailable(store, id)? {
            anyhow::bail!("Can't separate the voices on the mic: {why}.");
        }
        store.update_meta(id, |m| m.separate_mic = true)?;
    } else {
        // The choice first, then the cleanup: if a write fails partway, the mic is already off and
        // the names are still there, and repeating this finishes the job. Never the other way
        // round (names gone while the mic still says on).
        store.update_meta(id, |m| m.separate_mic = false)?;
        drop_mic_voices(store, id)?;
    }
    Ok(())
}

/// Put the mic lines back on You and forget the mic voices (`m…` keys) and their names. Call
/// voices and their names are untouched. Safe to repeat: the speaker list is cleaned even when no
/// line carries a mic key any more (e.g. after `transcript use live`), and a retry after a failure
/// finishes the job.
fn drop_mic_voices(store: &Store, id: &str) -> Result<()> {
    let segments = store.load(id)?.segments;
    if segments.iter().any(|s| s.speaker.as_deref().is_some_and(speakers::is_mic_key)) {
        let segments: Vec<Segment> = segments
            .into_iter()
            .map(|s| match s.speaker.as_deref() {
                Some(k) if speakers::is_mic_key(k) => Segment { speaker: Some(speakers::YOU.into()), ..s },
                _ => s,
            })
            .collect();
        store.replace_transcript(id, &segments)?;
    }
    let mut roster = store.speakers(id);
    let before = roster.len();
    roster.retain(|k, _| !speakers::is_mic_key(k));
    if roster.len() != before {
        store.save_speakers(id, &roster)?;
    }
    Ok(())
}

/// Write a speakers run's result. Each file is replaced atomically; the order makes a failure at
/// any point recoverable by running again:
/// 1. the mic choice, when the run turns it off: if this fails, nothing has changed;
/// 2. the transcript, then 3. the speaker list: these drop the mic voices and their names, so they
///    only happen once the choice already says off (never names gone while it still says on);
/// 4. the step mark. A failure after 1 leaves the mic off with the old lines and names, which the
///    next run (mic off) replaces the same way.
fn publish_speakers(store: &Store, id: &str, segments: &[Segment], roster: &std::collections::BTreeMap<String, crate::model::SpeakerInfo>, turn_mic_off: bool) -> Result<()> {
    if turn_mic_off {
        store.update_meta(id, |m| m.separate_mic = false)?;
    }
    store.replace_transcript(id, segments)?;
    store.save_speakers(id, roster)?;
    mark_done(store, id, STEP_SPEAKERS)
}

/// Move diarization turns from a track's file time to meeting time through its map (spec 021).
pub fn turns_to_meeting(turns: Vec<diarize::Turn>, map: &crate::timing::TimeMap) -> Vec<diarize::Turn> {
    turns.into_iter().map(|t| diarize::Turn { start: map.to_meeting(t.start), end: map.to_meeting(t.end), ..t }).collect()
}

/// Separate the voices on the call track (CPU), and on the mic track too when the meeting asks
/// for it (spec 025), and put them on the transcript. Re-running starts again from the selected
/// base transcript; names already given to `s1`, `m1`, … are kept by key.
pub fn separate_speakers(store: &Store, cfg: &Config, id: &str) -> Result<StepResult> {
    let dc = &cfg.diarization;
    let dir = store.dir(id);
    let call_wav = dir.join("system.wav");
    if !call_wav.exists() {
        return Ok(StepResult::Skipped("Speaker separation skipped: the call audio is no longer stored.".into()));
    }
    if !dc.segmentation_model.exists() || !dc.embedding_model.exists() {
        return Ok(StepResult::Skipped(format!(
            "Speaker separation skipped: models not found in {}.",
            dc.segmentation_model.parent().map(|p| p.display().to_string()).unwrap_or_default()
        )));
    }
    // The mic is asked for but can't be separated any more: separate the call anyway and turn
    // the mic off, so the meeting doesn't stay stuck on a choice it can't honour. Nothing is
    // changed until the call has been separated: a failed run leaves the choice and the names as
    // they were.
    let mut note = None;
    let mut turn_mic_off = false;
    let mut mic_wav = None;
    if store.load(id)?.meta.separate_mic {
        match mic_unavailable(store, id)? {
            Some(why) => {
                turn_mic_off = true;
                note = Some(format!("mic not separated: {why}"));
            }
            None => mic_wav = Some(dir.join("mic.wav")),
        }
    }
    let t0 = Instant::now();
    // No speaker cap: the attendee-based one was unreliable and its floor of 4 hid bad clustering
    // (spec 022). Small clusters are folded instead.
    let opts = diarize::Options { threshold: dc.threshold, max_speakers: None, min_cluster_s: diarize::MIN_CLUSTER_S };
    let turns_of = |wav: &std::path::Path| diarize::separate(&audio::read_wav(wav)?, &dc.segmentation_model, &dc.embedding_model, &opts);
    // Spec 021: turns come in track-file time; the transcript is in meeting time.
    let maps = store.time_maps(id)?;
    let call_turns = turns_to_meeting(turns_of(&call_wav)?, &maps.call);
    // Each track on its own: they hold different people, so no voice is matched across them.
    let mic_turns = mic_wav.as_deref().map(turns_of).transpose()?.map(|t| turns_to_meeting(t, &maps.mic));
    let segments = speakers::assign(&store.base_transcript(id)?, &call_turns, mic_turns.as_deref());
    // With the mic off, the mic voices aren't on the new lines, so `roster` drops them and their
    // names.
    let roster = speakers::roster(&segments, &store.speakers(id));
    publish_speakers(store, id, &segments, &roster, turn_mic_off)?;
    let count = |prefix: &str| roster.keys().filter(|k| k.starts_with(prefix)).count();
    Ok(StepResult::Done {
        call: count(speakers::CALL_PREFIX),
        mic: mic_turns.is_some().then(|| count(speakers::MIC_PREFIX)),
        took_s: t0.elapsed().as_secs_f64(),
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SpeakerInfo, StartInfo, Track};
    use crate::whisper::approx_words;

    fn scratch(name: &str) -> (std::path::PathBuf, Store) {
        let root = std::env::temp_dir().join(format!("fofoca-pipeline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root).unwrap();
        (root, store)
    }

    fn meeting_with(store: &Store, imported: bool, mic_wav: bool) -> String {
        let meta = store.create(&StartInfo { title: "room".into(), ..Default::default() }).unwrap();
        std::fs::write(store.dir(&meta.id).join("system.wav"), b"").unwrap();
        if mic_wav {
            std::fs::write(store.dir(&meta.id).join("mic.wav"), b"").unwrap();
        }
        if imported {
            store.update_meta(&meta.id, |m| m.imported_from = Some("memo.m4a".into())).unwrap();
        }
        meta.id
    }

    fn line(start: f64, track: Track, speaker: &str) -> Segment {
        Segment { start, end: start + 1.0, words: vec![], text: "oi".into(), track, speaker: Some(speaker.into()) }
    }

    #[test]
    fn speaker_turns_mapped_through_the_call_map_land_on_the_right_lines() {
        use crate::timing::TimeMap;
        // the call lost 5 s at minute 1; the transcript is already in meeting time
        let call = TimeMap::from_anchors(&[(0.0, 0), (60.0, 960_000), (65.0, 960_000), (300.0, 4_720_000)], 16_000);
        let lines = vec![
            Segment { speaker: None, ..line(70.0, Track::Call, "") },
            Segment { speaker: None, ..line(80.0, Track::Call, "") },
        ];
        // in file time: speaker 1 at 64.5–66, speaker 2 at 74.5–76
        let turns = vec![diarize::Turn { start: 64.5, end: 66.0, speaker: 1 }, diarize::Turn { start: 74.5, end: 76.0, speaker: 2 }];
        let mapped = speakers::assign(&lines, &turns_to_meeting(turns.clone(), &call), None);
        assert_eq!(mapped.iter().map(|s| s.speaker.clone().unwrap()).collect::<Vec<_>>(), ["s1", "s2"]);
        let unmapped = speakers::assign(&lines, &turns, None);
        assert_ne!(unmapped.iter().map(|s| s.speaker.clone()).collect::<Vec<_>>(), mapped.iter().map(|s| s.speaker.clone()).collect::<Vec<_>>());
    }

    #[test]
    fn the_mic_flag_needs_mic_audio_and_is_never_saved_without_it() {
        let (root, store) = scratch("nomic");
        for (imported, mic_wav, why) in [(false, false, "no longer stored"), (true, false, "imported"), (true, true, "imported")] {
            let id = meeting_with(&store, imported, mic_wav);
            let err = set_separate_mic(&store, &id, true).unwrap_err().to_string();
            assert!(err.contains(why), "{err}");
            assert!(!store.load(&id).unwrap().meta.separate_mic, "flag saved although refused");
        }
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        assert!(store.load(&id).unwrap().meta.separate_mic);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn turning_the_mic_off_needs_no_audio_and_keeps_call_names() {
        let (root, store) = scratch("off");
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        let segs = [line(0.0, Track::Call, "s1"), line(1.0, Track::You, "m1"), line(2.0, Track::You, "m2")];
        store.replace_transcript(&id, &segs).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia")), ("m2".to_string(), SpeakerInfo::default())].into()).unwrap();
        // the audio is gone (retention, spec 011): turning off must still work
        for f in ["mic.wav", "system.wav"] {
            std::fs::remove_file(store.dir(&id).join(f)).unwrap();
        }
        set_separate_mic(&store, &id, false).unwrap();
        let m = store.load(&id).unwrap();
        assert!(!m.meta.separate_mic);
        let who: Vec<_> = m.segments.iter().map(|s| s.speaker.as_deref().unwrap()).collect();
        assert_eq!(who, ["s1", speakers::YOU, speakers::YOU]);
        assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
        assert_eq!(m.speakers["s1"].name.as_deref(), Some("Ana"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn turning_the_mic_off_drops_mic_names_even_with_no_mic_lines_left() {
        let (root, store) = scratch("off-nolines");
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        // the transcript was switched back to lines without mic voices (e.g. `transcript use live`)
        store.replace_transcript(&id, &[line(0.0, Track::Call, "s1"), line(1.0, Track::You, speakers::YOU)]).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia"))].into()).unwrap();
        for _ in 0..2 {
            // the second run is a retry: same result, no error
            set_separate_mic(&store, &id, false).unwrap();
            let m = store.load(&id).unwrap();
            assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
            assert_eq!(m.speakers["s1"].name.as_deref(), Some("Ana"));
            assert!(!m.meta.separate_mic);
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_run_with_the_mic_gone_changes_nothing() {
        let (root, store) = scratch("fail-gone");
        let id = meeting_with(&store, false, true);
        set_separate_mic(&store, &id, true).unwrap();
        let segs = [line(0.0, Track::Call, "s1"), line(1.0, Track::You, "m1")];
        store.replace_transcript(&id, &segs).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia"))].into()).unwrap();
        std::fs::remove_file(store.dir(&id).join("mic.wav")).unwrap();
        // models "present" (only their existence is checked before decoding); system.wav is empty,
        // so decoding the call fails
        let mut cfg = Config::default();
        for (field, name) in [(&mut cfg.diarization.segmentation_model, "seg.onnx"), (&mut cfg.diarization.embedding_model, "emb.onnx")] {
            *field = root.join(name);
            std::fs::write(&*field, b"").unwrap();
        }
        assert!(separate_speakers(&store, &cfg, &id).is_err());
        let m = store.load(&id).unwrap();
        assert!(m.meta.separate_mic, "choice changed by a failed run");
        assert_eq!(m.speakers["m1"].name.as_deref(), Some("Bia"));
        assert_eq!(m.segments, segs);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Make the next atomic write of `file` (e.g. "meta.json") fail: its temp path is a directory.
    fn break_write(store: &Store, id: &str, file: &str) -> std::path::PathBuf {
        let tmp = store.dir(id).join(file).with_extension("tmp");
        std::fs::create_dir(&tmp).unwrap();
        tmp
    }

    /// A meeting with the mic separated, a named call voice and a named mic voice, and the result
    /// of a run that turns the mic off (mic lines back to You, mic voice gone).
    fn fallback_fixture(store: &Store) -> (String, Vec<Segment>, std::collections::BTreeMap<String, SpeakerInfo>) {
        let id = meeting_with(store, false, true);
        set_separate_mic(store, &id, true).unwrap();
        store.replace_transcript(&id, &[line(0.0, Track::Call, "s1"), line(1.0, Track::You, "m1")]).unwrap();
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        store.save_speakers(&id, &[("s1".to_string(), named("Ana")), ("m1".to_string(), named("Bia"))].into()).unwrap();
        let after = vec![line(0.0, Track::Call, "s1"), line(1.0, Track::You, speakers::YOU)];
        let roster = speakers::roster(&after, &store.speakers(&id));
        (id, after, roster)
    }

    #[test]
    fn a_failed_publish_never_drops_names_while_the_mic_says_on() {
        let (root, store) = scratch("publish");
        // the choice can't be written: nothing changes
        let (id, after, roster) = fallback_fixture(&store);
        let before = store.load(&id).unwrap();
        let tmp = break_write(&store, &id, "meta.json");
        assert!(publish_speakers(&store, &id, &after, &roster, true).is_err());
        let m = store.load(&id).unwrap();
        assert!(m.meta.separate_mic);
        assert_eq!((m.segments, m.speakers), (before.segments, before.speakers));
        std::fs::remove_dir(&tmp).unwrap();

        // the speaker list can't be written: the mic is off, the names are still there
        let (id, after, roster) = fallback_fixture(&store);
        let tmp = break_write(&store, &id, "speakers.json");
        assert!(publish_speakers(&store, &id, &after, &roster, true).is_err());
        let m = store.load(&id).unwrap();
        assert!(!m.meta.separate_mic);
        assert_eq!(m.speakers["m1"].name.as_deref(), Some("Bia"));
        // running again finishes it
        std::fs::remove_dir(&tmp).unwrap();
        publish_speakers(&store, &id, &after, &roster, false).unwrap();
        let m = store.load(&id).unwrap();
        assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
        assert_eq!(m.segments, after);
        assert!(m.meta.steps_done.contains(&STEP_SPEAKERS.to_string()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_failed_turn_off_keeps_names_and_a_retry_finishes_it() {
        let (root, store) = scratch("off-fail");
        let (id, _, _) = fallback_fixture(&store);
        let tmp = break_write(&store, &id, "speakers.json");
        assert!(set_separate_mic(&store, &id, false).is_err());
        let m = store.load(&id).unwrap();
        assert!(!m.meta.separate_mic, "the choice is written first");
        assert_eq!(m.speakers["m1"].name.as_deref(), Some("Bia"), "names survive the failure");
        std::fs::remove_dir(&tmp).unwrap();
        set_separate_mic(&store, &id, false).unwrap();
        let m = store.load(&id).unwrap();
        assert_eq!(m.speakers.keys().collect::<Vec<_>>(), ["s1"]);
        assert!(m.segments.iter().all(|s| s.speaker.as_deref() != Some("m1")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn set_separate_mic_saves_the_flag_and_counts_read_per_track() {
        let (root, store) = scratch("flag");
        let id = meeting_with(&store, false, true);
        assert!(!store.load(&id).unwrap().meta.separate_mic);
        set_separate_mic(&store, &id, true).unwrap();
        assert!(store.load(&id).unwrap().meta.separate_mic);
        set_separate_mic(&store, &id, false).unwrap();
        assert!(!store.load(&id).unwrap().meta.separate_mic);
        assert_eq!(voice_counts(1, None), "1 voice on the call");
        assert_eq!(voice_counts(2, Some(3)), "2 voices on the call, 3 on the mic");
        assert_eq!(voice_counts(0, Some(1)), "0 voices on the call, 1 on the mic");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Runs the real models. `FOFOCA_DIAR_WAV=<16 kHz mono wav> cargo test -- --ignored speakers_step`
    /// (pyannote-rs' public `6_speakers.wav` works); models from the default config paths.
    #[test]
    #[ignore]
    fn speakers_step_on_a_real_recording() {
        real_recording(false);
    }

    /// Spec 025: the same WAV also as `mic.wav`, fake lines on both tracks, the mic separated too.
    #[test]
    #[ignore]
    fn speakers_step_on_a_real_recording_with_the_mic_separated() {
        real_recording(true);
    }

    /// Spec 025 review (S2): the mic is asked for but its audio is gone. The call is still
    /// separated, the mic is turned off and the result says why.
    #[test]
    #[ignore]
    fn speakers_step_when_the_mic_audio_is_gone() {
        let wav = std::env::var("FOFOCA_DIAR_WAV").expect("set FOFOCA_DIAR_WAV");
        let (root, store) = scratch("gone");
        let id = meeting_with(&store, false, true);
        std::fs::copy(&wav, store.dir(&id).join("system.wav")).unwrap();
        store.append_segment(&id, &line(0.0, Track::Call, "x")).unwrap();
        set_separate_mic(&store, &id, true).unwrap();
        std::fs::remove_file(store.dir(&id).join("mic.wav")).unwrap();
        match separate_speakers(&store, &Config::default(), &id).unwrap() {
            StepResult::Done { mic, note, .. } => {
                assert_eq!(mic, None);
                assert!(note.unwrap().contains("no longer stored"));
            }
            StepResult::Skipped(msg) => panic!("skipped: {msg}"),
        }
        assert!(!store.load(&id).unwrap().meta.separate_mic);
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn real_recording(separate_mic: bool) {
        let wav = std::env::var("FOFOCA_DIAR_WAV").expect("set FOFOCA_DIAR_WAV");
        let (root, store) = scratch(if separate_mic { "real-mic" } else { "real" });
        let meta = store.create(&StartInfo { title: "diar".into(), ..Default::default() }).unwrap();
        std::fs::copy(&wav, store.dir(&meta.id).join("system.wav")).unwrap();
        let mut tracks = vec![Track::Call];
        if separate_mic {
            std::fs::copy(&wav, store.dir(&meta.id).join("mic.wav")).unwrap();
            set_separate_mic(&store, &meta.id, true).unwrap();
            tracks.push(Track::You);
        }
        let secs = audio::read_wav(std::path::Path::new(&wav)).unwrap().len() as f64 / audio::SAMPLE_RATE as f64;
        // a fake live transcript: one 5 s line after another, on each track
        for track in tracks {
            let mut t = 0.0;
            while t < secs {
                let end = (t + 5.0).min(secs);
                let text = "palavra ".repeat(10);
                let seg = Segment { start: t, end, words: approx_words(t, end, &text), text, track, speaker: None };
                store.append_segment(&meta.id, &seg).unwrap();
                t = end;
            }
        }
        let before = store.load(&meta.id).unwrap().segments.len();
        let cfg = Config::default();
        match separate_speakers(&store, &cfg, &meta.id).unwrap() {
            StepResult::Done { call, mic, took_s, .. } => {
                let m = store.load(&meta.id).unwrap();
                eprintln!("{} in {took_s:.1}s; {before} lines -> {}", voice_counts(call, mic), m.segments.len());
                for s in &m.segments {
                    eprintln!("{:6.1}-{:6.1} {:?}", s.start, s.end, s.speaker);
                }
                assert!(call >= 2, "a multi-speaker file has more than one voice");
                assert!(m.segments.iter().all(|s| s.speaker.is_some()));
                assert!(m.meta.steps_done.contains(&STEP_SPEAKERS.to_string()));
                assert_eq!(store.live_transcript(&meta.id).unwrap().len(), before);
                if separate_mic {
                    // the same audio on both tracks finds the same number of voices on each
                    assert_eq!(mic, Some(call));
                    assert!(m.segments.iter().all(|s| s.speaker.as_deref() != Some(speakers::YOU)));
                    assert!(m.segments.iter().filter(|s| s.track == Track::You).all(|s| s.speaker.as_deref().unwrap().starts_with('m')));
                } else {
                    assert_eq!(mic, None);
                }
            }
            StepResult::Skipped(msg) => panic!("skipped: {msg}"),
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
