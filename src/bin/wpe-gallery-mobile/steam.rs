//! Native Steam Workshop discovery and live change watching.
//!
//! Shares `workshop_state` and `safety` with the desktop gallery to detect
//! completed Workshop downloads without spawning external helpers or polling
//! while idle.
use super::{Context, Gallery, Result, Task};
use anyhow::Context as _;
use futures::{SinkExt, StreamExt, channel::mpsc, executor::block_on};
use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    fs,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wpe_gallery::{library, safety, workshop_state};

const MAX_ITEM_ENTRIES: usize = 65_536;
const MAX_ITEM_DEPTH: usize = 32;
const ACF_NAME: &str = "appworkshop_431960.acf";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SteamItem {
    pub id: String,
    pub directory: PathBuf,
    pub updated: Option<i64>,
    pub update_waiting: bool,
}

pub fn is_id(id: &str) -> bool {
    safety::valid_id(id)
        && id
            .parse::<u64>()
            .is_ok_and(|n| n > 0 && n.to_string() == id)
}

fn is_pending(workshop: &Path, id: &str) -> bool {
    ["downloads", "downloading"].into_iter().any(|stage| {
        workshop
            .join(stage)
            .join("431960")
            .join(id)
            .symlink_metadata()
            .is_ok()
    })
}

pub fn discover_in(roots: &[PathBuf], observe: &mut impl FnMut(&Path, bool)) -> Vec<SteamItem> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for apps in roots {
        let workshop = apps.join("workshop");
        observe(&workshop.join(ACF_NAME), true);
        let content = workshop.join("content/431960");
        observe(&content, false);
        for stage in ["downloads", "downloading"] {
            observe(&workshop.join(stage).join("431960"), false);
        }
        let Some(index) = workshop_state::read_steamapps(apps) else {
            continue;
        };
        let mut ids: Vec<u64> = index.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if seen.contains(&id) {
                continue;
            }
            let record = index[&id];
            let (Some(expected_size), Some(_manifest)) =
                (record.installed_size, record.installed_manifest)
            else {
                continue;
            };
            let id_str = id.to_string();
            if is_pending(&workshop, &id_str) {
                continue;
            }
            let dir = content.join(&id_str);
            if safety::regular_tree_size(&dir, MAX_ITEM_ENTRIES, MAX_ITEM_DEPTH, |sub| {
                observe(sub, false);
            }) == Some(expected_size)
            {
                seen.insert(id);
                items.push(SteamItem {
                    id: id_str,
                    directory: dir,
                    updated: record.installed_updated,
                    update_waiting: record.update_waiting,
                });
            }
        }
    }
    items
}

fn observe_default_candidates(observe: &mut impl FnMut(&Path, bool)) {
    if std::env::var_os("NX_WALL_STEAMAPPS").is_some_and(|s| !s.is_empty()) {
        return;
    }
    let Some(dirs) = directories::BaseDirs::new() else {
        return;
    };
    let home = dirs.home_dir();
    for rel in [
        ".local/share/Steam/steamapps",
        ".steam/steam/steamapps",
        ".steam/root/steamapps",
    ] {
        let apps = home.join(rel);
        observe(&apps.join("workshop").join(ACF_NAME), true);
        observe(&apps.join("libraryfolders.vdf"), true);
    }
}

pub fn library() -> Vec<SteamItem> {
    discover_in(&library::steamapps_roots(), &mut |_, _| {})
}

#[cfg(target_os = "linux")]
mod inotify {
    use super::*;

    const SELF_EVENTS: u32 =
        libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED | libc::IN_Q_OVERFLOW;
    const WATCH_MASK: u32 = libc::IN_ATTRIB
        | libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum PollOutcome {
        Changed,
        Timeout,
        Stopped,
    }

    pub struct Watches {
        fd: OwnedFd,
        filters: HashMap<i32, HashSet<Option<Vec<u8>>>>,
    }

    impl Watches {
        pub fn new() -> std::io::Result<Self> {
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self {
                fd: unsafe { OwnedFd::from_raw_fd(fd) },
                filters: HashMap::new(),
            })
        }

        pub fn add(&mut self, path: &Path, is_file: bool) {
            // Walk up to the nearest existing directory so creating Steam or
            // its Workshop directories while the gallery is open is observed.
            let mut wanted: Option<Vec<u8>> = if is_file {
                path.file_name().map(|n| n.as_encoded_bytes().to_vec())
            } else {
                None
            };
            let mut dir = if is_file {
                path.parent().unwrap_or(path)
            } else {
                path
            };
            while !fs::metadata(dir).is_ok_and(|m| m.is_dir()) {
                let Some(parent) = dir.parent() else {
                    return;
                };
                if parent == dir {
                    return;
                }
                wanted = dir.file_name().map(|n| n.as_encoded_bytes().to_vec());
                dir = parent;
            }
            let Ok(c_path) = CString::new(dir.as_os_str().as_encoded_bytes()) else {
                return;
            };
            let wd = unsafe {
                libc::inotify_add_watch(self.fd.as_raw_fd(), c_path.as_ptr(), WATCH_MASK)
            };
            if wd >= 0 {
                self.filters.entry(wd).or_default().insert(wanted);
            }
        }

        pub fn wait_change(&self, stop_fd: RawFd, timeout: Option<Duration>) -> PollOutcome {
            let deadline = timeout.map(|d| Instant::now() + d);
            let mut buf = [0u8; 65_536];
            loop {
                let wait_ms = match deadline {
                    None => -1,
                    Some(end) => {
                        let rem = end.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return PollOutcome::Timeout;
                        }
                        rem.as_millis().min(i32::MAX as u128) as i32
                    }
                };
                let mut fds = [
                    libc::pollfd {
                        fd: self.fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: stop_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let ready =
                    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms) };
                if ready < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return PollOutcome::Stopped;
                }
                if ready == 0 {
                    return PollOutcome::Timeout;
                }
                if fds[1].revents != 0
                    || fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
                {
                    return PollOutcome::Stopped;
                }
                if fds[0].revents & libc::POLLIN != 0 {
                    let read = unsafe {
                        libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                    };
                    if read < 0 {
                        let err = std::io::Error::last_os_error();
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) {
                            continue;
                        }
                        return PollOutcome::Stopped;
                    }
                    if read == 0 {
                        return PollOutcome::Stopped;
                    }
                    if self.matches(&buf[..read as usize]) {
                        return PollOutcome::Changed;
                    }
                }
            }
        }

        fn matches(&self, bytes: &[u8]) -> bool {
            let header = std::mem::size_of::<libc::inotify_event>();
            let mut offset = 0usize;
            while offset + header <= bytes.len() {
                let ev: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(bytes.as_ptr().add(offset).cast()) };
                let name_start = offset + header;
                let Some(next) = name_start.checked_add(ev.len as usize) else {
                    break;
                };
                if next > bytes.len() {
                    break;
                }
                offset = next;
                let raw_name = &bytes[name_start..next];
                let end = raw_name
                    .iter()
                    .position(|&b| b == 0)
                    .unwrap_or(raw_name.len());
                let name = &raw_name[..end];
                if ev.mask & SELF_EVENTS != 0 {
                    return true;
                }
                if let Some(names) = self.filters.get(&ev.wd)
                    && (names.contains(&None)
                        || (!name.is_empty() && names.contains(&Some(name.to_vec()))))
                {
                    return true;
                }
            }
            false
        }
    }

    pub fn stop_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [0; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }

    pub fn watch_loop(
        local_root: PathBuf,
        roots_fn: impl Fn() -> Vec<PathBuf>,
        watch_defaults: bool,
        stop_read: OwnedFd,
        mut send: impl FnMut(Vec<SteamItem>) -> bool,
    ) {
        // Recreate the inotify descriptor per scan so deleted or renamed Steam
        // directories never leave stale watches behind.
        loop {
            let Ok(mut watches) = Watches::new() else {
                return;
            };
            watches.add(&local_root.join("projects"), false);
            if watch_defaults {
                observe_default_candidates(&mut |path, is_file| watches.add(path, is_file));
            }
            let roots = roots_fn();
            let items = discover_in(&roots, &mut |path, is_file| watches.add(path, is_file));
            if !send(items) {
                return;
            }
            match watches.wait_change(stop_read.as_raw_fd(), None) {
                PollOutcome::Stopped => return,
                PollOutcome::Timeout => continue,
                PollOutcome::Changed => {}
            }
            // Let a burst of Steam renames settle, bounded under sustained writes.
            let settle_until = Instant::now() + Duration::from_millis(800);
            loop {
                let remaining = settle_until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                match watches.wait_change(
                    stop_read.as_raw_fd(),
                    Some(remaining.min(Duration::from_millis(140))),
                ) {
                    PollOutcome::Changed => continue,
                    PollOutcome::Timeout => break,
                    PollOutcome::Stopped => return,
                }
            }
        }
    }
}

pub struct Watch {
    task: Option<Task<()>>,
    #[cfg(target_os = "linux")]
    stop_write: Option<OwnedFd>,
    #[cfg(target_os = "linux")]
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    #[cfg(target_os = "linux")]
    pub fn start(local_root: PathBuf, cx: &mut Context<Gallery>) -> Result<Self> {
        // Verify inotify is available before starting the background thread.
        inotify::Watches::new().context("The Steam library watcher could not start.")?;
        let (stop_read, stop_write) =
            inotify::stop_pipe().context("The Steam library watcher could not start.")?;
        let (mut tx, mut rx) = mpsc::channel::<Vec<SteamItem>>(1);
        let thread = std::thread::spawn(move || {
            inotify::watch_loop(
                local_root,
                library::steamapps_roots,
                true,
                stop_read,
                |items| block_on(tx.send(items)).is_ok(),
            );
        });
        let task = cx.spawn(async move |this, cx| {
            while let Some(items) = rx.next().await {
                if this.update(cx, |this, cx| this.changed(items, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.watch = None;
                this.status = Some("Live updates stopped. Refresh to reconnect.".into());
                cx.notify();
            });
        });
        Ok(Self {
            task: Some(task),
            stop_write: Some(stop_write),
            thread: Some(thread),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn start(_local_root: PathBuf, _cx: &mut Context<Gallery>) -> Result<Self> {
        anyhow::bail!("Live watching is only supported on Linux.")
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // Drop the receiver task first so any pending channel send unblocks,
        // then close the stop pipe to wake poll() immediately before joining.
        self.task = None;
        #[cfg(target_os = "linux")]
        {
            self.stop_write = None;
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_acf(apps: &Path, body: &str) {
        let dir = apps.join("workshop");
        fs::create_dir_all(&dir).unwrap();
        let text = format!(
            "\"AppWorkshop\" {{ \"appid\" \"431960\" \"WorkshopItemsInstalled\" {{ {body} }} }}"
        );
        fs::write(dir.join(ACF_NAME), text).unwrap();
    }

    #[test]
    fn validates_positive_canonical_workshop_ids() {
        assert!(is_id("1"));
        assert!(is_id("982"));
        for bad in ["", "../1", "1/2", "0", "01", "+1", "18446744073709551616"] {
            assert!(!is_id(bad), "{bad}");
        }
    }

    #[test]
    fn rejects_partial_pending_missing_manifest_and_linked_items() {
        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("steamapps");
        let content = apps.join("workshop/content/431960");
        let item = content.join("123");
        fs::create_dir_all(&item).unwrap();
        let manifest = r#"{"title":"Stripes","type":"image","file":"preview.png"}"#;
        fs::write(item.join("project.json"), manifest).unwrap();
        fs::write(item.join("preview.png"), b"PNGDATA").unwrap();
        let size = manifest.len() + 7;

        // Size mismatch (partial download) stays hidden.
        write_acf(
            &apps,
            &format!(
                "\"123\" {{ \"size\" \"{}\" \"manifest\" \"42\" }}",
                size + 1
            ),
        );
        assert!(discover_in(std::slice::from_ref(&apps), &mut |_, _| {}).is_empty());

        // Missing manifest ID stays hidden.
        write_acf(&apps, &format!("\"123\" {{ \"size\" \"{size}\" }}"));
        assert!(discover_in(std::slice::from_ref(&apps), &mut |_, _| {}).is_empty());

        // Matching size + manifest is discovered.
        write_acf(
            &apps,
            &format!(
                "\"123\" {{ \"size\" \"{size}\" \"manifest\" \"42\" \"timeupdated\" \"1700000000\" }}"
            ),
        );
        let found = discover_in(std::slice::from_ref(&apps), &mut |_, _| {});
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "123");
        assert_eq!(found[0].directory, item);
        assert_eq!(found[0].updated, Some(1_700_000_000));

        // Staged update in downloads or downloading hides the item.
        for stage in ["downloads", "downloading"] {
            let pending = apps.join("workshop").join(stage).join("431960/123");
            fs::create_dir_all(&pending).unwrap();
            assert!(discover_in(std::slice::from_ref(&apps), &mut |_, _| {}).is_empty());
            fs::remove_dir(&pending).unwrap();
        }

        // Symlink or hardlink inside the item rejects it.
        #[cfg(unix)]
        {
            fs::hard_link(item.join("preview.png"), item.join("dup.png")).unwrap();
            write_acf(
                &apps,
                &format!(
                    "\"123\" {{ \"size\" \"{}\" \"manifest\" \"42\" }}",
                    size + 7
                ),
            );
            assert!(discover_in(std::slice::from_ref(&apps), &mut |_, _| {}).is_empty());
            fs::remove_file(item.join("dup.png")).unwrap();

            std::os::unix::fs::symlink(item.join("preview.png"), item.join("sym.png")).unwrap();
            write_acf(
                &apps,
                &format!("\"123\" {{ \"size\" \"{size}\" \"manifest\" \"42\" }}"),
            );
            assert!(discover_in(std::slice::from_ref(&apps), &mut |_, _| {}).is_empty());
            fs::remove_file(item.join("sym.png")).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_watcher_reports_completion_same_size_edits_local_changes_and_stops_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("local");
        let apps = dir.path().join("steamapps");
        let (stop_read, stop_write) = inotify::stop_pipe().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let apps_for_thread = apps.clone();
        let local_for_thread = local.clone();
        let handle = std::thread::spawn(move || {
            inotify::watch_loop(
                local_for_thread,
                move || vec![apps_for_thread.clone()],
                false,
                stop_read,
                |items| tx.send(items).is_ok(),
            );
        });

        let next = || rx.recv_timeout(Duration::from_secs(4)).unwrap();

        // Initial snapshot is empty while directories do not exist yet.
        assert!(next().is_empty());

        // Partial download stays hidden when created.
        let item = apps.join("workshop/content/431960/555");
        fs::create_dir_all(&item).unwrap();
        let first = r#"{"title":"Alpha","type":"image","file":"a.png"}"#;
        fs::write(item.join("project.json"), first).unwrap();
        fs::write(item.join("a.png"), b"1234").unwrap();
        write_acf(
            &apps,
            &format!(
                "\"555\" {{ \"size\" \"{}\" \"manifest\" \"9\" }}",
                first.len() + 5
            ),
        );
        assert!(next().is_empty());

        // Completing the manifest publishes item 555.
        write_acf(
            &apps,
            &format!(
                "\"555\" {{ \"size\" \"{}\" \"manifest\" \"9\" }}",
                first.len() + 4
            ),
        );
        let completed = next();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].id, "555");

        // Same-size edit inside the item directory still emits a snapshot.
        let edited = r#"{"title":"Bravo","type":"image","file":"a.png"}"#;
        assert_eq!(edited.len(), first.len());
        fs::write(item.join("project.json"), edited).unwrap();
        let refreshed = next();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].id, "555");

        // Creating a local project emits a refresh snapshot too.
        fs::create_dir_all(local.join("projects/custom")).unwrap();
        let local_event = next();
        assert_eq!(local_event.len(), 1);

        // Removing the Workshop item emits an empty snapshot.
        fs::remove_dir_all(&item).unwrap();
        write_acf(&apps, "");
        assert!(next().is_empty());

        // Closing the stop pipe terminates the thread promptly without polling.
        drop(stop_write);
        handle.join().unwrap();
    }
}
