//! Offline per-track Whisper requests and their mapping back to the meeting timeline (spec 020),
//! as the `track_call`, `track_you` and `merge` steps (spec 028).

use super::{Outcome, Step, StepCtx};
use crate::audio::{self, pack, speech_spans, Window};
use crate::config::Config;
use crate::model::{Segment, Track};
use crate::servers::Kind;
use crate::store::Store;
use crate::whisper::{RawSegment, WhisperClient};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Each track step's own result, merged by `merge`.
pub const TRACK_CALL_FILE: &str = "transcript.track-call.jsonl";
pub const TRACK_YOU_FILE: &str = "transcript.track-you.jsonl";

pub struct TrackCounts {
    pub you: usize,
    pub call: usize,
    pub took_s: f64,
}

pub enum TrackResult {
    Done(TrackCounts),
    Skipped(String),
}

fn map_segment(window: &Window, raw: RawSegment, track: Track) -> Vec<Segment> {
    if raw.words.is_empty() {
        return vec![Segment {
            start: window.to_source(raw.start),
            end: window.to_source(raw.end),
            text: raw.text,
            words: vec![],
            track,
            speaker: None,
        }];
    }
    let mut groups: Vec<Segment> = Vec::new();
    let mut previous = None;
    for mut word in raw.words {
        // Assign a straddling word once. Clamp both ends to its piece so even a
        // single interpolated word cannot span the silence removed at a joint.
        let index = window.piece_at((word.start + word.end) / 2.);
        let piece = &window.pieces[index];
        word.start = piece.source_time(word.start);
        word.end = piece.source_time(word.end);
        if previous != Some(index) {
            groups.push(Segment {
                start: word.start,
                end: word.end,
                text: String::new(),
                words: Vec::new(),
                track,
                speaker: None,
            });
            previous = Some(index);
        }
        let group = groups.last_mut().expect("group for this piece");
        group.end = word.end;
        if !group.text.is_empty() {
            group.text.push(' ');
        }
        group.text.push_str(word.text.trim());
        group.words.push(word);
    }
    groups
}

/// Transcribe one track, window by window. Fails with "cancelled" between windows once
/// `cancel` is set.
pub fn transcribe_track(
    client: &WhisperClient,
    track: Track,
    samples: &[i16],
    cfg: &Config,
    progress: &dyn Fn(f64),
    cancel: &AtomicBool,
) -> Result<Vec<Segment>> {
    let spans = speech_spans(samples, &Default::default());
    let windows = pack(&spans, samples, 30., 1.);
    let total = windows.len();
    let mut out = Vec::new();
    let mut prompt = String::new();
    for (i, window) in windows.into_iter().enumerate() {
        anyhow::ensure!(!cancel.load(Ordering::SeqCst), "cancelled");
        progress(i as f64 / total as f64);
        for raw in client.transcribe(audio::wav_bytes(&window.audio), &cfg.language, &prompt)? {
            prompt.push(' ');
            prompt.push_str(&raw.text);
            prompt = crate::session::tail_chars(&prompt, 200);
            out.extend(map_segment(&window, raw, track));
        }
    }
    progress(1.);
    Ok(out)
}

/// Move a track's lines from its file time to meeting time through its map (spec 021): the line
/// and every word. With the identity map (no `timing.json`) nothing changes.
pub fn to_meeting_time(segments: Vec<Segment>, map: &crate::timing::TimeMap) -> Vec<Segment> {
    if map.is_identity() {
        return segments;
    }
    segments
        .into_iter()
        .map(|s| Segment {
            start: map.to_meeting(s.start),
            end: map.to_meeting(s.end),
            words: s.words.into_iter().map(|w| crate::model::Word { start: map.to_meeting(w.start), end: map.to_meeting(w.end), ..w }).collect(),
            ..s
        })
        .collect()
}

pub fn merge_tracks(mut you: Vec<Segment>, call: Vec<Segment>) -> Vec<Segment> {
    you.extend(call);
    you.sort_by(|a, b| {
        a.start
            .total_cmp(&b.start)
            .then(a.end.total_cmp(&b.end))
            .then((a.track == Track::Call).cmp(&(b.track == Track::Call)))
    });
    you
}

/// Why the per-track transcript can't run for this meeting at all (the live one is kept), if so.
pub fn tracks_skip_reason(store: &Store, id: &str) -> Result<Option<String>> {
    let files = store.audio_tracks(id)?;
    let meeting = store.load(id)?;
    let dir = store.dir(id);
    if meeting.meta.audio_deleted_at.is_some() || (files.mic.is_none() && files.call.is_none()) {
        return Ok(Some("the audio is no longer stored — the live transcript is kept".into()));
    }
    let imported = meeting.meta.imported_from.is_some();
    let has_live = dir.join("transcript.live.jsonl").exists()
        || (dir.join("transcript.jsonl").exists() && !dir.join("transcript.tracks.jsonl").exists());
    if (files.call.is_none() && imported) || (!imported && has_live && (files.mic.is_none() || files.call.is_none())) {
        return Ok(Some("only one track is stored — the live transcript is kept".into()));
    }
    Ok(None)
}

/// A track's map from file time to meeting time (spec 021; the identity without `timing.json`).
fn track_map(store: &Store, id: &str, track: Track) -> Result<crate::timing::TimeMap> {
    let maps = store.time_maps(id)?;
    Ok(match track {
        Track::You => maps.mic,
        Track::Call => maps.call,
    })
}

/// The `track_call` / `track_you` step: one track to its own file, written atomically.
pub fn run_track(store: &Store, cfg: &Config, id: &str, track: Track, ctx: &StepCtx) -> Result<Outcome> {
    if let Some(why) = tracks_skip_reason(store, id)? {
        return Ok(Outcome::Skipped(why));
    }
    let files = store.audio_tracks(id)?;
    let imported = store.load(id)?.meta.imported_from.is_some();
    let (path, name) = match track {
        Track::You => (files.mic.filter(|_| !imported), TRACK_YOU_FILE),
        Track::Call => (files.call, TRACK_CALL_FILE),
    };
    let Some(path) = path else {
        return Ok(Outcome::Skipped(format!("no {} track is stored", if track == Track::You { "mic" } else { "call" })));
    };
    let samples = audio::read_wav(&path)?;
    let url = ctx.models.url(Kind::Whisper, cfg, cfg.live_devices().0, ctx.cancel)?;
    let lines = transcribe_track(&WhisperClient::new(&url)?, track, &samples, cfg, ctx.progress, ctx.cancel)?;
    // Spec 021: the file holds the track's lines in meeting time, mapped through its own map.
    store.save_segments_file(id, name, &to_meeting_time(lines, &track_map(store, id, track)?))?;
    Ok(Outcome::Done(None))
}

/// Remove the per-track files once the `merge` outcome is recorded (never before: a merge cut
/// between the two removals would find one track and publish half a transcript).
pub(super) fn remove_track_files(store: &Store, id: &str) {
    for name in [TRACK_CALL_FILE, TRACK_YOU_FILE] {
        let _ = std::fs::remove_file(store.dir(id).join(name));
    }
}

/// The `merge` step: both track files become `transcript.tracks.jsonl` and the saved transcript
/// (the live one is kept aside). Old notes are dropped: they cite the transcript that's gone.
/// The track files stay until the outcome is recorded ([`super::record_outcome`] removes them),
/// so a merge cut short and run again gives the same transcript. A track step recorded as done
/// in this graph must have left its file: a missing one fails the merge instead of publishing
/// the other track alone.
pub fn run_merge(store: &Store, id: &str) -> Result<Outcome> {
    if let Some(why) = tracks_skip_reason(store, id)? {
        return Ok(Outcome::Skipped(why));
    }
    let meta = store.load(id)?.meta;
    let in_graph = meta.queued.iter().any(|q| q == Step::Merge.id());
    let you = store.segments_file(id, TRACK_YOU_FILE)?;
    let call = store.segments_file(id, TRACK_CALL_FILE)?;
    for (step, file, what) in [(Step::TrackCall, &call, "call"), (Step::TrackYou, &you, "mic")] {
        if in_graph && file.is_none() && meta.steps_done.iter().any(|s| s == step.id()) {
            anyhow::bail!("the {what} track's transcript is missing — retranscribe the meeting");
        }
    }
    if you.is_none() && call.is_none() {
        return Ok(Outcome::Skipped("no track was transcribed — the live transcript is kept".into()));
    }
    let merged = merge_tracks(you.unwrap_or_default(), call.unwrap_or_default());
    if merged.is_empty() && !store.load(id)?.segments.is_empty() {
        return Ok(Outcome::Skipped("transcribing each track found no speech — the live transcript is kept".into()));
    }
    store.keep_live(id)?;
    store.save_tracks(id, &merged)?;
    store.replace_transcript(id, &merged)?;
    store.update_meta(id, |m| m.transcript_source = None)?;
    store.clear_transcript_results(id)?;
    Ok(Outcome::Done(None))
}

/// Both tracks and the merge in one call, on this thread. A session may lend its loaded
/// Whisper (`client`); otherwise one server is started for both tracks. Nothing is recorded in
/// `meta.queued`: the caller does that.
pub fn transcribe_tracks(store: &Store, cfg: &Config, id: &str, client: Option<&WhisperClient>) -> Result<TrackResult> {
    let start = Instant::now();
    if let Some(why) = tracks_skip_reason(store, id)? {
        return Ok(TrackResult::Skipped(why));
    }
    let result = (|| -> Result<TrackResult> {
        let cancel = AtomicBool::new(false);
        let models = super::Models::new();
        let ctx = StepCtx { cancel: &cancel, progress: &|_| {}, models: &models, graph: None };
        let imported = store.load(id)?.meta.imported_from.is_some();
        let files = store.audio_tracks(id)?;
        for (track, path, name) in [(Track::You, files.mic.filter(|_| !imported), TRACK_YOU_FILE), (Track::Call, files.call, TRACK_CALL_FILE)] {
            let Some(path) = path else { continue };
            match client {
                Some(c) => {
                    let lines = transcribe_track(c, track, &audio::read_wav(&path)?, cfg, &|_| {}, &cancel)?;
                    store.save_segments_file(id, name, &to_meeting_time(lines, &track_map(store, id, track)?))?;
                }
                None => {
                    run_track(store, cfg, id, track, &ctx)?;
                }
            }
        }
        drop(models);
        let you = store.segments_file(id, TRACK_YOU_FILE)?.map_or(0, |l| l.len());
        let call = store.segments_file(id, TRACK_CALL_FILE)?.map_or(0, |l| l.len());
        Ok(match run_merge(store, id)? {
            Outcome::Skipped(why) => TrackResult::Skipped(why),
            Outcome::Done(_) => {
                super::mark_done(store, id, Step::Merge.id())?;
                TrackResult::Done(TrackCounts { you, call, took_s: start.elapsed().as_secs_f64() })
            }
        })
    })();
    // No graph records this merge: its outcome is final here, whatever it was.
    remove_track_files(store, id);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Piece;
    use crate::model::{StartInfo, TranscriptSource};
    use crate::whisper::approx_words;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const VTT: &str = "WEBVTT\n\n00:00:00.100 --> 00:00:00.500\nPaper lantern\n";
    fn server(replies: Vec<(u16, &'static str)>) -> WhisperClient {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client =
            WhisperClient::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        std::thread::spawn(move || {
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&socket);
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                assert!(header.starts_with("POST /inference "));
                let mut len = 0;
                loop {
                    header.clear();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some(n) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; len]).unwrap();
                write!(socket,"HTTP/1.1 {status} Response\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        client
    }

    struct Fixture {
        store: Store,
        id: String,
        root: PathBuf,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    impl Fixture {
        fn new(live: bool, imported: bool, files: &[&str]) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "fofoca-tracks-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let store = Store::new(&root).unwrap();
            let id = store
                .create(&StartInfo {
                    imported_from: imported.then(|| "fixture.wav".into()),
                    ..Default::default()
                })
                .unwrap()
                .id;
            let mut audio = vec![0; 16000];
            audio[4800..11200].fill(2000);
            for file in files {
                std::fs::write(store.dir(&id).join(file), audio::wav_bytes(&audio)).unwrap();
            }
            if live {
                store
                    .append_segment(&id, &line(0., 1., Track::Call))
                    .unwrap();
            }
            Self { store, id, root }
        }
        fn run(&self, client: Option<&WhisperClient>) -> Result<TrackResult> {
            transcribe_tracks(&self.store, &Config::default(), &self.id, client)
        }
        fn snapshot(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
            std::fs::read_dir(self.store.dir(&self.id))
                .unwrap()
                .map(|e| {
                    let p = e.unwrap().path();
                    (
                        p.file_name().unwrap().to_str().unwrap().into(),
                        std::fs::read(p).unwrap(),
                    )
                })
                .collect()
        }
    }
    fn line(start: f64, end: f64, track: Track) -> Segment {
        Segment {
            start,
            end,
            track,
            text: "Example".into(),
            words: vec![],
            speaker: None,
        }
    }
    #[test]
    fn merge_step_is_atomic_repeatable_and_tidies_the_track_files() {
        let f = Fixture::new(true, false, &["mic.wav", "system.wav"]);
        let you = vec![line(0.5, 1., Track::You)];
        let call = vec![line(0.2, 0.8, Track::Call)];
        // a failed write of a track leaves no file behind: merge has nothing from that track
        std::fs::create_dir_all(f.store.dir(&f.id).join(format!("{TRACK_CALL_FILE}.tmp"))).unwrap();
        assert!(f.store.save_segments_file(&f.id, TRACK_CALL_FILE, &call).is_err());
        assert!(!f.store.dir(&f.id).join(TRACK_CALL_FILE).exists());
        std::fs::remove_dir_all(f.store.dir(&f.id).join(format!("{TRACK_CALL_FILE}.tmp"))).unwrap();
        let mut results = Vec::new();
        for _ in 0..2 {
            f.store.save_segments_file(&f.id, TRACK_YOU_FILE, &you).unwrap();
            f.store.save_segments_file(&f.id, TRACK_CALL_FILE, &call).unwrap();
            assert_eq!(run_merge(&f.store, &f.id).unwrap(), Outcome::Done(None));
            super::super::record_outcome(&f.store, &f.id, Step::Merge, &Outcome::Done(None)).unwrap();
            assert!(!f.store.dir(&f.id).join(TRACK_YOU_FILE).exists() && !f.store.dir(&f.id).join(TRACK_CALL_FILE).exists());
            results.push(f.store.load(&f.id).unwrap().segments);
        }
        assert_eq!(results[0], merge_tracks(you, call));
        assert_eq!(results[0], results[1], "a re-run gives the same transcript");
    }

    /// A restart between the merge's writes and its recorded outcome runs the merge again: it
    /// must publish both tracks again, never one of them alone (#54 review, S1).
    #[test]
    fn a_merge_cut_before_its_outcome_publishes_both_tracks_on_restart() {
        use super::super::{queue_graph, record_outcome};
        let f = Fixture::new(true, false, &["mic.wav", "system.wav"]);
        let you = vec![line(0.5, 1., Track::You)];
        let call = vec![line(0.2, 0.8, Track::Call)];
        let graph = [Step::TrackCall, Step::TrackYou, Step::Merge, Step::Retention];
        queue_graph(&f.store, &f.id, &graph, |m| m.finished = true).unwrap();
        f.store.save_segments_file(&f.id, TRACK_CALL_FILE, &call).unwrap();
        record_outcome(&f.store, &f.id, Step::TrackCall, &Outcome::Done(None)).unwrap();
        f.store.save_segments_file(&f.id, TRACK_YOU_FILE, &you).unwrap();
        record_outcome(&f.store, &f.id, Step::TrackYou, &Outcome::Done(None)).unwrap();
        let both = merge_tracks(you.clone(), call.clone());

        // Interruption 1: the merge wrote everything, then the app quit before the outcome.
        assert_eq!(run_merge(&f.store, &f.id).unwrap(), Outcome::Done(None));
        assert!(f.store.dir(&f.id).join(TRACK_CALL_FILE).exists(), "inputs stay until the outcome is recorded");
        assert_eq!(run_merge(&f.store, &f.id).unwrap(), Outcome::Done(None), "the restart merges again");
        assert_eq!(f.store.load(&f.id).unwrap().segments, both);

        // Interruption 2: a track file of a recorded track step is gone (one track left).
        std::fs::remove_file(f.store.dir(&f.id).join(TRACK_CALL_FILE)).unwrap();
        let err = run_merge(&f.store, &f.id).unwrap_err().to_string();
        assert!(err.contains("call track"), "{err}");
        assert_eq!(f.store.load(&f.id).unwrap().segments, both, "the saved transcript keeps both tracks");
        // ...and both gone: still a failure, not a skip that leaves the meeting half processed.
        std::fs::remove_file(f.store.dir(&f.id).join(TRACK_YOU_FILE)).unwrap();
        assert!(run_merge(&f.store, &f.id).is_err());
        assert!(f.store.load(&f.id).unwrap().meta.queued.iter().any(|q| q == "merge"));

        // Recorded: the inputs go, and only then.
        f.store.save_segments_file(&f.id, TRACK_CALL_FILE, &call).unwrap();
        f.store.save_segments_file(&f.id, TRACK_YOU_FILE, &you).unwrap();
        let outcome = run_merge(&f.store, &f.id).unwrap();
        record_outcome(&f.store, &f.id, Step::Merge, &outcome).unwrap();
        assert!(!f.store.dir(&f.id).join(TRACK_CALL_FILE).exists() && !f.store.dir(&f.id).join(TRACK_YOU_FILE).exists());
        assert_eq!(f.store.load(&f.id).unwrap().segments, both);
    }

    #[test]
    fn a_cancelled_track_stops_between_windows() {
        let mut audio = vec![0i16; 16000 * 4];
        audio[4800..40000].fill(2000);
        let cancel = AtomicBool::new(true);
        let client = server(vec![]); // never asked
        let err = transcribe_track(&client, Track::Call, &audio, &Config::default(), &|_| {}, &cancel).unwrap_err();
        assert_eq!(err.to_string(), "cancelled");
    }

    #[test]
    fn splits_words_at_joints_and_maps_wordless_cues() {
        let w = Window {
            audio: vec![],
            pieces: vec![
                Piece {
                    src: 16000,
                    dst: 0,
                    len: 16000,
                },
                Piece {
                    src: 160000,
                    dst: 32000,
                    len: 16000,
                },
            ],
        };
        let cue = |words| RawSegment {
            start: 0.5,
            end: 2.5,
            text: "one two".into(),
            words,
        };
        let split = map_segment(&w, cue(approx_words(0.5, 2.5, "one two")), Track::You);
        assert_eq!(
            (split[0].text.as_str(), split[0].start, split[0].end),
            ("one", 1.5, 2.)
        );
        assert_eq!(
            (split[1].text.as_str(), split[1].start, split[1].end),
            ("two", 10., 10.5)
        );
        let plain = map_segment(&w, cue(vec![]), Track::Call);
        assert_eq!((plain.len(), plain[0].start, plain[0].end), (1, 1.5, 10.5));
    }
    #[test]
    fn mapped_lines_merge_in_real_order_after_a_mic_drop() {
        use crate::timing::TimeMap;
        // the mic lost 5 s at minute 1: its file is 5 s behind meeting time from there on
        let mic = TimeMap::from_anchors(&[(0.0, 0), (60.0, 960_000), (65.0, 960_000), (300.0, 4_720_000)], 16_000);
        let call = TimeMap::from_anchors(&[(0.0, 0), (300.0, 4_800_000)], 16_000);
        // real order: call at 70, you at 72 (mic file 67), call at 74
        let you = vec![line(67., 68., Track::You)];
        let them = vec![line(70., 71., Track::Call), line(74., 75., Track::Call)];
        let order = |v: &[Segment]| v.iter().map(|s| (s.track, s.start.round() as i64)).collect::<Vec<_>>();
        let mapped = merge_tracks(to_meeting_time(you.clone(), &mic), to_meeting_time(them.clone(), &call));
        assert_eq!(order(&mapped), [(Track::Call, 70), (Track::You, 72), (Track::Call, 74)]);
        let raw = merge_tracks(you, them);
        assert_eq!(raw[0].track, Track::You, "unmapped, the You line jumps ahead of the call");
        // words move with their line; the identity map leaves lines alone
        let w = to_meeting_time(vec![Segment { words: approx_words(67., 68., "one two"), ..line(67., 68., Track::You) }], &mic);
        assert!(w[0].words.iter().all(|x| x.start >= 72.0 - 1e-9 && x.end <= 73.0 + 1e-9));
        assert_eq!(to_meeting_time(vec![line(67., 68., Track::You)], &TimeMap::identity())[0].start, 67.);
    }

    #[test]
    fn timing_json_maps_the_join_and_its_absence_keeps_it() {
        let f = Fixture::new(false, false, &["mic.wav", "system.wav"]);
        f.store
            .save_timing(&f.id, &crate::timing::TimingFile {
                version: 1,
                sample_rate: 16_000,
                t0: "2026-12-10T14:00:00.000-03:00".into(),
                tracks: crate::timing::Tracks {
                    mic: Some(crate::timing::TrackAnchors { anchors: vec![(0.5, 0), (1.5, 16_000)] }),
                    call: Some(crate::timing::TrackAnchors { anchors: vec![(0.0, 0), (1.0, 16_000)] }),
                },
            })
            .unwrap();
        assert!(matches!(f.run(Some(&server(vec![(200, VTT); 2]))).unwrap(), TrackResult::Done(_)));
        let segs = f.store.load(&f.id).unwrap().segments;
        let starts: Vec<(Track, f64)> = segs.iter().map(|s| (s.track, (s.start * 100.).round() / 100.)).collect();
        // the same cue on both tracks: the mic's is 0.5 s later in meeting time
        let you = starts.iter().find(|s| s.0 == Track::You).unwrap().1;
        let call = starts.iter().find(|s| s.0 == Track::Call).unwrap().1;
        assert!(((you - call) - 0.5).abs() < 1e-6, "{starts:?}");
    }

    #[test]
    fn merge_preserves_overlaps_and_breaks_ties() {
        let a = line(1., 3., Track::You);
        let b = line(1., 3., Track::Call);
        let c = line(1., 2., Track::Call);
        assert_eq!(
            merge_tracks(vec![a.clone()], vec![b.clone(), c.clone()]),
            [c, a, b]
        );
    }
    #[test]
    fn both_tracks_and_source_round_trip_preserve_live() {
        let f = Fixture::new(true, false, &["mic.wav", "system.wav"]);
        let before = f.store.load(&f.id).unwrap().segments;
        f.store.keep_live(&f.id).unwrap();
        f.store.append_segment(&f.id, &line(1., 2., Track::You)).unwrap();
        f.store.keep_live(&f.id).unwrap();
        assert_eq!(f.store.live_transcript(&f.id).unwrap(), before);
        let client = server(vec![(200, VTT); 4]);
        for _ in 0..2 {
            assert!(matches!(
                f.run(Some(&client)).unwrap(),
                TrackResult::Done(TrackCounts {
                    you: 1,
                    call: 1,
                    ..
                })
            ));
            let tracks = f
                .store
                .source_transcript(&f.id, TranscriptSource::Tracks)
                .unwrap();
            assert_eq!(tracks, f.store.load(&f.id).unwrap().segments);
            for (source, expected) in [
                (TranscriptSource::Live, &before),
                (TranscriptSource::Tracks, &tracks),
            ] {
                f.store.select_transcript(&f.id, source).unwrap();
                assert_eq!(&f.store.base_transcript(&f.id).unwrap(), expected);
                assert_eq!(&f.store.load(&f.id).unwrap().segments, expected);
            }
            assert_eq!(f.store.live_transcript(&f.id).unwrap(), before);
        }
    }
    #[test]
    fn missing_recording_tracks_leave_all_files_untouched() {
        for files in [&["system.wav"][..], &["mic.wav"], &[]] {
            let f = Fixture::new(true, false, files);
            let before = f.snapshot();
            assert!(matches!(f.run(None).unwrap(), TrackResult::Skipped(_)));
            assert_eq!(f.snapshot(), before);
        }
    }
    #[test]
    fn empty_inference_and_second_track_error_preserve_files() {
        for error in [false, true] {
            let f = Fixture::new(true, false, &["mic.wav", "system.wav"]);
            let before = f.snapshot();
            let replies = if error {
                vec![(200, VTT), (500, "failed")]
            } else {
                vec![(200, "WEBVTT"); 2]
            };
            let result = f.run(Some(&server(replies)));
            if error {
                assert!(result.is_err());
            } else {
                assert!(matches!(result, Ok(TrackResult::Skipped(_))));
            }
            assert_eq!(f.snapshot(), before);
        }
    }
    #[test]
    fn record_only_and_import_have_no_live_backup() {
        for imported in [false, true] {
            let f = Fixture::new(false, imported, &["system.wav"]);
            assert!(matches!(
                f.run(Some(&server(vec![(200, VTT)]))).unwrap(),
                TrackResult::Done(TrackCounts {
                    you: 0,
                    call: 1,
                    ..
                })
            ));
            f.store
                .replace_transcript(&f.id, &f.store.base_transcript(&f.id).unwrap())
                .unwrap();
            assert!(f
                .store
                .select_transcript(&f.id, TranscriptSource::Live)
                .is_err());
            assert!(f
                .store
                .load(&f.id)
                .unwrap()
                .meta
                .steps_done
                .iter()
                .any(|s| s == Step::Merge.id()));
        }
    }
}
