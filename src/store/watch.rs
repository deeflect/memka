//! Fast negative freshness checks for a resident store.
//! Linux uses `inotify` directory watches; other platforms use a short TTL cache
//! (`MEMKA_REFRESH_SECS`, default 5s) with immediate invalidation on local writes.

#[cfg(target_os = "linux")]
use rustix::{
    fd::OwnedFd,
    fs::inotify::{self, CreateFlags, WatchFlags},
    io::{Errno, read},
};
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use std::{fs, io, path::Path};

#[cfg(target_os = "linux")]
pub(super) struct Watch {
    fd: OwnedFd,
    started: Instant,
}

#[cfg(target_os = "linux")]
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

#[cfg(not(target_os = "linux"))]
const DEFAULT_REFRESH_SECS: u64 = 5;
#[cfg(not(target_os = "linux"))]
const MAX_REFRESH_SECS: u64 = 86_400;

#[cfg(not(target_os = "linux"))]
pub(super) fn parse_refresh_secs(raw: Option<&str>) -> crate::Result<Duration> {
    match raw {
        None | Some("") => Ok(Duration::from_secs(DEFAULT_REFRESH_SECS)),
        Some(raw) => {
            let secs: u64 = raw.parse().map_err(|_| {
                format!("MEMKA_REFRESH_SECS must be an integer 0..={MAX_REFRESH_SECS}")
            })?;
            if secs > MAX_REFRESH_SECS {
                return Err(format!(
                    "MEMKA_REFRESH_SECS must be in 0..={MAX_REFRESH_SECS}, got {secs}"
                )
                .into());
            }
            Ok(Duration::from_secs(secs))
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn parse_refresh_env() -> crate::Result<Duration> {
    match std::env::var("MEMKA_REFRESH_SECS") {
        Err(std::env::VarError::NotPresent) => parse_refresh_secs(None),
        Err(e) => Err(format!("invalid MEMKA_REFRESH_SECS: {e}").into()),
        Ok(raw) => parse_refresh_secs(Some(&raw)),
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) struct Watch {
    started: Instant,
    ttl: Duration,
}

#[cfg(not(target_os = "linux"))]
impl Watch {
    pub(super) fn new(ttl: Duration) -> Option<Self> {
        (!ttl.is_zero()).then(|| Self {
            started: Instant::now(),
            ttl,
        })
    }
    pub(super) fn clean(&self) -> bool {
        self.started.elapsed() < self.ttl
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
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

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn ttl_caches_freshness_and_invalidates_immediately_after_mutations() {
        use crate::{search::Options, store, vault};
        use serde_json::json;
        use std::{fs, thread};

        assert_eq!(parse_refresh_secs(None).unwrap(), Duration::from_secs(5));
        assert_eq!(
            parse_refresh_secs(Some("")).unwrap(),
            Duration::from_secs(5)
        );
        assert_eq!(parse_refresh_secs(Some("0")).unwrap(), Duration::ZERO);
        assert_eq!(
            parse_refresh_secs(Some("12")).unwrap(),
            Duration::from_secs(12)
        );
        assert!(parse_refresh_secs(Some("-1")).is_err());
        assert!(parse_refresh_secs(Some("abc")).is_err());
        assert!(parse_refresh_secs(Some("86401")).is_err());

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut s = store::Store::open_watched_with_ttl(root, Duration::from_secs(60)).unwrap();
        assert!(s.watch.is_some());

        // External file write stays cached while TTL is warm (no full directory walk).
        fs::write(
            root.join("external.md"),
            "# External\n- [decision] Use cobalt.",
        )
        .unwrap();
        s.refresh().unwrap();
        assert_eq!(s.index().catalog.notes.len(), 0);

        // Local mem_write invalidates immediately so the next refresh/read sees changes.
        vault::write(
            &mut s,
            serde_json::from_value(
                json!({"path":"local.md","title":"Local","content":"- [decision] Use titanium."}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(s.watch.is_none());
        s.refresh().unwrap();
        assert!(s.watch.is_some());
        assert_eq!(s.index().catalog.notes.len(), 2);
        assert!(
            s.index()
                .hint("titanium", None, 188)
                .contains("Use titanium.")
        );

        // Local mem_edit also invalidates immediately while TTL is warm.
        fs::write(root.join("second-ext.md"), "# Second external").unwrap();
        s.refresh().unwrap();
        assert_eq!(s.index().catalog.notes.len(), 2);
        vault::edit(
            &mut s,
            serde_json::from_value(
                json!({"identifier":"local.md","command":"append","content":"- [gotcha] Check torque."}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(s.watch.is_none());
        s.refresh().unwrap();
        assert_eq!(s.index().catalog.notes.len(), 3);
        assert!(
            s.index()
                .hint("torque", None, 188)
                .contains("Check torque.")
        );

        // Local journal `add` is replayed immediately even while TTL is warm.
        store::append(root, "Zirconium impeller".into(), vec![], None).unwrap();
        s.refresh().unwrap();
        assert!(
            !s.index()
                .search("Zirconium", &Options::default(), true)
                .is_empty()
        );

        // Short TTL expires cleanly and picks up external edits without a local write.
        let mut short =
            store::Store::open_watched_with_ttl(root, Duration::from_millis(40)).unwrap();
        fs::write(root.join("after-ttl.md"), "# Quartz oscillator").unwrap();
        short.refresh().unwrap();
        assert_eq!(short.index().catalog.notes.len(), 3);
        thread::sleep(Duration::from_millis(60));
        short.refresh().unwrap();
        assert_eq!(short.index().catalog.notes.len(), 4);
    }
}
