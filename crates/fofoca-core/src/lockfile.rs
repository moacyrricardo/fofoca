//! Advisory file locks (`flock`) shared by every fo-foca process: the app and the CLI (spec 027).
//!
//! A lock belongs to the open file description, so two handles in one process exclude each other
//! like two processes do, and the kernel drops it when the process dies. That makes a held lock a
//! reliable "someone is doing this right now" signal: no stale flags after a crash.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

/// A held lock; dropping it (or the process ending) releases it.
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

fn try_flock(file: &File, op: libc::c_int) -> std::io::Result<bool> {
    // SAFETY: flock on a valid, open descriptor owned by `file`.
    if unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EWOULDBLOCK) => Ok(false),
        Some(libc::EINTR) => Ok(false),
        _ => Err(e),
    }
}

/// Take the exclusive lock on `path` (created if missing), waiting up to `wait`. An error, and
/// nothing locked, when it's still held after that.
///
/// The wait is a blocking `flock` in the kernel's queue, so waiters are served in turn and a busy
/// writer can't starve the others the way try-and-sleep polling does. It runs on a helper thread so
/// the wait can be bounded: when the caller gives up, the helper's handoff fails and it drops the
/// file, which releases the lock the moment it gets it. Nothing is ever left locked; an abandoned
/// wait can hold the lock for that instant, which only delays the next locker.
pub fn lock_exclusive(path: &Path, wait: Duration) -> Result<FileLock> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).with_context(|| format!("opening {}", path.display()))?;
    if try_flock(&file, libc::LOCK_EX).with_context(|| format!("locking {}", path.display()))? {
        return Ok(FileLock { _file: file });
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<std::io::Result<File>>(0);
    std::thread::Builder::new().name("flock-wait".into()).spawn(move || {
        let got = loop {
            // SAFETY: flock on a valid, open descriptor owned by `file`.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                break Ok(file);
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                break Err(e);
            }
        };
        // If the caller stopped waiting, this send fails and `got` (the file) is dropped here,
        // releasing the lock.
        let _ = tx.send(got);
    })?;
    let deadline = Instant::now() + wait;
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(file)) => Ok(FileLock { _file: file }),
        Ok(Err(e)) => Err(e).with_context(|| format!("locking {}", path.display())),
        Err(_) => bail!("{} is busy (another fo-foca process is using it); try again", path.display()),
    }
}

/// Is someone holding the lock on `path` right now? A missing file means no. The probe takes a
/// shared lock for an instant and gives it back, so probers never block each other.
pub fn is_held(path: &Path) -> bool {
    let Ok(file) = File::open(path) else { return false };
    match try_flock(&file, libc::LOCK_SH) {
        Ok(got) => !got, // dropping `file` releases the shared lock we just took
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_until_dropped_and_exclusive_between_handles() {
        let dir = std::env::temp_dir().join(format!("fofoca-lockfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.lock");
        assert!(!is_held(&p), "missing file: not held");
        let held = lock_exclusive(&p, Duration::from_secs(1)).unwrap();
        assert!(is_held(&p));
        assert!(lock_exclusive(&p, Duration::from_millis(60)).is_err(), "a second handle waits, then gives up");
        drop(held);
        // the waiter that gave up may take the lock for an instant after this, then releases it:
        // a second probe could land in that instant, so the loop's own answer is what's checked
        let t0 = Instant::now();
        let mut released = false;
        while !released && t0.elapsed() < Duration::from_secs(2) {
            released = !is_held(&p);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(released, "released on drop (and by the kernel when a process dies)");
        let again = lock_exclusive(&p, Duration::from_secs(1)).unwrap();
        drop(again);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
