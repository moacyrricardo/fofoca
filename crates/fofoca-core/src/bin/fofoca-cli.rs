//! Headless driver for fo-foca's core — used for testing and benchmarking without the UI.
//!
//! ```text
//! fofoca-cli config                         show config path and values
//! fofoca-cli transcribe <file.wav>          transcribe a 16 kHz mono WAV in chunks
//! fofoca-cli bench-latency <file.wav> [--min S] [--ref ref.txt]
//!                                           replay a WAV in simulated real time through the live
//!                                           chunker; print per-line latency, backlog and WER
//! fofoca-cli record --seconds N [--title T] [--label L]… [--summary-at S] [--no-summary | --discard]
//! fofoca-cli transcript <id> show live|tracks|saved [--counts] | use live|tracks
//! fofoca-cli retranscribe <id>             rebuild transcript and enabled downstream steps
//! fofoca-cli summarize <meeting-id>         write a final summary for a stored meeting
//! fofoca-cli diarize <meeting-id> [--mic | --no-mic]
//!                                           (re-)run speaker separation on the call track; --mic
//!                                           separates the mic track too from now on, --no-mic
//!                                           stops (spec 025); prints the named transcript to
//!                                           stdout, voice counts and time to stderr
//! fofoca-cli notes <meeting-id>             (re-)write grounded notes for a stored meeting
//! fofoca-cli eval-notes <file.wav> <facts.json>
//!                                           compare free-text summary vs grounded notes
//! fofoca-cli diarize-wav <file.wav> [--threshold T] [--max N]   print speaker turns of a WAV
//! fofoca-cli diarize-mix <out-dir> <name>=<file.wav> …
//!                                           build a test call (mix.wav + truth.txt) from
//!                                           single-speaker WAVs (spec 022)
//! fofoca-cli diarize-score <mix.wav> <truth.txt> [--threshold T] [--max N]
//!                                           speakers found vs truth and speech correct %
//! fofoca-cli list [--label L]               list stored meetings (optionally only those labelled L)
//! fofoca-cli labels                         known labels with meeting counts
//! fofoca-cli import <file> [--title T] [--label L]… [--at RFC3339]
//!                                           import a recording made elsewhere (spec 012)
//! fofoca-cli retention [--dry-run]          delete meeting audio per the [audio] policy
//! fofoca-cli label <meeting-id> add|rm <label>
//! fofoca-cli export <id> [--to DIR] [--parts transcript,notes,tasks,audio,screenshots] [--format md|srt|both] [--zip]
//!                                           export a meeting to a folder (spec 023)
//! fofoca-cli screenshots <id> [--rescan] [--json]
//!                                           screenshots matched to a meeting (spec 027): counts,
//!                                           times, sources and choices; paths only with --json
//! fofoca-cli calendar <list|add LINK|PATH|remove ID|upcoming [DAYS]|labels ID [LABEL…]>
//! fofoca-cli timing <meeting-id>            per-track start offset, fitted rate, residual and gaps
//!                                           from timing.json (spec 021); numbers only
//! fofoca-cli timing-probe --minutes N       start both captures as a session does (audio
//!                                           discarded), record anchors, print the same report
//! ```

use anyhow::{bail, Context, Result};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fofoca_core::audio::{self, SAMPLE_RATE};
use fofoca_core::config::config_path;
use fofoca_core::llm::LlmClient;
use fofoca_core::model::{Summary, SummaryKind};
use fofoca_core::pipeline;
use fofoca_core::prompts::{self, mmss};
use fofoca_core::servers::{Kind, ModelServer};
use fofoca_core::whisper::WhisperClient;
use fofoca_core::{Config, Session, SessionEvent, StartInfo, Store};

/// Spec 021: the timing report of a stored meeting.
fn timing(store: &Store, id: &str) -> Result<()> {
    let t = store.timing(id)?.context("this meeting has no timing.json (recorded before spec 021, or imported)")?;
    println!("t0 {}  sample rate {}", t.t0, t.sample_rate);
    for (name, track) in [("mic", &t.tracks.mic), ("call", &t.tracks.call)] {
        match track.as_ref().and_then(|a| fofoca_core::timing::report(&a.anchors, t.sample_rate)) {
            Some(r) => print!("{}", fofoca_core::timing::report_text(name, &r)),
            None => println!("{name}: no samples"),
        }
    }
    Ok(())
}

/// Spec 021: both captures as a session starts them, audio discarded, then the report.
fn timing_probe(args: &[String]) -> Result<()> {
    use fofoca_core::capture::{Capture, Source};
    let minutes: f64 = args.iter().position(|a| a == "--minutes").and_then(|i| args.get(i + 1)).context("usage: timing-probe --minutes N")?.parse()?;
    let t0 = Instant::now();
    let mut mic = Capture::start(Source::Microphone, t0)?;
    let mut call = Capture::start(Source::SystemAudio, t0)?;
    let until = Duration::from_secs_f64(minutes * 60.0);
    while t0.elapsed() < until {
        std::thread::sleep(Duration::from_millis(500));
        mic.buffer.take(usize::MAX); // discarded: only the anchors are kept
        call.buffer.take(usize::MAX);
    }
    mic.stop();
    call.stop();
    for (name, c) in [("mic", &mic), ("call", &call)] {
        match fofoca_core::timing::report(c.buffer.clock().anchors(), SAMPLE_RATE) {
            Some(r) => print!("{}", fofoca_core::timing::report_text(name, &r)),
            None => println!("{name}: no samples"),
        }
    }
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = Config::load_or_create()?;
    let store = Store::new(cfg.meetings_dir())?;
    match args.first().map(String::as_str) {
        Some("config") => {
            println!("# {}\n{}", config_path().display(), toml_pretty(&cfg)?);
            Ok(())
        }
        Some("transcript") => transcript(&cfg, &store, &args[1..]),
        Some("retranscribe") => {
            let id = args.get(1).context("usage: retranscribe <id>")?;
            let report = pipeline::retranscribe(&store, &cfg, id, &|_, _| {})?;
            println!("You {}, Call {}, tracks {:.1}s", report.tracks.you, report.tracks.call, report.tracks.took_s);
            println!("Speakers {}, notes {}", report.speakers, report.notes);
            Ok(())
        }
        Some("transcribe") => transcribe(&cfg, args.get(1).context("usage: transcribe <file.wav>")?),
        Some("bench-latency") => bench_latency(&cfg, &args[1..]),
        Some("diarize-wav") => diarize_wav(&cfg, &args[1..]),
        Some("diarize-mix") => diarize_mix(&cfg, &args[1..]),
        Some("diarize-score") => diarize_score(&cfg, &args[1..]),
        Some("notes") => write_notes(&cfg, &store, args.get(1).context("usage: notes <meeting-id>")?),
        Some("eval-notes") => eval_notes(&cfg, &args[1..]),
        Some("diarize") => diarize_meeting(&cfg, &store, &args[1..]),
        Some("record") => record(cfg, store, &args[1..]),
        Some("summarize") => summarize(&cfg, &store, args.get(1).context("usage: summarize <meeting-id>")?),
        Some("calendar") => calendar(&args[1..]),
        Some("list") => {
            let label = args.iter().position(|a| a == "--label").map(|i| args.get(i + 1).context("usage: list --label <label>")).transpose()?;
            for m in store.list(label.map(String::as_str))? {
                let labels = if m.labels.is_empty() { String::new() } else { format!("  [{}]", m.labels.join(", ")) };
                println!("{}  {:>6}  {}{}{}", m.id, mmss(m.duration_s), m.title, labels, if m.finished { "" } else { "  (unfinished)" });
            }
            Ok(())
        }
        Some("labels") => {
            for (l, n) in store.known_labels()? {
                println!("{n:>4}  {l}");
            }
            Ok(())
        }
        Some("label") => label(&store, &args[1..]),
        Some("import") => import(&cfg, &store, &args[1..]),
        Some("export") => export(&cfg, &store, &args[1..]),
        Some("screenshots") => screenshots(&cfg, &store, &args[1..]),
        Some("timing") => timing(&store, args.get(1).context("usage: timing <meeting-id>")?),
        Some("timing-probe") => timing_probe(&args[1..]),
        Some("retention") => {
            let dry = args.iter().any(|a| a == "--dry-run");
            let done = fofoca_core::retention::apply(&store, &cfg.audio, chrono::Local::now().fixed_offset(), None, dry)?;
            for (id, bytes) in &done {
                println!("{id}  {:.1} MB{}", *bytes as f64 / 1e6, if dry { "  (would delete)" } else { "  deleted" });
            }
            eprintln!("policy {:?} ({} days): {} meeting(s)", cfg.audio.keep, cfg.audio.keep_days, done.len());
            Ok(())
        }
        _ => {
            eprintln!(
                "usage: fofoca-cli <config|transcribe|bench-latency|record|transcript|retranscribe|summarize|diarize|notes|\
                 eval-notes|diarize-wav|diarize-mix|diarize-score|list|labels|label|import|export|screenshots|retention|calendar|\
                 timing|timing-probe> …\n\
                 (details at the top of src/bin/fofoca-cli.rs)"
            );
            Ok(())
        }
    }
}

fn transcript(cfg: &Config, store: &Store, args: &[String]) -> Result<()> {
    use fofoca_core::model::{Track, TranscriptSource};
    const USAGE: &str = "usage: transcript <id> show live|tracks|saved [--counts] or transcript <id> use live|tracks";
    let id = args.first().context(USAGE)?;
    let action = args.get(1).context(USAGE)?.as_str();
    let source = match args.get(2).context(USAGE)?.as_str() {
        "live" => Some(TranscriptSource::Live),
        "tracks" => Some(TranscriptSource::Tracks),
        "saved" if action == "show" => None,
        _ => bail!(USAGE),
    };
    match action {
        "show" if args.len() == 3 || (args.len() == 4 && args[3] == "--counts") => {
            let meeting = store.load(id)?;
            let lines = match source {
                Some(TranscriptSource::Live) if !store.dir(id).join("transcript.tracks.jsonl").exists() => store.live_transcript(id)?,
                Some(source) => store.source_transcript(id, source)?,
                None => meeting.segments,
            };
            if args.len() == 4 {
                let you = lines.iter().filter(|s| s.track == Track::You).count();
                println!("You {you}, Call {}, duration {:.1}s", lines.len() - you, meeting.meta.duration_s);
            } else {
                for s in &lines {
                    let name = fofoca_core::speakers::display_name(s, &meeting.speakers, "en");
                    println!("[{}–{}] {name}: {}", mmss(s.start), mmss(s.end), s.text);
                }
            }
        }
        "use" if args.len() == 3 => {
            store.select_transcript(id, source.context(USAGE)?)?;
            let (speakers, notes) = pipeline::finish_transcript(store, cfg, id)?;
            println!("Speakers {speakers}, notes {notes}");
        }
        _ => bail!(USAGE),
    }
    Ok(())
}


fn transcribe(cfg: &Config, path: &str) -> Result<()> {
    let samples = audio::read_wav(path.as_ref())?;
    let t0 = Instant::now();
    let server = ModelServer::start(Kind::Whisper, cfg, cfg.live_devices().0)?;
    eprintln!("whisper loaded in {:.1}s", t0.elapsed().as_secs_f64());
    let client = WhisperClient::new(&server.base_url)?;
    let chunk = (cfg.chunk_seconds * SAMPLE_RATE) as usize;
    let t1 = Instant::now();
    let mut prompt = String::new();
    let mut pos = 0;
    while pos < samples.len() {
        let rest = &samples[pos..];
        let n = audio::quiet_cut(&rest[..rest.len().min(chunk + 1)], &[], chunk, 3 * SAMPLE_RATE as usize);
        let offset = pos as f64 / SAMPLE_RATE as f64;
        for s in client.transcribe(audio::wav_bytes(&rest[..n]), &cfg.language, &prompt)? {
            println!("[{}] {}", mmss(offset + s.start), s.text);
            prompt = s.text;
        }
        pos += n;
    }
    let audio_s = samples.len() as f64 / SAMPLE_RATE as f64;
    let took = t1.elapsed().as_secs_f64();
    eprintln!("transcribed {audio_s:.1}s of audio in {took:.1}s ({:.2}x real time)", took / audio_s);
    Ok(())
}

/// (Re-)run speaker separation for a stored meeting and print the named transcript, as 0.2.0 did
/// (the CLI's output is a contract, AGENTS.md "Versions and releases"). `--mic` / `--no-mic` first
/// save whether the mic track is separated too (spec 025); with neither, the stored choice is used.
/// Other arguments are ignored with a warning, as 0.2.0 ignored them.
fn diarize_meeting(cfg: &Config, store: &Store, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: diarize <meeting-id> [--mic | --no-mic]";
    let id = args.first().filter(|a| !a.starts_with("--")).context(USAGE)?;
    let (mic, ignored) = diarize_flags(&args[1..]).context(USAGE)?;
    for a in ignored {
        eprintln!("warning: ignoring unknown argument {a}");
    }
    if let Some(on) = mic {
        pipeline::set_separate_mic(store, id, on)?;
    }
    match pipeline::separate_speakers(store, cfg, id)? {
        pipeline::StepResult::Done { call, mic, took_s, note } => {
            let m = store.load(id)?;
            let transcript = prompts::transcript_text(&m.segments, &m.speakers, &cfg.language);
            let (out, err) = diarize_report(transcript, call, mic, took_s, note.as_deref());
            println!("{out}");
            for line in err {
                eprintln!("{line}");
            }
        }
        pipeline::StepResult::Skipped(msg) => eprintln!("{msg}"),
    }
    Ok(())
}

/// The mic choice from `diarize`'s arguments after the id, and the arguments it ignores. `None`
/// when both `--mic` and `--no-mic` are given.
fn diarize_flags(args: &[String]) -> Option<(Option<bool>, Vec<&str>)> {
    let (mut mic, mut ignored) = (None, Vec::new());
    for a in args {
        let on = match a.as_str() {
            "--mic" => true,
            "--no-mic" => false,
            other => {
                ignored.push(other);
                continue;
            }
        };
        if mic.is_some_and(|m| m != on) {
            return None;
        }
        mic = Some(on);
    }
    Some((mic, ignored))
}

/// What a finished `diarize` prints: stdout is the transcript (0.2.0's contract); stderr is the
/// voice counts and time, then the note, if any, on why the mic wasn't separated. The counts keep
/// 0.2.0's literal `N voices on the call` for every N, 1 included (unlike `pipeline::voice_counts`,
/// which the app's report uses), so a parser of 0.2.0's line still matches.
fn diarize_report(transcript: String, call: usize, mic: Option<usize>, took_s: f64, note: Option<&str>) -> (String, Vec<String>) {
    let mic = mic.map(|n| format!(", {n} on the mic")).unwrap_or_default();
    let mut err = vec![format!("{call} voices on the call{mic}, {took_s:.1}s")];
    err.extend(note.map(|n| format!("Note: {n}.")));
    (transcript, err)
}

/// `--threshold T` / `--max N` for the diarize-* tools; defaults: config threshold, no cap.
fn diarize_options(cfg: &Config, args: &[String]) -> Result<fofoca_core::diarize::Options> {
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    Ok(fofoca_core::diarize::Options {
        threshold: flag("--threshold").map(|s| s.parse()).transpose()?.unwrap_or(cfg.diarization.threshold),
        max_speakers: flag("--max").map(|s| s.parse()).transpose()?,
        min_cluster_s: fofoca_core::diarize::MIN_CLUSTER_S,
    })
}

/// Build a test call from single-speaker WAVs (spec 022): each source's speech regions (from
/// segmentation) are dealt out in blocks of 3–15 s, never the same speaker twice in a row when
/// avoidable, with 0.3 s of silence after each region. Fixed seed, so the same inputs give the
/// same mix.
fn diarize_mix(cfg: &Config, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: diarize-mix <out-dir> <name>=<file.wav> …";
    let out = std::path::Path::new(args.first().context(USAGE)?);
    anyhow::ensure!(args.len() >= 2, USAGE);
    let mut sources = Vec::new();
    for spec in &args[1..] {
        let (name, wav) = spec.split_once('=').context(USAGE)?;
        let samples = audio::read_wav(wav.as_ref())?;
        let regions = fofoca_core::diarize::speech_regions(&samples, &cfg.diarization.segmentation_model)?;
        let sr = SAMPLE_RATE as f64;
        let pieces: Vec<Vec<i16>> = regions.iter().map(|&(a, b)| samples[(a * sr) as usize..((b * sr) as usize).min(samples.len())].to_vec()).collect();
        eprintln!("{name}: {} regions, {:.1}s of speech", pieces.len(), regions.iter().map(|(a, b)| b - a).sum::<f64>());
        sources.push((name.to_string(), pieces));
    }
    let (mix, truth) = build_mix(sources, 7);
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join("mix.wav"), audio::wav_bytes(&mix))?;
    let text: String = truth.iter().map(|t| format!("{:.2} {:.2} {}\n", t.start, t.end, t.name)).collect();
    std::fs::write(out.join("truth.txt"), text)?;
    eprintln!("{}: {:.1}s, {} turns", out.display(), mix.len() as f64 / SAMPLE_RATE as f64, truth.len());
    Ok(())
}

/// The mixing of `diarize-mix`, without I/O. `sources` = (name, speech pieces in order).
fn build_mix(mut sources: Vec<(String, Vec<Vec<i16>>)>, seed: u64) -> (Vec<i16>, Vec<fofoca_core::diarize::TruthTurn>) {
    let mut state = seed;
    // LCG, as in scripts/diarize_reference.py; uniform in [0, 1)
    let mut uniform = move || {
        state = (state * 1103515245 + 12345) % (1 << 31);
        state as f64 / (1u64 << 31) as f64
    };
    for (_, pieces) in &mut sources {
        pieces.reverse(); // pop from the end = take in order
    }
    let gap = (0.3 * SAMPLE_RATE as f64) as usize;
    let (mut mix, mut truth, mut last): (Vec<i16>, Vec<fofoca_core::diarize::TruthTurn>, Option<usize>) = (Vec::new(), Vec::new(), None);
    loop {
        let left: Vec<usize> = (0..sources.len()).filter(|&i| !sources[i].1.is_empty()).collect();
        if left.is_empty() {
            break;
        }
        let others: Vec<usize> = left.iter().copied().filter(|&i| Some(i) != last).collect();
        let pool = if others.is_empty() { &left } else { &others };
        let who = pool[((uniform() * pool.len() as f64) as usize).min(pool.len() - 1)];
        last = Some(who);
        let target = 3.0 + 12.0 * uniform();
        let mut got = 0.0;
        while got < target {
            let Some(piece) = sources[who].1.pop() else { break };
            let start = mix.len() as f64 / SAMPLE_RATE as f64;
            let d = piece.len() as f64 / SAMPLE_RATE as f64;
            mix.extend_from_slice(&piece);
            truth.push(fofoca_core::diarize::TruthTurn { start, end: start + d, name: sources[who].0.clone() });
            mix.resize(mix.len() + gap, 0);
            got += d;
        }
    }
    (mix, truth)
}

/// Run speaker separation on a test mix and score it against its truth (spec 022).
fn diarize_score(cfg: &Config, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: diarize-score <mix.wav> <truth.txt> [--threshold T] [--max N]";
    let (wav, truth) = (args.first().context(USAGE)?, args.get(1).context(USAGE)?);
    let opts = diarize_options(cfg, args)?;
    let truth = fofoca_core::diarize::parse_truth(&std::fs::read_to_string(truth)?)?;
    let samples = audio::read_wav(wav.as_ref())?;
    let t0 = Instant::now();
    let turns = fofoca_core::diarize::separate(&samples, &cfg.diarization.segmentation_model, &cfg.diarization.embedding_model, &opts)?;
    let took = t0.elapsed().as_secs_f64();
    let s = fofoca_core::diarize::score(&turns, &truth);
    let audio_s = samples.len() as f64 / SAMPLE_RATE as f64;
    println!("{} speakers found (truth {}), speech correct {:.1}%", s.speakers_found, s.names.len(), 100.0 * s.speech_correct);
    println!("  speaker  {}", s.names.iter().map(|n| format!("{n:>9}")).collect::<String>());
    for (speaker, row) in &s.seconds {
        println!("  {speaker:7}  {}", row.iter().map(|v| format!("{v:8.1}s")).collect::<String>());
    }
    eprintln!("threshold {}, max {:?}; {took:.1}s for {audio_s:.1}s of audio ({:.3}x)", opts.threshold, opts.max_speakers, took / audio_s);
    Ok(())
}

/// Run speaker separation on a 16 kHz mono WAV and print the turns (for tuning, spec 003).
fn diarize_wav(cfg: &Config, args: &[String]) -> Result<()> {
    let path = args.first().context("usage: diarize-wav <file.wav> [--threshold T] [--max N]")?;
    let opts = diarize_options(cfg, args)?;
    let samples = audio::read_wav(path.as_ref())?;
    let t0 = Instant::now();
    let turns = fofoca_core::diarize::separate(&samples, &cfg.diarization.segmentation_model, &cfg.diarization.embedding_model, &opts)?;
    let took = t0.elapsed().as_secs_f64();
    for t in &turns {
        println!("{:7.2} – {:7.2}  speaker {}", t.start, t.end, t.speaker);
    }
    let speakers: std::collections::BTreeSet<_> = turns.iter().map(|t| t.speaker).collect();
    let audio_s = samples.len() as f64 / SAMPLE_RATE as f64;
    eprintln!("{} turns, {} speakers, {took:.1}s for {audio_s:.1}s of audio ({:.3}x)", turns.len(), speakers.len(), took / audio_s);
    Ok(())
}

/// Spec 010 measurement. Time is simulated: audio "arrives" at real speed while each Whisper
/// request (real, on the configured device) takes as long as it takes, so the numbers match a live
/// session without needing a call. `--min 0` = fixed chunks only.
fn bench_latency(cfg: &Config, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: bench-latency <file.wav> [--min SECONDS] [--ref reference.txt]";
    let path = args.first().filter(|a| !a.starts_with("--")).context(USAGE)?;
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let min_s: u32 = flag("--min").map(|s| s.parse()).transpose()?.unwrap_or(cfg.min_chunk_seconds);
    let samples = audio::read_wav(path.as_ref())?;
    let sr = SAMPLE_RATE as usize;
    let (chunk, min) = ((cfg.chunk_seconds * SAMPLE_RATE) as usize, (min_s * SAMPLE_RATE) as usize);
    let server = ModelServer::start(Kind::Whisper, cfg, cfg.live_devices().0)?;
    let client = WhisperClient::new(&server.base_url)?;
    let (mut t, mut pos, mut prompt) = (0.0f64, 0usize, String::new());
    let (mut latencies, mut text, mut requests, mut busy) = (Vec::new(), Vec::new(), 0, 0.0);
    let mut checked_at = 0usize;
    while pos < samples.len() {
        let end = ((t * sr as f64) as usize).min(samples.len());
        let buf = &samples[pos..end];
        let n = if buf.len() >= chunk {
            audio::quiet_cut(&buf[..buf.len().min(chunk + 1)], &[], chunk, 3 * sr)
        } else if end == samples.len() {
            buf.len()
        } else if min > 0 && buf.len() >= min && buf.len() >= checked_at + sr / 2 {
            checked_at = buf.len();
            audio::pause_cut(buf, &[], min, chunk).unwrap_or(0)
        } else {
            0
        };
        if n == 0 {
            t += 0.1;
            continue;
        }
        checked_at = 0;
        let offset = pos as f64 / sr as f64;
        let t0 = Instant::now();
        let segs = client.transcribe(audio::wav_bytes(&buf[..n]), &cfg.language, &prompt)?;
        let took = t0.elapsed().as_secs_f64();
        t += took;
        busy += took;
        requests += 1;
        for s in segs {
            let lat = t - (offset + s.end);
            println!("[{}] +{lat:4.1}s  {}", mmss(offset + s.start), s.text);
            latencies.push(lat);
            text.push(s.text.clone());
            prompt = s.text;
        }
        eprintln!("  chunk {:5.1}s at {}  whisper {took:4.1}s  backlog {:4.1}s", n as f64 / sr as f64, mmss(offset), (end - pos - n) as f64 / sr as f64);
        pos += n;
    }
    latencies.sort_by(|a, b| a.total_cmp(b));
    let pct = |p: f64| latencies.get(((latencies.len() as f64 - 1.0) * p).round() as usize).copied().unwrap_or(0.0);
    let audio_s = samples.len() as f64 / sr as f64;
    eprintln!(
        "min_chunk {min_s}s: {requests} requests, whisper busy {busy:.1}s for {audio_s:.1}s of audio; line latency median {:.1}s, p90 {:.1}s, max {:.1}s; done {:.1}s after the audio ended",
        pct(0.5), pct(0.9), pct(1.0), t - audio_s
    );
    if let Some(r) = flag("--ref") {
        eprintln!("WER {:.1}%", 100.0 * wer(&std::fs::read_to_string(r)?, &text.join(" ")));
    }
    Ok(())
}

/// Word error rate after lower-casing and dropping punctuation (good for comparing settings, not
/// for absolute numbers: digits vs spelled-out numbers count as errors).
fn wer(reference: &str, hypothesis: &str) -> f64 {
    let words = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase())
            .filter(|w| !w.is_empty())
            .collect()
    };
    let (r, h) = (words(reference), words(hypothesis));
    let mut prev: Vec<usize> = (0..=h.len()).collect();
    for (i, rw) in r.iter().enumerate() {
        let mut cur = vec![i + 1; h.len() + 1];
        for (j, hw) in h.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(rw != hw)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[h.len()] as f64 / r.len().max(1) as f64
}

fn record(cfg: Config, store: Store, args: &[String]) -> Result<()> {
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let seconds: u64 = flag("--seconds").unwrap_or_else(|| "60".into()).parse()?;
    let summary_at: Option<u64> = flag("--summary-at").map(|s| s.parse()).transpose()?;
    let title = flag("--title").unwrap_or_default();
    let sink = Arc::new(|e: SessionEvent| match &e {
        SessionEvent::Status { .. } => {}
        SessionEvent::Segment { segment } => println!("[{}] {:?}: {}", mmss(segment.start), segment.track, segment.text),
        SessionEvent::Summary { summary } => println!("--- {:?} summary ({:.1} tok/s) ---\n{}\n---", summary.kind, summary.gen_tokens_per_s, summary.text),
        other => eprintln!("{}", serde_json::to_string(other).unwrap_or_default()),
    });
    let labels: Vec<String> = args.windows(2).filter(|w| w[0] == "--label").map(|w| w[1].clone()).collect();
    // Spec 027 D5: the stop scan reads the setting from the config file when it runs. A file that
    // can't be read then can't say matching is still on, so nothing is scanned.
    let initial = cfg.screenshots.clone();
    let shots: fofoca_core::screenshots::SettingsSource = Arc::new(move || Config::load_or_create().map(|c| c.screenshots).unwrap_or_else(|_| fofoca_core::config::ScreenshotsConfig { enabled: false, ..initial.clone() }));
    let mut cfg_after = cfg.clone();
    let shots_after = shots.clone();
    let session = Session::start(cfg, store.clone(), &StartInfo { title, labels, ..Default::default() }, sink, shots)?;
    let t0 = Instant::now();
    let mut asked = false;
    while t0.elapsed() < Duration::from_secs(seconds) {
        if let Some(at) = summary_at {
            if !asked && t0.elapsed() >= Duration::from_secs(at) {
                session.summarize();
                asked = true;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if args.iter().any(|a| a == "--discard") {
        session.discard();
    } else {
        session.stop(!args.iter().any(|a| a == "--no-summary"));
    }
    let id = session.meeting.id.clone();
    session.wait();
    if !store.dir(&id).join("meta.json").is_file() {
        return Ok(()); // discarded
    }
    // Spec 028: the app's scheduler runs these in the background; here they run inline, as before.
    let progress = |step: pipeline::Step, p: f64| eprint!("\r{:<13} {:3.0}%   ", step.id(), p * 100.0);
    // The stop scan (the `screenshots` step) reads the setting as it is now (spec 027 D5).
    cfg_after.screenshots = shots_after();
    pipeline::run_queued(&store, &cfg_after, &id, &pipeline::Models::new(), &progress, &mut |step, outcome| {
        eprintln!();
        match outcome {
            pipeline::Outcome::Done(Some(msg)) | pipeline::Outcome::Skipped(msg) => eprintln!("{}: {msg}", step.id()),
            pipeline::Outcome::Done(None) => eprintln!("{}: done", step.id()),
        }
    })?;
    if let Some(summary) = store.load(&id)?.summaries.iter().rev().find(|s| s.kind == fofoca_core::model::SummaryKind::Final) {
        println!("--- final summary ---\n{}\n---", summary.text);
    }
    Ok(())
}

fn label(store: &Store, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: label <meeting-id> add|rm <label>";
    let (id, op, l) = match args {
        [id, op, l, ..] => (id, op.as_str(), l),
        _ => bail!(USAGE),
    };
    let mut labels = store.load(id)?.meta.labels;
    let n = fofoca_core::labels::normalize(l).context("empty label")?;
    match op {
        "add" => labels.push(n),
        "rm" => labels.retain(|x| *x != n),
        _ => bail!(USAGE),
    }
    let m = store.set_labels(id, &labels)?;
    println!("{}: {}", m.id, m.labels.join(", "));
    Ok(())
}

fn write_notes(cfg: &Config, store: &Store, id: &str) -> Result<()> {
    let m = store.load(id)?;
    if m.segments.is_empty() {
        bail!("meeting {id} has no transcript");
    }
    let server = ModelServer::start(Kind::Llm, cfg, cfg.workflow.notes_device)?;
    let n = fofoca_core::notes::extract(&LlmClient::new(&server.base_url)?, &m.segments, &m.speakers, &m.meta, cfg)?;
    println!("{}", fofoca_core::notes::to_markdown(&n, &cfg.language));
    for f in &n.flagged {
        eprintln!("couldn't verify ({}): {} — {}", f.section, f.text, f.reason);
    }
    store.save_notes(id, &n)?;
    fofoca_core::pipeline::mark_done(store, id, fofoca_core::pipeline::STEP_NOTES)?;
    Ok(())
}

/// Spec 005 evaluation: transcribe a recording, then write a free-text summary and grounded notes
/// with the same model and count (a) numbers the transcript doesn't contain and (b) reference
/// facts covered.
fn eval_notes(cfg: &Config, args: &[String]) -> Result<()> {
    use fofoca_core::grounding::numbers_in;
    const USAGE: &str = "usage: eval-notes <file.wav> <facts.json>";
    let (wav, facts_path) = (args.first().context(USAGE)?, args.get(1).context(USAGE)?);
    let facts: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(facts_path)?)?;
    let facts = facts["facts"].as_array().context("facts.json needs a \"facts\" array")?.clone();

    let segments = transcribe_segments(cfg, &audio::read_wav(wav.as_ref())?)?;
    let meta = fofoca_core::MeetingMeta {
        id: "eval".into(),
        title: "eval".into(),
        started_at: chrono::Local::now().to_rfc3339(),
        transcript_source: None,
        ended_at: None,
        duration_s: 0.0,
        finished: true,
        attendees: vec!["Rodrigo".into(), "Fernanda".into()],
        labels: vec![],
        calendar_uid: None,
        pauses: vec![],
        steps_done: vec![],
        processed: false,
        keep_audio: None,
        audio_deleted_at: None,
        imported_from: None,
        separate_mic: false,
        import_source: None,
        queued: vec![],
        queued_at: None,
        rerun: false,
        graph: 0,
        skipped: vec![],
    };
    let speakers = Default::default();
    let transcript = prompts::transcript_text(&segments, &speakers, &cfg.language);
    let said = numbers_in(&transcript);

    let server = ModelServer::start(Kind::Llm, cfg, cfg.workflow.notes_device)?;
    let client = LlmClient::new(&server.base_url)?;
    let t0 = Instant::now();
    let free = client.complete(&prompts::final_summary(&transcript, &cfg.language), 700)?.text;
    let t_free = t0.elapsed().as_secs_f64();
    let t1 = Instant::now();
    let notes = fofoca_core::notes::extract(&client, &segments, &speakers, &meta, cfg)?;
    let t_notes = t1.elapsed().as_secs_f64();
    drop(server);

    let report = |name: &str, lines: Vec<String>, secs: f64| {
        let invented: Vec<String> = lines
            .iter()
            .flat_map(|l| numbers_in(l))
            .filter(|n| !said.iter().any(|s| (s - n).abs() < 1e-6))
            .map(|n| n.to_string())
            .collect();
        let covered = facts
            .iter()
            .filter(|f| {
                let nums: Vec<f64> = f["numbers"].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
                let keys: Vec<String> = f["keywords"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_lowercase)).collect()).unwrap_or_default();
                lines.iter().any(|l| {
                    let low = l.to_lowercase();
                    let ln = numbers_in(l);
                    keys.iter().any(|k| low.contains(k.as_str())) && nums.iter().all(|n| ln.iter().any(|x| (x - n).abs() < 1e-6))
                })
            })
            .count();
        println!("== {name} ({secs:.1}s)\n{}\n", lines.join("\n"));
        eprintln!("{name}: {} lines, numbers not in the transcript: {} {:?}, facts covered {covered}/{}", lines.len(), invented.len(), invented, facts.len());
    };
    report("free-text summary", free.lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect(), t_free);
    let mut kept: Vec<String> = notes.summary.iter().chain(&notes.decisions).map(|i| i.text.clone()).collect();
    kept.extend(notes.action_items.iter().map(|a| a.text.clone()));
    report("grounded notes (kept)", kept, t_notes);
    for f in &notes.flagged {
        eprintln!("  flagged ({}): {} — {}", f.section, f.text, f.reason);
    }
    Ok(())
}

/// Offline evaluation uses the same packed Call track as an import.
fn transcribe_segments(cfg: &Config, samples: &[i16]) -> Result<Vec<fofoca_core::Segment>> {
    let server = ModelServer::start(Kind::Whisper, cfg, cfg.live_devices().0)?;
    let client = WhisperClient::new(&server.base_url)?;
    pipeline::transcribe_track(&client, fofoca_core::model::Track::Call, samples, cfg, &|_| {}, &std::sync::atomic::AtomicBool::new(false))
}

/// Import a recording made elsewhere as a meeting (spec 012) and print its notes.
fn import(cfg: &Config, store: &Store, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: import <file> [--title T] [--label L]… [--at RFC3339]";
    let path = std::path::PathBuf::from(args.first().filter(|a| !a.starts_with("--")).context(USAGE)?);
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let info = fofoca_core::import::probe(&path)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let meta = store.create(&StartInfo {
        title: flag("--title").unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()),
        labels: args.windows(2).filter(|w| w[0] == "--label").map(|w| w[1].clone()).collect(),
        started_at: flag("--at").or(info.created_at),
        imported_from: Some(name),
        ..Default::default()
    })?;
    eprintln!("meeting {} ({:.0}s of audio)", meta.id, info.duration_s);
    let progress = |step: pipeline::Step, p: f64| eprint!("\r{:<13} {:3.0}%   ", step.id(), p * 100.0);
    pipeline::run_import(store, cfg, &meta.id, &path, &progress)?;
    eprintln!();
    let m = store.load(&meta.id)?;
    match &m.notes {
        Some(n) => println!("{}", fofoca_core::notes::to_markdown(n, &cfg.language)),
        None => println!("{}", prompts::transcript_text(&m.segments, &m.speakers, &cfg.language)),
    }
    Ok(())
}

/// Export a meeting to a folder (spec 023), with the same code as the app. Without `--parts`,
/// every text part the meeting has; audio only when asked for.
fn export(cfg: &Config, store: &Store, args: &[String]) -> Result<()> {
    use fofoca_core::export::{self, ExportOptions, ExportStep, TranscriptFormat};
    const USAGE: &str = "usage: export <id> [--to DIR] [--parts transcript,notes,tasks,audio,screenshots] [--format md|srt|both] [--zip]";
    let id = args.first().filter(|a| !a.starts_with("--")).context(USAGE)?;
    let flag = |name: &str| args.iter().position(|a| a == name).map(|i| args.get(i + 1).context(USAGE)).transpose();
    for a in args.iter().skip(1).filter(|a| a.starts_with("--")) {
        if !["--to", "--parts", "--format", "--zip"].contains(&a.as_str()) {
            bail!("unknown option {a}\n{USAGE}");
        }
    }
    let format = match flag("--format")?.map(String::as_str) {
        None | Some("md") => TranscriptFormat::Markdown,
        Some("srt") => TranscriptFormat::Srt,
        Some("both") => TranscriptFormat::Both,
        Some(other) => bail!("unknown format {other}\n{USAGE}"),
    };
    let dest = flag("--to")?.map(std::path::PathBuf::from).unwrap_or_else(|| cfg.export_dir().0);
    let mut opts = ExportOptions { transcript: Some(format), notes: true, tasks: true, audio: false, screenshots: false, zip: args.iter().any(|a| a == "--zip"), dest };
    match flag("--parts")? {
        Some(list) => {
            let parts: Vec<&str> = list.split(',').map(str::trim).collect();
            if let Some(bad) = parts.iter().find(|p| !["transcript", "notes", "tasks", "audio", "screenshots"].contains(p)) {
                bail!("unknown part {bad}\n{USAGE}");
            }
            opts.transcript = parts.contains(&"transcript").then_some(format);
            (opts.notes, opts.tasks, opts.audio) = (parts.contains(&"notes"), parts.contains(&"tasks"), parts.contains(&"audio"));
            opts.screenshots = parts.contains(&"screenshots");
        }
        None => {
            let p = export::plan(store, cfg, id, &opts)?.parts;
            opts.transcript = (p.transcript_lines > 0).then_some(format);
            (opts.notes, opts.tasks) = (p.notes.is_some(), p.tasks > 0);
        }
    }
    let progress = |p: export::ExportProgress| {
        let verb = match p.step { ExportStep::Writing => "writing", ExportStep::Copying => "copying", ExportStep::Zipping => "zipping" };
        eprint!("\r{verb} {:<40} {:3.0}%   ", p.file, if p.total == 0 { 100.0 } else { p.done as f64 * 100.0 / p.total as f64 });
    };
    // Spec 027 D5: the export's re-scan reads the setting from the config file when it runs; a
    // file that can't be read then can't say matching is on, so nothing is discovered.
    let initial = cfg.screenshots.clone();
    let settings = move || Config::load_or_create().map(|c| c.screenshots).unwrap_or_else(|_| fofoca_core::config::ScreenshotsConfig { enabled: false, ..initial.clone() });
    let done = export::run(store, cfg, &settings, id, &opts, &progress, &std::sync::atomic::AtomicBool::new(false))?;
    eprintln!();
    println!("{}", done.folder.display());
    if let Some(z) = &done.zip {
        println!("{}", z.display());
    }
    eprintln!("{} file(s), {:.1} MB", done.files, done.bytes as f64 / 1e6);
    if let Some(why) = &done.screenshots_unconfirmed {
        eprintln!("screenshots not exported: {why}");
    }
    Ok(())
}

fn screenshots(cfg: &Config, store: &Store, args: &[String]) -> Result<()> {
    use fofoca_core::screenshots::{self, Choice, Place};
    const USAGE: &str = "usage: screenshots <id> [--rescan] [--json]";
    let id = args.first().filter(|a| !a.starts_with("--")).context(USAGE)?;
    if let Some(bad) = args.iter().skip(1).find(|a| !["--rescan", "--json"].contains(&a.as_str())) {
        bail!("unknown option {bad}\n{USAGE}");
    }
    let list = if args.iter().any(|a| a == "--rescan") {
        // asked for explicitly: scans even with the setting off
        let shots = fofoca_core::config::ScreenshotsConfig { enabled: true, ..cfg.screenshots.clone() };
        let t = Instant::now();
        let list = screenshots::refresh(store, &shots, id, chrono::Local::now().fixed_offset())?;
        eprintln!("scanned {} in {:.0} ms", fofoca_core::config::collapse_home(&shots.dir), t.elapsed().as_secs_f64() * 1000.0);
        list
    } else {
        store.meta(id)?;
        store.screenshots(id)
    };
    let Some(list) = list else {
        println!("No screenshots matched this meeting.");
        return Ok(());
    };
    if args.iter().any(|a| a == "--json") {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    let out = list.items.iter().filter(|i| i.choice == Some(Choice::LeaveOut)).count();
    println!(
        "{} screenshot(s) · {} kept · {} left out · {} waiting for review{}",
        list.items.len(),
        list.items.len() - out,
        out,
        screenshots::review_pending(&list),
        list.reviewed_at.as_deref().map(|r| format!(" · reviewed {r}")).unwrap_or_default()
    );
    for i in &list.items {
        let when = match i.place {
            Place::Before => "just before".to_string(),
            Place::After => "just after".to_string(),
            Place::During => mmss(i.at_s),
        };
        let choice = match i.choice {
            None => "not chosen",
            Some(Choice::Keep) => "keep",
            Some(Choice::LeaveOut) => "leave out",
        };
        let source = serde_json::to_value(i.source)?.as_str().unwrap_or_default().to_string();
        println!("  #{:<4} {when:>11}  taken {}  by {source:<8}  {choice}", i.id, i.taken_at);
    }
    Ok(())
}

fn summarize(cfg: &Config, store: &Store, id: &str) -> Result<()> {
    let meeting = store.load(id)?;
    if meeting.segments.is_empty() {
        bail!("meeting {id} has no transcript");
    }
    let t0 = Instant::now();
    let server = ModelServer::start(Kind::Llm, cfg, cfg.workflow.notes_device)?;
    eprintln!("llm loaded in {:.1}s", t0.elapsed().as_secs_f64());
    let text = prompts::transcript_text(&meeting.segments, &meeting.speakers, &cfg.language);
    let c = LlmClient::new(&server.base_url)?.complete(&prompts::final_summary(&text, &cfg.language), 700)?;
    println!("{}", c.text);
    store.add_summary(
        id,
        &Summary { kind: SummaryKind::Final, at_s: meeting.meta.duration_s, text: c.text, model: cfg.llm_name(), gen_tokens_per_s: c.gen_tokens_per_s },
    )?;
    eprintln!("done in {:.1}s ({:.1} tok/s)", t0.elapsed().as_secs_f64(), c.gen_tokens_per_s);
    Ok(())
}

fn calendar(args: &[String]) -> Result<()> {
    use fofoca_core::calendar::{Calendars, Keyring};
    let cals = Calendars::new(fofoca_core::config::calendars_path(), Keyring)?;
    match args.first().map(String::as_str) {
        Some("add") => {
            let s = cals.add(args.get(1).context("usage: calendar add <link|path>")?)?;
            println!("added {} ({}, {})", s.label, s.id, s.location);
        }
        Some("remove") => cals.remove(args.get(1).context("usage: calendar remove <id>")?)?,
        Some("labels") => {
            let id = args.get(1).context("usage: calendar labels <id> [label…]")?;
            let s = cals.set_default_labels(id, &args[2..])?;
            if let Some(src) = s.sources.iter().find(|x| x.id == *id) {
                println!("{}: {}", src.label, src.default_labels.join(", "));
            }
        }
        Some("upcoming") => {
            let days: i64 = args.get(1).map(|d| d.parse()).transpose()?.unwrap_or(7);
            let now = chrono::Utc::now();
            let (events, errors) = cals.upcoming(now, now + chrono::Duration::days(days));
            for e in events {
                println!("{}  {}  [{}]  {}  {}", &e.start[..16], e.title, e.calendar, e.call_link.unwrap_or_default(), e.attendees.join(", "));
            }
            for e in errors {
                eprintln!("error: {e}");
            }
        }
        _ => {
            let s = cals.settings();
            for src in &s.sources {
                println!("{}  {:?}  {}  {}  [{}]", src.id, src.kind, src.label, src.location, src.default_labels.join(", "));
            }
            println!("only events with a call link: {}", s.only_with_call_link);
        }
    }
    Ok(())
}

fn toml_pretty(cfg: &Config) -> Result<String> {
    Ok(toml::to_string_pretty(cfg)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fofoca_core::model::{Segment, SpeakerInfo, Track};
    use std::collections::BTreeMap;

    #[test]
    fn diarize_prints_the_transcript_on_stdout_and_the_counts_on_stderr() {
        // invented lines and names
        let seg = |start: f64, text: &str, track: Track, speaker: &str| Segment {
            start,
            end: start + 2.0,
            text: text.into(),
            track,
            words: vec![],
            speaker: Some(speaker.into()),
        };
        let segments = vec![
            seg(1.0, "Shall we start?", Track::Call, "s1"),
            seg(4.0, "Yes, the room is ready.", Track::You, "m1"),
            seg(65.0, "Then the budget.", Track::Call, "s2"),
        ];
        let named = |n: &str| SpeakerInfo { name: Some(n.into()) };
        let speakers = BTreeMap::from([
            ("s1".to_string(), named("Ana")),
            ("s2".to_string(), named("Caio")),
            ("m1".to_string(), named("Bia")),
        ]);
        let transcript = prompts::transcript_text(&segments, &speakers, "en");

        let (out, err) = diarize_report(transcript.clone(), 2, Some(1), 4.21, None);
        assert_eq!(out, "[00:01] Ana: Shall we start?\n[00:04] Bia: Yes, the room is ready.\n[01:05] Caio: Then the budget.");
        assert_eq!(err, ["2 voices on the call, 1 on the mic, 4.2s"]);

        // call track only, with the note on why the mic wasn't separated: still stderr only
        let (out, err) = diarize_report(transcript, 1, None, 0.5, Some("the mic audio is no longer stored"));
        assert!(!out.contains("voice") && !out.contains("Note"));
        assert_eq!(err, ["1 voices on the call, 0.5s", "Note: the mic audio is no longer stored."]);

        // one call voice, no mic, no note: 0.2.0's line exactly, plural included
        let (_, err) = diarize_report(String::new(), 1, None, 4.21, None);
        assert_eq!(err, ["1 voices on the call, 4.2s"]);
    }

    #[test]
    fn diarize_ignores_unknown_arguments_but_not_both_mic_flags() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(diarize_flags(&args(&[])), Some((None, vec![])));
        assert_eq!(diarize_flags(&args(&["--mic"])), Some((Some(true), vec![])));
        assert_eq!(diarize_flags(&args(&["--no-mic", "extra"])), Some((Some(false), vec!["extra"])));
        assert_eq!(diarize_flags(&args(&["--mic", "--mic"])), Some((Some(true), vec![])));
        assert_eq!(diarize_flags(&args(&["--mic", "--no-mic"])), None);
    }

    #[test]
    fn mix_takes_turns_with_gaps_and_matching_truth() {
        let sr = SAMPLE_RATE as usize;
        // 4 one-second pieces each, so every block (3–15 s) is several pieces
        let piece = |v: i16| vec![v; sr];
        let sources = vec![("a".to_string(), vec![piece(1); 4]), ("b".to_string(), vec![piece(2); 4])];
        let (mix, truth) = build_mix(sources.clone(), 7);
        assert_eq!(truth.len(), 8);
        assert_eq!(mix.len(), 8 * (sr + (0.3 * sr as f64) as usize));
        for t in &truth {
            let at = (t.start * sr as f64).round() as usize;
            assert_eq!(mix[at], if t.name == "a" { 1 } else { 2 }, "{t:?}");
            assert!((t.end - t.start - 1.0).abs() < 1e-9);
        }
        assert!(truth.windows(2).all(|w| w[1].start >= w[0].end + 0.299));
        assert!(truth.iter().any(|t| t.name == "a") && truth.iter().any(|t| t.name == "b"));
        // fixed seed: same inputs, same mix
        assert_eq!(build_mix(sources, 7).1, truth);
    }
}
