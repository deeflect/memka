//! Fast negative freshness checks for a resident store on a local Linux filesystem.
use rustix::{
    fd::OwnedFd,
    fs::inotify::{self, CreateFlags, WatchFlags},
    io::{Errno, read},
};
use std::{
    fs, io,
    path::Path,
    time::{Duration, Instant},
};

pub(super) struct Watch {
    fd: OwnedFd,
    started: Instant,
}

impl Watch {
    pub(super) fn new(root: &Path) -> io::Result<Self> {
        let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        Self::directories(&fd, root)?;
        Ok(Self {
            fd,
            started: Instant::now(),
        })
    }
    fn directories(fd: &OwnedFd, dir: &Path) -> io::Result<()> {
        // Linux magic numbers from linux/magic.h. Remote mounts need per-read stat checks.
        match rustix::fs::statfs(dir)?.f_type {
            0xef53 | 0x58465342 | 0x9123683e | 0x794c7630 | 0x01021994 => (),
            _ => return Err(io::ErrorKind::Unsupported.into()),
        }
        let flags = WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::MODIFY
            | WatchFlags::ATTRIB
            | WatchFlags::MOVED_FROM
            | WatchFlags::MOVED_TO
            | WatchFlags::MOVE_SELF
            | WatchFlags::DELETE_SELF
            | WatchFlags::ONLYDIR
            | WatchFlags::DONT_FOLLOW;
        inotify::add_watch(fd, dir, flags)?;
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let ty = match entry.file_type() {
                Ok(t) => t,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if !entry.file_name().as_encoded_bytes().starts_with(b".") && ty.is_dir() {
                match Self::directories(fd, &entry.path()) {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }
    pub(super) fn clean(&self) -> bool {
        // Periodic stats also catch changes through mmap or a hard link outside the tree.
        self.started.elapsed() < Duration::from_secs(30)
            && matches!(read(&self.fd, &mut [0; 4096][..]), Err(Errno::AGAIN))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_detects_local_writes_and_rearms_after_refresh_error() {
        let dir = tempfile::tempdir().unwrap();
        let watch = match Watch::new(dir.path()) {
            Ok(w) => w,
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return,
            Err(e) => panic!("unexpected watch error: {e}"),
        };
        assert!(watch.clean());
        fs::write(dir.path().join("note.md"), "# hello").unwrap();
        assert!(!watch.clean());

        let mut store = crate::store::Store::open_watched(dir.path()).unwrap();
        assert!(store.watch.is_some());
        fs::write(dir.path().join("bad.jsonl"), "not-json").unwrap();
        assert!(store.refresh().is_err());
        fs::remove_file(dir.path().join("bad.jsonl")).unwrap();
        store.refresh().unwrap();
        assert!(store.watch.is_some());
    }
}
