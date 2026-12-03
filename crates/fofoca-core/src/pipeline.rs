//! Post-call steps (spec 003; 005 and 012 add to it). Each step records itself in
//! `meta.steps_done` when it succeeds, so a failed one can be re-run alone.

use anyhow::{Context, Result};
use std::time::Instant;

use crate::config::Config;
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
    Done { call: usize, mic: Option<usize>, took_s: f64 },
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
            Ok(StepResult::Done { call, mic, .. }) => speakers = voice_counts(call, mic),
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

/// Save whether a meeting separates the voices on the mic track too (spec 025). Callers run
/// [`separate_speakers`] next; turning it off drops the mic voices and their names on that run.
pub fn set_separate_mic(store: &Store, id: &str, on: bool) -> Result<()> {
    store.update_meta(id, |m| m.separate_mic = on)?;
    Ok(())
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
    let mic_wav = store.load(id)?.meta.separate_mic.then(|| dir.join("mic.wav"));
    if mic_wav.as_ref().is_some_and(|w| !w.exists()) {
        return Ok(StepResult::Skipped("Speaker separation skipped: the mic audio is no longer stored.".into()));
    }
    if !dc.segmentation_model.exists() || !dc.embedding_model.exists() {
        return Ok(StepResult::Skipped(format!(
            "Speaker separation skipped: models not found in {}.",
            dc.segmentation_model.parent().map(|p| p.display().to_string()).unwrap_or_default()
        )));
    }
    let t0 = Instant::now();
    // No speaker cap: the attendee-based one was unreliable and its floor of 4 hid bad clustering
    // (spec 022). Small clusters are folded instead.
    let opts = diarize::Options { threshold: dc.threshold, max_speakers: None, min_cluster_s: diarize::MIN_CLUSTER_S };
    let turns_of = |wav: &std::path::Path| diarize::separate(&audio::read_wav(wav)?, &dc.segmentation_model, &dc.embedding_model, &opts);
    let call_turns = turns_of(&call_wav)?;
    // Each track on its own: they hold different people, so no voice is matched across them.
    let mic_turns = mic_wav.as_deref().map(turns_of).transpose()?;
    let segments = speakers::assign(&store.base_transcript(id)?, &call_turns, mic_turns.as_deref());
    let roster = speakers::roster(&segments, &store.speakers(id));
    store.replace_transcript(id, &segments)?;
    store.save_speakers(id, &roster)?;
    mark_done(store, id, STEP_SPEAKERS)?;
    let count = |prefix: &str| roster.keys().filter(|k| k.starts_with(prefix)).count();
    Ok(StepResult::Done {
        call: count(speakers::CALL_PREFIX),
        mic: mic_turns.is_some().then(|| count(speakers::MIC_PREFIX)),
        took_s: t0.elapsed().as_secs_f64(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Segment, StartInfo, Track};
    use crate::whisper::approx_words;

    fn scratch(name: &str) -> (std::path::PathBuf, Store) {
        let root = std::env::temp_dir().join(format!("fofoca-pipeline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::new(&root).unwrap();
        (root, store)
    }

    #[test]
    fn mic_separation_without_mic_audio_is_skipped_and_touches_nothing() {
        let (root, store) = scratch("nomic");
        let meta = store.create(&StartInfo { title: "room".into(), ..Default::default() }).unwrap();
        std::fs::write(store.dir(&meta.id).join("system.wav"), b"").unwrap();
        let seg = Segment { start: 0.0, end: 1.0, words: vec![], text: "oi".into(), track: Track::You, speaker: None };
        store.append_segment(&meta.id, &seg).unwrap();
        set_separate_mic(&store, &meta.id, true).unwrap();
        let before = store.load(&meta.id).unwrap();
        match separate_speakers(&store, &Config::default(), &meta.id).unwrap() {
            StepResult::Skipped(msg) => assert!(msg.contains("mic audio"), "{msg}"),
            StepResult::Done { .. } => panic!("ran without mic.wav"),
        }
        let after = store.load(&meta.id).unwrap();
        assert!(after.meta.separate_mic);
        assert_eq!(after.segments, before.segments);
        assert!(after.speakers.is_empty());
        assert!(!after.meta.steps_done.contains(&STEP_SPEAKERS.to_string()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn set_separate_mic_saves_the_flag_and_counts_read_per_track() {
        let (root, store) = scratch("flag");
        let meta = store.create(&StartInfo::default()).unwrap();
        assert!(!meta.separate_mic);
        set_separate_mic(&store, &meta.id, true).unwrap();
        assert!(store.load(&meta.id).unwrap().meta.separate_mic);
        set_separate_mic(&store, &meta.id, false).unwrap();
        assert!(!store.load(&meta.id).unwrap().meta.separate_mic);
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
            StepResult::Done { call, mic, took_s } => {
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
