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
pub fn lock_exclusive(path: &Path, wait: Duration) -> Result<FileLock> {
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).with_context(|| format!("opening {}", path.display()))?;
    let deadline = Instant::now() + wait;
    loop {
        if try_flock(&file, libc::LOCK_EX).with_context(|| format!("locking {}", path.display()))? {
            return Ok(FileLock { _file: file });
        }
        if Instant::now() >= deadline {
            bail!("{} is busy (another fo-foca process is using it); try again", path.display());
        }
        std::thread::sleep(Duration::from_millis(20));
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
        assert!(!is_held(&p), "released on drop (and by the kernel when a process dies)");
        let again = lock_exclusive(&p, Duration::from_millis(60)).unwrap();
        drop(again);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
