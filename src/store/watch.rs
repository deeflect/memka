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
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_name().as_encoded_bytes().starts_with(b".")
                && entry.file_type()?.is_dir()
            {
                Self::directories(fd, &entry.path())?;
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
