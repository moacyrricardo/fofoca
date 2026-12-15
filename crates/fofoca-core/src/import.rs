//! Recordings made elsewhere (spec 012): probe with ffprobe, convert with ffmpeg to the 16 kHz
//! mono WAV everything else uses.

use anyhow::{bail, Context, Result};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct ImportInfo {
    pub duration_s: f64,
    /// RFC 3339, from the file's `creation_time` tag if it has one.
    pub created_at: Option<String>,
}

fn tool(name: &str) -> Command {
    let mut c = Command::new(name);
    c.stdin(Stdio::null());
    crate::proc::die_with_parent(&mut c);
    c
}

pub fn probe(path: &Path) -> Result<ImportInfo> {
    let out = tool("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format"])
        .arg(path)
        .output()
        .context("running ffprobe (is ffmpeg installed?)")?;
    if !out.status.success() {
        bail!("can't read {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    parse_probe(&String::from_utf8_lossy(&out.stdout))
}

fn parse_probe(json: &str) -> Result<ImportInfo> {
    let v: serde_json::Value = serde_json::from_str(json).context("ffprobe output")?;
    let f = &v["format"];
    let duration_s = f["duration"].as_str().and_then(|d| d.parse().ok()).context("the file has no duration — is it audio?")?;
    let created_at = f["tags"]["creation_time"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&chrono::Local).to_rfc3339());
    Ok(ImportInfo { duration_s, created_at })
}

/// [`convert`] that kills ffmpeg and fails as soon as `cancel` is set (spec 028).
pub fn convert_cancellable(src: &Path, dst: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut cmd = tool("ffmpeg");
    cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(src)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-sample_fmt", "s16", "-f", "wav"])
        .arg(dst);
    run_cancellable(cmd, cancel).map_err(|e| match e {
        Stop::Cancelled => anyhow::anyhow!("cancelled"),
        Stop::Failed(err) => anyhow::anyhow!("ffmpeg couldn't convert {}: {}", src.display(), err.trim()),
        Stop::Io(e) => e.context("running ffmpeg (is it installed?)"),
    })
}

/// The most of a converter's stderr kept for the error message: its end, where the reason is.
const STDERR_TAIL: usize = 4096;

enum Stop {
    Cancelled,
    /// The program failed; the end of what it wrote to stderr.
    Failed(String),
    Io(anyhow::Error),
}

/// Run `cmd` until it exits or `cancel` is set (then it is killed and reaped). Its stderr is
/// read while it runs, keeping only the last [`STDERR_TAIL`] bytes, so a program that writes a
/// lot of diagnostics never blocks on a full pipe (028 review S5).
fn run_cancellable(mut cmd: Command, cancel: &AtomicBool) -> std::result::Result<(), Stop> {
    let mut child = cmd.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| Stop::Io(e.into()))?;
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let reader = std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = std::io::Read::read(&mut stderr, &mut buf) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > 2 * STDERR_TAIL {
                tail.drain(..tail.len() - STDERR_TAIL);
            }
        }
        let cut = tail.len().saturating_sub(STDERR_TAIL);
        String::from_utf8_lossy(&tail[cut..]).into_owned()
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(e) => break Err(Stop::Io(e.into())),
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(Stop::Cancelled);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    // The pipe closes when the program exits (or is killed), so this returns.
    let err = reader.join().unwrap_or_default();
    match status? {
        s if s.success() => Ok(()),
        _ => Err(Stop::Failed(err)),
    }
}

/// Any audio (or video) ffmpeg reads → 16 kHz mono s16 WAV.
pub fn convert(src: &Path, dst: &Path) -> Result<()> {
    let out = tool("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(src)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-sample_fmt", "s16", "-f", "wav"])
        .arg(dst)
        .output()
        .context("running ffmpeg (is it installed?)")?;
    if !out.status.success() {
        bail!("ffmpeg couldn't convert {}: {}", src.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_duration_and_creation_time() {
        let i = parse_probe(r#"{"format":{"duration":"75.240000","tags":{"creation_time":"2026-11-18T13:30:00.000000Z"}}}"#).unwrap();
        assert!((i.duration_s - 75.24).abs() < 1e-9);
        let t = chrono::DateTime::parse_from_rfc3339(&i.created_at.unwrap()).unwrap();
        assert_eq!(t.timestamp(), chrono::DateTime::parse_from_rfc3339("2026-11-18T13:30:00Z").unwrap().timestamp());
        assert!(parse_probe(r#"{"format":{}}"#).is_err());
        assert!(parse_probe(r#"{"format":{"duration":"3.0"}}"#).unwrap().created_at.is_none());
    }

    /// 028 review S5: a converter that writes far more than a pipe holds to stderr still
    /// finishes, its failure keeps only the end of the message, and cancelling it is quick.
    #[test]
    fn a_noisy_converter_neither_stalls_nor_floods_the_error() {
        let noisy = |then: &str| {
            let mut c = Command::new("sh");
            // 1 MiB of diagnostics, the reason last.
            c.args(["-c", &format!("head -c 1048576 /dev/zero | tr '\\0' x >&2; echo ' the reason' >&2; {then}")]);
            c
        };
        let never = AtomicBool::new(false);
        let t0 = std::time::Instant::now();
        assert!(run_cancellable(noisy("exit 0"), &never).is_ok());
        match run_cancellable(noisy("exit 1"), &never) {
            Err(Stop::Failed(err)) => {
                assert!(err.len() <= STDERR_TAIL && err.trim_end().ends_with("the reason"), "{}", err.len());
            }
            _ => panic!("expected a failure"),
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "no stall on a full pipe");

        // Cancelled while it is still writing (and then would sleep): killed and reaped at once.
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            flag.store(true, Ordering::Relaxed);
        });
        let t0 = std::time::Instant::now();
        assert!(matches!(run_cancellable(noisy("exec sleep 60"), &cancel), Err(Stop::Cancelled)));
        assert!(t0.elapsed() < std::time::Duration::from_secs(3), "{:?}", t0.elapsed());
    }

    #[test]
    fn converts_with_ffmpeg() {
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            return; // ffmpeg not installed here
        }
        let dir = std::env::temp_dir().join(format!("fofoca-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 1 s stereo 44.1 kHz tone → 16 kHz mono
        let src = dir.join("tone.ogg");
        let ok = tool("ffmpeg")
            .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1", "-ac", "2", "-ar", "44100"])
            .arg(&src)
            .status()
            .unwrap()
            .success();
        if !ok {
            return; // no ogg encoder in this ffmpeg build
        }
        let dst = dir.join("out.wav");
        convert(&src, &dst).unwrap();
        let samples = crate::audio::read_wav(&dst).unwrap();
        assert!((15_000..17_000).contains(&samples.len()), "{}", samples.len());
        assert!((probe(&src).unwrap().duration_s - 1.0).abs() < 0.1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
