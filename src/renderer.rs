use crate::{
    backend::Output,
    library::{self, Assignment, Config, GroupMode},
    properties::{self, Definition},
    safety,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
#[cfg(target_os = "linux")]
pub mod audio;
#[cfg(target_os = "linux")]
mod bounded;
pub mod capabilities;
pub mod compat;
pub mod playback;
#[cfg(target_os = "linux")]
mod supervisor;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessId {
    pub pid: u32,
    pub start_time: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupervisorState {
    Starting,
    Presenting,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorStatus {
    pub process: ProcessId,
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub state: SupervisorState,
    #[serde(default, skip_serializing_if = "Config::is_empty")]
    pub presented: Config,
    #[serde(default, skip_serializing_if = "Config::is_empty")]
    pub fallbacks: Config,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyRequest {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<RequestedApply>,
}

/// The guarded wire shape is distinct so an older supervisor cannot commit
/// an automatic request whose permit it does not understand.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestedApply {
    Automatic {
        permit: String,
        staged: ExpectedApply,
    },
    Manual(ExpectedApply),
}

impl RequestedApply {
    pub(super) fn into_staged(self) -> ExpectedApply {
        match self {
            Self::Automatic { staged, .. } | Self::Manual(staged) => staged,
        }
    }
}

pub struct ApplyPermit {
    #[cfg(unix)]
    dir: runtime_store::RuntimeDir,
    #[cfg(unix)]
    lock: Option<std::fs::File>,
    key: ApplyPermitKey,
}

#[derive(Clone)]
pub struct ApplyPermitKey {
    pub(crate) token: String,
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl ApplyPermitKey {
    pub(crate) fn cancelled(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}

impl ApplyPermit {
    pub fn new() -> Result<Self> {
        #[cfg(unix)]
        {
            let dir = runtime_store::RuntimeDir::open(true)?
                .context("The renderer runtime directory is unavailable.")?;
            Self::create(dir)
        }
        #[cfg(not(unix))]
        anyhow::bail!("Automatic Apply requires Linux.")
    }

    #[cfg(unix)]
    fn create(dir: runtime_store::RuntimeDir) -> Result<Self> {
        let token = new_request_id();
        let name = permit_name(&token).context("Invalid Apply permit ID.")?;
        dir.write_atomic(&name, b"")?;
        let lock = dir
            .open_regular(&name)?
            .context("The Apply permit file disappeared.")?;
        lock.try_lock().context("Lock the Apply permit")?;
        Ok(Self {
            dir,
            lock: Some(lock),
            key: ApplyPermitKey {
                token,
                stopped: Default::default(),
            },
        })
    }

    #[cfg(all(test, unix))]
    pub(crate) fn test_at(runtime: &std::path::Path) -> Result<Self> {
        Self::create(runtime_store::RuntimeDir::open_in(runtime, true)?.unwrap())
    }

    pub fn key(&self) -> ApplyPermitKey {
        self.key.clone()
    }
}

impl Drop for ApplyPermit {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // Unlocking revokes the permit even if unlink fails. Closing alone
            // is not enough: a child forked by another thread shares this
            // descriptor's lock until it execs.
            if let Some(lock) = self.lock.take() {
                _ = lock.unlock();
            }
            if let Some(name) = permit_name(&self.key.token) {
                self.dir.remove(&name);
            }
        }
        self.key.stopped.store(true, Ordering::Release);
    }
}

#[cfg(unix)]
fn permit_name(token: &str) -> Option<std::ffi::CString> {
    if token.is_empty()
        || token.len() > 128
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'-')
    {
        return None;
    }
    std::ffi::CString::new(format!("apply-permit-{token}")).ok()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedApply {
    /// The candidate is staged until the replacement is ready. The live file
    /// remains usable by a restarting supervisor if this request never presents.
    pub assignments: Config,
    pub targets: Vec<Output>,
    pub owner: ProcessId,
    pub config_path: PathBuf,
    pub original_revision: Option<[u8; 32]>,
}

impl ExpectedApply {
    fn validate_config(&self) -> Result<()> {
        ensure!(
            self.config_path == library::config_path(),
            "The gallery and renderer service use different assignment files."
        );
        let committed = library::read_config(&self.config_path)?;
        ensure!(
            config_revision(committed.as_ref())? == self.original_revision,
            "Display assignments changed during Apply."
        );
        Ok(())
    }
}

pub(crate) fn config_revision(config: Option<&Config>) -> Result<Option<[u8; 32]>> {
    use sha2::Digest as _;
    config
        .map(|config| Ok(sha2::Sha256::digest(serde_json::to_vec(config)?).into()))
        .transpose()
}

static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn new_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{seq}", std::process::id())
}

/// Fields of `/proc/<pid>/stat` used here.
#[cfg(target_os = "linux")]
pub(crate) struct ProcStat {
    pub ppid: u32,
    pub start_time: u64,
    /// A zombie or dead process.
    pub exited: bool,
}

/// Parses `/proc/<pid>/stat`; the command name may contain `)` and spaces.
#[cfg(target_os = "linux")]
pub(crate) fn parse_proc_stat(stat: &str) -> Option<ProcStat> {
    let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace();
    // Field 3 is `state`, field 4 `ppid` and field 22 `starttime`.
    let state = fields.next()?;
    let ppid = fields.next()?.parse().ok()?;
    let start_time = fields.nth(17)?.parse().ok()?;
    Some(ProcStat {
        ppid,
        start_time,
        exited: matches!(state, "Z" | "X"),
    })
}

#[cfg(target_os = "linux")]
fn proc_start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let stat = parse_proc_stat(&stat)?;
    (!stat.exited).then_some(stat.start_time)
}

#[cfg(target_os = "linux")]
pub fn current_process_id() -> ProcessId {
    let pid = std::process::id();
    ProcessId {
        pid,
        start_time: proc_start_time(pid).unwrap_or(0),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn current_process_id() -> ProcessId {
    ProcessId {
        pid: std::process::id(),
        start_time: 0,
    }
}

#[cfg(target_os = "linux")]
pub fn process_alive(process: ProcessId) -> bool {
    let Ok(pid) = libc::pid_t::try_from(process.pid) else {
        return false;
    };
    if pid <= 0 || process.start_time == 0 {
        return false;
    }
    // SAFETY: signal 0 only checks process existence/permission.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    proc_start_time(process.pid) == Some(process.start_time)
}

#[cfg(not(target_os = "linux"))]
pub fn process_alive(_process: ProcessId) -> bool {
    false
}

#[cfg(unix)]
mod runtime_store {
    use anyhow::{Context, Result, ensure};
    use std::{
        ffi::{CStr, CString},
        fs::File,
        io::{self, Read, Write},
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::{ffi::OsStrExt, fs::MetadataExt},
        },
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    const MAX_RUNTIME_BYTES: u64 = 256 * 1024;
    const SUBDIR: &CStr = c"wpe-gallery";
    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    pub struct RuntimeDir(OwnedFd);

    fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    fn verify_private_dir(fd: &OwnedFd, label: &str) -> Result<()> {
        // SAFETY: fstat writes to a valid stack stat buffer for an open fd.
        let stat = unsafe {
            let mut st = std::mem::zeroed::<libc::stat>();
            if libc::fstat(fd.as_raw_fd(), &mut st) != 0 {
                return Err(io::Error::last_os_error()).with_context(|| format!("fstat {label}"));
            }
            st
        };
        ensure!(
            (stat.st_mode & libc::S_IFMT) == libc::S_IFDIR,
            "{label} is not a directory"
        );
        ensure!(stat.st_uid == euid(), "{label} is not owned by this user");
        ensure!(
            (stat.st_mode & 0o077) == 0,
            "{label} permissions must be private (0700)"
        );
        Ok(())
    }

    impl RuntimeDir {
        pub fn open(create: bool) -> Result<Option<Self>> {
            let Some(base) = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
            else {
                return Ok(None);
            };
            Self::open_in(&base, create)
        }

        pub fn open_in(base: &Path, create: bool) -> Result<Option<Self>> {
            let trimmed = base.as_os_str().as_bytes();
            let trimmed = match trimmed.iter().rposition(|&b| b != b'/') {
                Some(end) => &trimmed[..=end],
                None => trimmed,
            };
            let base_c = CString::new(trimmed).context("runtime directory contains NUL")?;
            // SAFETY: valid NUL-terminated path; O_NOFOLLOW rejects symlinks at the leaf.
            let base_fd = unsafe {
                libc::open(
                    base_c.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if base_fd < 0 {
                return Err(io::Error::last_os_error()).context("open runtime directory");
            }
            // SAFETY: base_fd is a newly opened descriptor owned by us.
            let base_fd = unsafe { OwnedFd::from_raw_fd(base_fd) };
            verify_private_dir(&base_fd, "runtime directory")?;

            if create {
                // SAFETY: base_fd is a verified directory fd and SUBDIR is a valid C string.
                let rc = unsafe { libc::mkdirat(base_fd.as_raw_fd(), SUBDIR.as_ptr(), 0o700) };
                if rc != 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::AlreadyExists {
                        return Err(err).context("create wpe-gallery runtime directory");
                    }
                }
            }

            // SAFETY: openat relative to verified base_fd with O_NOFOLLOW | O_DIRECTORY.
            let sub_fd = unsafe {
                libc::openat(
                    base_fd.as_raw_fd(),
                    SUBDIR.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if sub_fd < 0 {
                let err = io::Error::last_os_error();
                if !create && err.kind() == io::ErrorKind::NotFound {
                    return Ok(None);
                }
                return Err(err).context("open wpe-gallery runtime directory");
            }
            // SAFETY: sub_fd is a newly opened descriptor owned by us.
            let sub_fd = unsafe { OwnedFd::from_raw_fd(sub_fd) };
            verify_private_dir(&sub_fd, "wpe-gallery runtime directory")?;
            Ok(Some(Self(sub_fd)))
        }

        pub fn open_regular(&self, name: &CStr) -> Result<Option<File>> {
            // SAFETY: O_NOFOLLOW rejects symlinks; O_NONBLOCK avoids blocking on FIFOs.
            let fd = unsafe {
                libc::openat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::NotFound {
                    return Ok(None);
                }
                return Err(err).context("open runtime status file");
            }
            // SAFETY: fd is a newly opened descriptor owned by File.
            let file = unsafe { File::from_raw_fd(fd) };
            let meta = file.metadata()?;
            ensure!(
                meta.is_file() && meta.uid() == euid(),
                "runtime status file must be a user-owned regular file"
            );
            Ok(Some(file))
        }

        pub fn read_bytes(&self, name: &CStr) -> Result<Option<Vec<u8>>> {
            let Some(file) = self.open_regular(name)? else {
                return Ok(None);
            };
            let mut bytes = Vec::new();
            file.take(MAX_RUNTIME_BYTES + 1).read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 <= MAX_RUNTIME_BYTES,
                "runtime status file exceeds limit"
            );
            Ok(Some(bytes))
        }

        pub fn write_atomic(&self, name: &CStr, bytes: &[u8]) -> Result<()> {
            ensure!(
                bytes.len() as u64 <= MAX_RUNTIME_BYTES,
                "Runtime file is too large."
            );
            let (tmp, mut file) = {
                let mut created = None;
                for _ in 0..16 {
                    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                    let tmp = CString::new(format!(".tmp-{}-{seq}", std::process::id())).unwrap();
                    // SAFETY: O_CREAT | O_EXCL | O_NOFOLLOW creates a fresh 0600 file in our verified dir.
                    let fd = unsafe {
                        libc::openat(
                            self.0.as_raw_fd(),
                            tmp.as_ptr(),
                            libc::O_WRONLY
                                | libc::O_CREAT
                                | libc::O_EXCL
                                | libc::O_NOFOLLOW
                                | libc::O_CLOEXEC,
                            0o600,
                        )
                    };
                    if fd >= 0 {
                        // SAFETY: fd is a newly opened descriptor owned by File.
                        created = Some((tmp, unsafe { File::from_raw_fd(fd) }));
                        break;
                    }
                    let err = io::Error::last_os_error();
                    if err.kind() != io::ErrorKind::AlreadyExists {
                        return Err(err).context("create temporary runtime file");
                    }
                }
                created.context("create unique temporary runtime file")?
            };
            if let Err(err) = file.write_all(bytes) {
                drop(file);
                self.remove(&tmp);
                return Err(err).context("write runtime file");
            }
            drop(file);
            // SAFETY: both names live inside the verified directory fd.
            if unsafe {
                libc::renameat(
                    self.0.as_raw_fd(),
                    tmp.as_ptr(),
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                let err = io::Error::last_os_error();
                self.remove(&tmp);
                return Err(err).context("rename runtime file");
            }
            Ok(())
        }

        pub fn remove(&self, name: &CStr) {
            // SAFETY: unlinkat inside our verified directory fd.
            unsafe {
                libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0);
            }
        }
    }
}

#[cfg(unix)]
const STATUS_FILE: &std::ffi::CStr = c"supervisor.json";
#[cfg(unix)]
const REQUEST_FILE: &std::ffi::CStr = c"request.json";
#[cfg(unix)]
const APPLY_RESULT_FILE: &std::ffi::CStr = c"apply-result.json";

#[cfg(unix)]
pub fn read_supervisor_status() -> Option<SupervisorStatus> {
    read_status(STATUS_FILE)
}

#[cfg(unix)]
fn read_status(name: &std::ffi::CStr) -> Option<SupervisorStatus> {
    let dir = runtime_store::RuntimeDir::open(false).ok()??;
    let bytes = dir.read_bytes(name).ok()??;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn read_apply_result(id: &str) -> Option<SupervisorStatus> {
    #[cfg(unix)]
    return read_status(APPLY_RESULT_FILE)
        .filter(|status| status.request_id.as_deref() == Some(id));
    #[cfg(not(unix))]
    {
        let _ = id;
        None
    }
}

#[cfg(not(unix))]
pub fn read_supervisor_status() -> Option<SupervisorStatus> {
    None
}

pub fn read_live_supervisor_status() -> Option<SupervisorStatus> {
    let status = read_supervisor_status()?;
    process_alive(status.process).then_some(status)
}

#[cfg(unix)]
pub(crate) fn write_apply_request(id: &str, expected: Option<RequestedApply>) -> Result<()> {
    #[cfg(target_os = "linux")]
    ensure!(
        read_apply_request().is_none(),
        "Another display Apply is already in progress."
    );
    let dir = runtime_store::RuntimeDir::open(true)?
        .context("The renderer runtime directory is unavailable.")?;
    let bytes = serde_json::to_vec(&ApplyRequest {
        id: id.into(),
        expected,
    })?;
    dir.write_atomic(REQUEST_FILE, &bytes)
}

#[cfg(not(unix))]
pub(crate) fn write_apply_request(_id: &str, _expected: Option<RequestedApply>) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
pub(crate) fn clear_apply_request_if(id: &str) {
    let Ok(Some(dir)) = runtime_store::RuntimeDir::open(false) else {
        return;
    };
    let Ok(Some(bytes)) = dir.read_bytes(REQUEST_FILE) else {
        return;
    };
    if serde_json::from_slice::<ApplyRequest>(&bytes).is_ok_and(|req| req.id == id) {
        dir.remove(REQUEST_FILE);
    }
    if read_apply_result(id).is_some() {
        dir.remove(APPLY_RESULT_FILE);
    }
}

#[cfg(not(unix))]
pub(crate) fn clear_apply_request_if(_id: &str) {}

#[cfg(target_os = "linux")]
pub(crate) fn read_apply_request() -> Option<ApplyRequest> {
    let dir = runtime_store::RuntimeDir::open(false).ok()??;
    read_apply_request_in(&dir)
}

#[cfg(target_os = "linux")]
fn read_apply_request_in(dir: &runtime_store::RuntimeDir) -> Option<ApplyRequest> {
    let bytes = dir.read_bytes(REQUEST_FILE).ok()??;
    let request: ApplyRequest = serde_json::from_slice(&bytes).ok()?;
    let current = match &request.expected {
        Some(RequestedApply::Automatic { permit, staged }) => {
            process_alive(staged.owner)
                && permit_name(permit)
                    .and_then(|name| dir.open_regular(&name).ok().flatten())
                    .is_some_and(|file| {
                        // Readers probe with shared locks so they cannot
                        // mistake another reader for the exclusive holder.
                        matches!(
                            file.try_lock_shared(),
                            Err(std::fs::TryLockError::WouldBlock)
                        )
                    })
        }
        Some(RequestedApply::Manual(staged)) => process_alive(staged.owner),
        None => true,
    };
    current.then_some(request)
}

#[cfg(target_os = "linux")]
pub(crate) fn write_supervisor_status(status: &SupervisorStatus) -> Result<()> {
    let Some(dir) = runtime_store::RuntimeDir::open(true)? else {
        return Ok(());
    };
    let bytes = serde_json::to_vec(status)?;
    if let Some(id) = status.request_id.as_deref()
        && status.state != SupervisorState::Starting
        && read_apply_request().is_some_and(|request| request.id == id)
        && read_apply_result(id).is_none()
    {
        dir.write_atomic(APPLY_RESULT_FILE, &bytes)?;
    }
    dir.write_atomic(STATUS_FILE, &bytes)
}

#[cfg(target_os = "linux")]
pub(crate) fn clear_supervisor_status() {
    if let Ok(Some(dir)) = runtime_store::RuntimeDir::open(false) {
        dir.remove(STATUS_FILE);
    }
}

fn previous_path() -> PathBuf {
    library::config_path().with_file_name("last-safe-assignments.json")
}
/// The output WPE_OUTPUT names: a display identity before a connector name, since a virtual
/// output may be named like a display; the first enabled output when unset.
fn legacy_output(outputs: &[Output], wanted: Option<String>) -> Option<Output> {
    let Some(name) = wanted else {
        return outputs.first().cloned();
    };
    let found = outputs
        .iter()
        .find(|o| o.identity.as_deref() == Some(&name))
        .or_else(|| outputs.iter().find(|o| o.name == name));
    Some(found.cloned().unwrap_or(Output {
        name,
        ..Default::default()
    }))
}
fn legacy(outputs: &[Output]) -> Result<Config> {
    let wanted = std::env::var("WPE_OUTPUT").ok().filter(|s| !s.is_empty());
    let output = legacy_output(outputs, wanted).context("no enabled output")?;
    let mut config = Config::default();
    config.insert(
        &output,
        Assignment {
            wallpaper_id: std::env::var("WPE_BG").unwrap_or_default(),
            ..Default::default()
        },
    );
    Ok(config)
}
struct Selection {
    selected: Config,
    paths: BTreeMap<String, PathBuf>,
    fallbacks: Config,
    projects: BTreeMap<String, VerifiedProject>,
}
/// Picks a verified wallpaper per enabled output and the connector each renders on.
///
/// Each output takes its identity entry, else its connector entry; when that wallpaper fails
/// verification only its last-safe entries (identity, then connector) are tried. The paths are
/// keyed by connector.
fn choose<F>(requested: &Config, previous: &Config, outputs: &[Output], mut verify: F) -> Selection
where
    F: FnMut(&str) -> Result<VerifiedProject>,
{
    let mut selected = Config::default();
    let mut paths = BTreeMap::new();
    let mut fallbacks = Config::default();
    let mut projects = BTreeMap::new();
    let mut verified = BTreeMap::new();
    let present = |key: &String| outputs.iter().any(|o| o.identity.as_ref() == Some(key));
    for key in requested.displays.keys().filter(|k| !present(k)) {
        eprintln!("wallpaperengine-start: {key}: not connected");
    }
    for key in requested.outputs.keys() {
        if !outputs.iter().any(|o| &o.name == key) {
            eprintln!("wallpaperengine-start: {key}: not connected");
        }
    }
    for output in outputs {
        let Some(wanted) = requested.get(output) else {
            continue;
        };
        let connector = &output.name;
        if connector.is_empty() || connector.starts_with('-') {
            eprintln!("wallpaperengine-start: invalid output name");
            continue;
        }
        let by_identity = output
            .identity
            .as_ref()
            .and_then(|i| previous.displays.get(i));
        let backup_candidates = [by_identity, previous.get_connector(output)];
        for (index, assignment) in std::iter::once(wanted)
            .chain(backup_candidates.into_iter().flatten())
            .enumerate()
        {
            let project = verified
                .entry(assignment.wallpaper_id.clone())
                .or_insert_with(|| {
                    verify(&assignment.wallpaper_id).map_err(|error| format!("{error:#}"))
                });
            let candidate = project
                .as_ref()
                .map_err(|error| anyhow::anyhow!("{error}"))
                .and_then(|project| {
                    ensure!(
                        assignment.properties.is_empty() || project.kind == "scene",
                        "Property overrides require a scene wallpaper."
                    );
                    let properties =
                        properties::normalize(&project.properties, &assignment.properties, true)?;
                    Ok((
                        project,
                        Assignment {
                            wallpaper_id: assignment.wallpaper_id.clone(),
                            properties,
                        },
                    ))
                });
            match candidate {
                Ok((project, assignment)) => {
                    if index > 0 {
                        eprintln!(
                            "wallpaperengine-start: {connector}: falling back to last safe assignment {}",
                            assignment.wallpaper_id
                        );
                        fallbacks.insert(output, assignment.clone());
                    }
                    selected.insert(output, assignment);
                    paths.insert(connector.clone(), project.path.clone());
                    projects.insert(connector.clone(), project.clone());
                    break;
                }
                Err(e) => eprintln!(
                    "wallpaperengine-start: {connector}: rejected {}: {e:#}",
                    assignment.wallpaper_id
                ),
            }
        }
    }
    Selection {
        selected,
        paths,
        fallbacks,
        projects,
    }
}
/// Keeps the last-safe entries of displays and connectors absent this launch.
fn keep_absent(selected: &mut Config, previous: &Config, outputs: &[Output]) {
    for (key, assignment) in &previous.displays {
        if !outputs.iter().any(|o| o.identity.as_ref() == Some(key)) {
            selected
                .displays
                .entry(key.clone())
                .or_insert_with(|| assignment.clone());
        }
    }
    for (key, assignment) in &previous.outputs {
        if !outputs.iter().any(|o| &o.name == key) {
            selected
                .outputs
                .entry(key.clone())
                .or_insert_with(|| assignment.clone());
        }
    }
}
#[derive(Clone)]
pub(crate) struct VerifiedProject {
    path: PathBuf,
    pub(crate) kind: String,
    pub(crate) properties: Arc<serde_json::Value>,
}

pub(crate) fn verify_runnable(id: &str) -> Result<VerifiedProject> {
    let path = safety::verify(id)?;
    let mut project =
        library::read_project_json(&path).with_context(|| format!("Workshop {id}"))?;
    if let Some(reason) = library::unsupported_reason(&project) {
        anyhow::bail!("Workshop {id}: {reason}");
    }
    let kind = project["type"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let properties = project
        .get_mut("general")
        .and_then(|general| general.get_mut("properties"))
        .map(serde_json::Value::take)
        .unwrap_or_default();
    Ok(VerifiedProject {
        path,
        kind,
        properties: Arc::new(properties),
    })
}

#[derive(Debug)]
struct PropertyPlanError(String);

impl fmt::Display for PropertyPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PropertyPlanError {}

#[derive(Debug)]
struct NoConnectedAssignments;

impl fmt::Display for NoConnectedAssignments {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Waiting for a display with a saved wallpaper assignment.")
    }
}

impl std::error::Error for NoConnectedAssignments {}

/// The renderer applies each flag to every project declaring the key. Check
/// raw key presence even for controls the UI cannot edit.
fn property_arguments(selection: &Selection, outputs: &[Output]) -> Result<Vec<String>> {
    let mut flags = BTreeMap::new();
    for source in outputs {
        let Some(assignment) = selection.selected.get_exact(source) else {
            continue;
        };
        let raw = &selection.projects[&source.name].properties;
        for (key, value) in &assignment.properties {
            if flags.contains_key(key) {
                continue;
            }
            let def = Definition::parse(key, &raw[key])
                .context("Missing validated property definition")?;
            let encoded = def.encode(value);
            for other in outputs.iter().filter(|o| o.name != source.name) {
                let Some(other_project) = selection.projects.get(&other.name) else {
                    continue;
                };
                let Some(other_value) = other_project.properties.get(key) else {
                    continue;
                };
                if other_value.is_object()
                    && (other_value["type"].is_null() || other_value["type"] == "group")
                {
                    continue;
                }
                let compatible = Definition::parse(key, other_value).is_some_and(|other_def| {
                    let other_assignment = selection
                        .selected
                        .get_exact(other)
                        .expect("selected output");
                    let effective = other_assignment
                        .properties
                        .get(key)
                        .unwrap_or(&other_def.default);
                    def.kind.compatible_with(&other_def.kind)
                        && other_def.encode(effective) == encoded
                });
                if !compatible {
                    return Err(PropertyPlanError(format!(
                        "Property {key} conflicts between {} and {}. The renderer uses process-wide overrides. Reset the override or use wallpapers with compatible settings.",
                        source.name, other.name
                    )).into());
                }
            }
            flags.insert(key, encoded);
        }
    }
    let mut args = Vec::new();
    for (key, value) in flags {
        args.extend(["--set-property".into(), format!("{key}={value}")]);
    }
    // One cap for the command line and another for the supervisor status, which can
    // include the selected configuration and a copy of its fallback entries.
    if args.iter().map(|arg: &String| arg.len() + 1).sum::<usize>() > 64 * 1024 {
        return Err(PropertyPlanError(
            "Combined wallpaper property arguments exceed 64 KiB.".into(),
        )
        .into());
    }
    if serde_json::to_vec(&selection.selected)?.len()
        + serde_json::to_vec(&selection.fallbacks)?.len()
        > 224 * 1024
    {
        return Err(
            PropertyPlanError("Combined wallpaper assignments are too large.".into()).into(),
        );
    }
    Ok(args)
}

fn load_previous() -> Config {
    library::load_config(&previous_path()).unwrap_or_else(|e| {
        eprintln!("wallpaperengine-start: cannot load last-safe assignments: {e:#}");
        Config::default()
    })
}

fn select_layout(
    requested: &Config,
    previous: &Config,
    outputs: &[Output],
    probe_span: impl FnOnce() -> Result<bool>,
    verify: impl FnMut(&str) -> Result<VerifiedProject>,
) -> Result<Selection> {
    let Some(group) = &requested.group else {
        return Ok(choose(requested, previous, outputs, verify));
    };
    let members = group.resolve(outputs)?;
    ensure!(
        members.iter().all(|output| output.lifetime.is_some()),
        "Cannot confirm the displays in this group."
    );
    if group.mode == GroupMode::Span {
        ensure!(
            probe_span()?,
            "The installed renderer does not support --screen-span."
        );
        ensure!(
            members.iter().all(|output| !output.name.contains(',')),
            "A display name cannot be used with --screen-span."
        );
    }
    let mut overlay = requested.clone();
    for output in &members {
        overlay.insert(output, group.assignment.clone());
    }
    let mut selection = choose(&overlay, previous, outputs, verify);
    for output in members {
        ensure!(
            selection
                .selected
                .get_exact(output)
                .is_some_and(|applied| applied.wallpaper_id == group.assignment.wallpaper_id)
                && selection.fallbacks.get_exact(output).is_none(),
            "The group wallpaper was rejected for {}.",
            output.label()
        );
    }
    selection.selected.group = Some(group.clone());
    Ok(selection)
}

fn layout_arguments(selection: &Selection, outputs: &[Output]) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut roots = selection.paths.clone();
    if let Some(group) = &selection.selected.group
        && group.mode == GroupMode::Span
    {
        let mut names = Vec::new();
        let mut path = None;
        for output in group.resolve(outputs)? {
            let member = roots.remove(&output.name).context("Missing span output")?;
            path = Some(member);
            names.push(output.name.as_str());
        }
        names.sort_unstable();
        args.extend([
            "--screen-span".into(),
            names.join(","),
            "--bg".into(),
            path.context("Missing span wallpaper")?
                .to_string_lossy()
                .into_owned(),
            "--scaling".into(),
            "fill".into(),
        ]);
    }
    for (output, path) in roots {
        args.extend([
            "--screen-root".into(),
            output,
            "--bg".into(),
            path.to_string_lossy().into_owned(),
            "--scaling".into(),
            "fill".into(),
        ]);
    }
    Ok(args)
}

pub(crate) struct LaunchPlan {
    pub args: Vec<String>,
    pub selected: Config,
    pub fallbacks: Config,
    #[cfg(target_os = "linux")]
    pub has_web: bool,
    previous: Config,
    outputs: Vec<Output>,
}
impl LaunchPlan {
    fn confirm_expected(&self, expected: &Config) -> Result<()> {
        for (wanted, selected, fallbacks) in [
            (
                &expected.displays,
                &self.selected.displays,
                &self.fallbacks.displays,
            ),
            (
                &expected.outputs,
                &self.selected.outputs,
                &self.fallbacks.outputs,
            ),
        ] {
            for (key, assignment) in wanted {
                // Selection validates and normalizes the requested properties,
                // including values that have since become the project's defaults.
                if !selected
                    .get(key)
                    .is_some_and(|applied| applied.wallpaper_id == assignment.wallpaper_id)
                    || fallbacks.contains_key(key)
                {
                    return Err(PropertyPlanError(format!(
                        "Display {key} changed or its assignment was rejected before the renderer started."
                    )).into());
                }
            }
        }
        Ok(())
    }

    fn confirm_request(&self, expected: &ExpectedApply) -> Result<()> {
        ensure!(
            self.selected.group == expected.assignments.group,
            "The requested display layout could not be prepared."
        );
        let mut assignments = Config::default();
        for target in &expected.targets {
            ensure!(
                self.outputs
                    .iter()
                    .any(|output| output.same_endpoint(target)),
                "Display {} changed before the renderer started.",
                target.label()
            );
            let wanted = expected
                .assignments
                .effective(target)
                .context("Missing requested assignment")?;
            assignments.insert(target, wanted.clone());
        }
        self.confirm_expected(&assignments)
    }

    #[cfg(target_os = "linux")]
    fn targets(&self) -> Vec<Output> {
        self.outputs
            .iter()
            .filter(|output| self.selected.get_exact(output).is_some())
            .cloned()
            .collect()
    }

    fn last_safe(&self) -> Config {
        let mut selected = self.selected.clone();
        if let Some(group) = &selected.group
            && let Ok(members) = group.resolve(&self.outputs)
        {
            for output in members {
                if let Some(key) = &output.identity {
                    selected.displays.remove(key);
                    if let Some(assignment) = self.previous.displays.get(key) {
                        selected.displays.insert(key.clone(), assignment.clone());
                    }
                }
                selected.outputs.remove(&output.name);
                if let Some(assignment) = self.previous.outputs.get(&output.name) {
                    selected
                        .outputs
                        .insert(output.name.clone(), assignment.clone());
                }
            }
        }
        keep_absent(&mut selected, &self.previous, &self.outputs);
        selected
    }

    pub fn record_last_safe(&self) -> Result<()> {
        library::write_config(&previous_path(), &self.last_safe())
    }
}
/// Apply targets carry the display server they were listed on. A service started
/// without the gallery's session variables would otherwise report every display
/// as changed.
fn same_session(targets: &[Output], x11: bool) -> Result<()> {
    let Some(listed_on_x11) = targets
        .iter()
        .find_map(|target| Some(target.lifetime.as_ref()?.x11.is_some()))
    else {
        return Ok(());
    };
    ensure!(
        listed_on_x11 == x11,
        "The wallpaper service is not running in the gallery's {} session. Import {} into the systemd user manager and restart linux-wallpaperengine.service.",
        if listed_on_x11 { "X11" } else { "Wayland" },
        if listed_on_x11 {
            "DISPLAY, XAUTHORITY and XDG_SESSION_TYPE (set to x11)"
        } else {
            "WAYLAND_DISPLAY and XDG_SESSION_TYPE (set to wayland)"
        }
    );
    Ok(())
}

pub(crate) fn plan(expected: Option<&ExpectedApply>, launching: bool) -> Result<LaunchPlan> {
    if let Some(expected) = expected {
        // First: a service outside the session cannot list displays, and every
        // later check would report that instead of the cause.
        same_session(&expected.targets, crate::backend::session_is_x11())?;
        expected.validate_config()?;
    }
    let previous = load_previous();
    let discovered = crate::backend::discover();
    let requested = if let Some(expected) = expected {
        Ok(expected.assignments.clone())
    } else if library::config_path().exists() {
        library::load_config(&library::config_path())
    } else {
        legacy(discovered.as_deref().unwrap_or_default())
    };
    let requested = requested.unwrap_or_else(|e| {
        eprintln!(
            "wallpaperengine-start: cannot load requested assignments: {e:#}; trying last safe"
        );
        previous.clone()
    });
    let display_discovery_failed = discovered.is_none();
    let outputs = discovered.unwrap_or_else(|| {
        // Without discovery (no compositor reachable) only connector entries can be placed,
        // as before identities existed; the renderer itself rejects unknown connectors.
        eprintln!(
            "wallpaperengine-start: cannot list outputs; using assignment keys as connectors"
        );
        requested
            .outputs
            .keys()
            .map(|key| Output {
                name: key.clone(),
                ..Default::default()
            })
            .collect()
    });
    if requested.group.is_some() && outputs.iter().all(|output| output.lifetime.is_none()) {
        return Err(NoConnectedAssignments.into());
    }
    if expected.is_none()
        && !display_discovery_failed
        && !requested.is_empty()
        && !outputs.iter().any(|output| requested.get(output).is_some())
        && requested
            .group
            .as_ref()
            .is_none_or(|group| group.resolve(&outputs).is_err())
    {
        return Err(NoConnectedAssignments.into());
    }
    ensure!(!outputs.is_empty(), "no enabled output");
    let prepare = |requested: &Config| {
        let selection = select_layout(
            requested,
            &previous,
            &outputs,
            || {
                if launching {
                    playback::Capabilities::probe().map(|support| support.screen_span)
                } else {
                    Ok(true)
                }
            },
            verify_runnable,
        )?;
        let properties = property_arguments(&selection, &outputs)?;
        Ok::<_, anyhow::Error>((selection, properties))
    };
    let result = match prepare(&requested) {
        Err(error) if expected.is_none() && requested.group.is_some() => {
            eprintln!("wallpaperengine-start: display group inactive: {error:#}");
            let mut independent = requested.clone();
            independent.group = None;
            prepare(&independent)
        }
        result => result,
    };
    let (selection, property_args) = match result {
        Ok(plan) => plan,
        Err(error)
            if expected.is_none() && error.is::<PropertyPlanError>() && !previous.is_empty() =>
        {
            let mut fallback = choose(&previous, &Config::default(), &outputs, verify_runnable);
            if fallback.selected.is_empty() {
                return Err(error);
            }
            fallback.fallbacks = fallback.selected.clone();
            let args = property_arguments(&fallback, &outputs).map_err(|_| error)?;
            eprintln!(
                "wallpaperengine-start: property conflict; using the revalidated last-safe assignments"
            );
            (fallback, args)
        }
        Err(error) => return Err(error),
    };
    #[cfg(target_os = "linux")]
    let has_web = selection
        .projects
        .values()
        .any(|p| p.kind.eq_ignore_ascii_case("web"));
    let layout_args = layout_arguments(&selection, &outputs)?;
    let Selection {
        selected,
        fallbacks,
        ..
    } = selection;
    if launching && display_discovery_failed && (expected.is_some() || selected.has_properties()) {
        return Err(PropertyPlanError(
            "Cannot confirm connected displays for wallpaper properties.".into(),
        )
        .into());
    }
    let mut plan = LaunchPlan {
        args: Vec::new(),
        selected,
        fallbacks,
        #[cfg(target_os = "linux")]
        has_web,
        previous,
        outputs,
    };
    if let Some(expected) = expected {
        plan.confirm_request(expected)?;
    }
    ensure!(
        !plan.selected.is_empty(),
        "no reviewed-safe, hash-matching assignment; renderer not started"
    );
    plan.args.push(compat::DEFAULT_RENDERER_PATH.into());
    plan.args.extend(playback::launch_arguments(launching)?);
    plan.args.extend(["--scaling".into(), "fill".into()]);
    plan.args.extend(layout_args);
    plan.args.extend(property_args);
    Ok(plan)
}
pub fn arguments() -> Result<Vec<String>> {
    Ok(plan(None, false)?.args)
}
/// Runs the renderer under the make-before-break supervisor (see `supervisor`).
pub fn launch() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        supervisor::launch()
    }
    #[cfg(not(target_os = "linux"))]
    {
        anyhow::bail!("Linux renderer launch is unsupported on this platform")
    }
}
/// Helpers for tests that run programs they write.
#[cfg(all(test, unix))]
pub(crate) mod test_support {
    use std::{io::Write, path::Path, process::Stdio};

    /// Writes an executable through a child process, so this multithreaded
    /// test process never holds it open for writing. A child that another
    /// test forks shares every open descriptor until it execs, and running
    /// a file still open for writing fails with "Text file busy".
    pub(crate) fn write_executable(path: &Path, contents: &str) {
        let mut writer = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 700 \"$1\"", "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(contents.as_bytes())
            .unwrap();
        let output = writer.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "writing {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(id: &str) -> Assignment {
        Assignment {
            wallpaper_id: id.into(),
            ..Default::default()
        }
    }
    fn by_connector(key: &str, id: &str) -> Config {
        Config {
            outputs: BTreeMap::from([(key.into(), entry(id))]),
            ..Default::default()
        }
    }
    fn by_display(key: &str, id: &str) -> Config {
        Config {
            displays: BTreeMap::from([(key.into(), entry(id))]),
            ..Default::default()
        }
    }
    fn output(name: &str, identity: Option<&str>) -> Output {
        Output {
            name: name.into(),
            identity: identity.map(Into::into),
            ..Default::default()
        }
    }
    fn at(id: &str) -> Result<VerifiedProject> {
        Ok(VerifiedProject {
            path: PathBuf::from(format!("/fixture/{id}")),
            kind: "scene".into(),
            properties: Arc::new(serde_json::Value::Null),
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stopped_automatic_request_expires_before_reload_returns() {
        let runtime = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap();
        let dir = runtime_store::RuntimeDir::open_in(runtime.path(), true)
            .unwrap()
            .unwrap();
        let path = runtime.path().join("assignments.json");
        let before = by_connector("DP-1", "111");
        library::write_config(&path, &before).unwrap();
        let permit = ApplyPermit::test_at(runtime.path()).unwrap();
        let key = permit.key();
        let request = ApplyRequest {
            id: "fixture".into(),
            expected: Some(RequestedApply::Automatic {
                permit: key.token.clone(),
                staged: ExpectedApply {
                    assignments: by_connector("DP-1", "222"),
                    targets: vec![output("DP-1", None)],
                    owner: current_process_id(),
                    config_path: path.clone(),
                    original_revision: config_revision(Some(&before)).unwrap(),
                },
            }),
        };
        let bytes = serde_json::to_vec(&request).unwrap();
        // Old launchers expect the assignment payload directly under "expected".
        assert!(
            serde_json::from_value::<ExpectedApply>(
                serde_json::to_value(&request.expected).unwrap()
            )
            .is_err()
        );
        dir.write_atomic(REQUEST_FILE, &bytes).unwrap();
        assert_eq!(read_apply_request_in(&dir), Some(request));
        use std::os::unix::fs::PermissionsExt as _;
        let runtime_subdir = runtime.path().join("wpe-gallery");
        let marker = permit_name(&key.token).unwrap();
        std::fs::set_permissions(&runtime_subdir, std::fs::Permissions::from_mode(0o500)).unwrap();
        drop(permit); // No worker or reload result has cleared the request.
        std::fs::set_permissions(&runtime_subdir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Even on runners that can unlink from a read-only directory, exercise
        // the supervisor with a stale marker on disk.
        if dir.read_bytes(&marker).unwrap().is_none() {
            dir.write_atomic(&marker, b"").unwrap();
        }
        assert!(key.cancelled());
        let _lock = library::lock_config(&path).unwrap();
        assert!(dir.read_bytes(REQUEST_FILE).unwrap().is_some());
        assert!(read_apply_request_in(&dir).is_none());
        assert_eq!(library::load_config(&path).unwrap(), before);
    }

    /// Issue #26: a child that another thread forked keeps a copy of every
    /// descriptor until it execs, and with it any flock on them. Dropping a
    /// permit must still free it at once.
    #[test]
    fn a_dropped_permit_is_free_while_a_child_is_starting() {
        use std::os::{
            fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
            unix::{fs::PermissionsExt as _, process::CommandExt as _},
        };
        let pipe = || {
            let mut fds = [0; 2];
            assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
            fds.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
        };
        let [forked_read, forked_write] = pipe();
        let [go_read, go_write] = pipe();
        // Lets the child exec even if an assertion below fails first.
        struct Go(OwnedFd);
        impl Drop for Go {
            fn drop(&mut self) {
                unsafe { libc::write(self.0.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
            }
        }
        let go = Go(go_write);
        let runtime = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let dir = runtime_store::RuntimeDir::open_in(runtime.path(), true)
            .unwrap()
            .unwrap();
        let permit = ApplyPermit::test_at(runtime.path()).unwrap();
        let marker = permit_name(&permit.key().token).unwrap();
        // Opened before the drop unlinks the marker, so only the lock tells
        // whether the permit is live.
        let probe = dir.open_regular(&marker).unwrap().unwrap();
        let (forked, go_raw) = (forked_write.as_raw_fd(), go_read.as_raw_fd());
        let mut command = std::process::Command::new("/bin/true");
        // SAFETY: the hook only calls async-signal-safe write and read.
        unsafe {
            command.pre_exec(move || {
                let mut byte = 0u8;
                libc::write(forked, (&raw const byte).cast(), 1);
                libc::read(go_raw, (&raw mut byte).cast(), 1);
                Ok(())
            });
        }
        let starting = std::thread::spawn(move || {
            let status = command.status();
            // Ends the wait below if the fork itself failed.
            drop(forked_write);
            drop(go_read);
            status
        });
        let mut byte = 0u8;
        assert_eq!(
            unsafe { libc::read(forked_read.as_raw_fd(), (&raw mut byte).cast(), 1) },
            1,
            "the child never started"
        );
        // The child now holds the permit's descriptor.
        drop(permit);
        let free = probe.try_lock_shared().is_ok();
        drop(go);
        assert!(starting.join().unwrap().unwrap().success());
        assert!(free, "a starting child kept the dropped permit locked");
    }

    #[test]
    fn grouped_launch_uses_the_exact_members_and_requires_span_support() {
        let outputs: Vec<_> = ["THIRD", "SECOND", "FIRST"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| Output {
                lifetime: Some(crate::backend::OutputLifetime {
                    socket: (1, 2),
                    global: i as u32,
                    x11: None,
                }),
                ..output(name, None)
            })
            .collect();
        let mut requested = by_connector("THIRD", "789");
        requested.group = Some(library::DisplayGroup {
            mode: GroupMode::Span,
            members: outputs[1..].iter().map(Output::key).collect(),
            connector_identities: Default::default(),
            assignment: entry("123"),
        });
        let previous = Config::default();
        assert!(select_layout(&requested, &previous, &outputs, || Ok(false), at).is_err());
        assert!(select_layout(&requested, &previous, &outputs[..2], || Ok(true), at).is_err());
        let span = select_layout(&requested, &previous, &outputs, || Ok(true), at).unwrap();
        assert_eq!(
            layout_arguments(&span, &outputs).unwrap(),
            [
                "--screen-span",
                "FIRST,SECOND",
                "--bg",
                "/fixture/123",
                "--scaling",
                "fill",
                "--screen-root",
                "THIRD",
                "--bg",
                "/fixture/789",
                "--scaling",
                "fill",
            ]
        );
        requested.group.as_mut().unwrap().mode = GroupMode::Clone;
        let clone = select_layout(
            &requested,
            &previous,
            &outputs,
            || panic!("clone needs no span probe"),
            at,
        )
        .unwrap();
        let args = layout_arguments(&clone, &outputs).unwrap();
        assert_eq!(args.iter().filter(|arg| *arg == "--screen-root").count(), 3);
        assert_eq!(args.iter().filter(|arg| *arg == "/fixture/123").count(), 2);
    }

    #[test]
    fn apply_names_a_session_mismatch_between_gallery_and_service() {
        let listed = |x11: bool| Output {
            lifetime: Some(crate::backend::OutputLifetime {
                socket: (1, 2),
                global: 1,
                x11: x11.then_some(crate::backend::X11Area {
                    rect: [0, 0, 10, 10],
                    root: [10, 10],
                }),
            }),
            ..output("DP-1", None)
        };
        assert!(same_session(&[listed(true)], true).is_ok());
        assert!(same_session(&[listed(false)], false).is_ok());
        assert!(same_session(&[output("DP-1", None)], true).is_ok());
        let error = same_session(&[listed(true)], false)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("X11 session") && error.contains("XDG_SESSION_TYPE (set to x11)"),
            "{error}"
        );
        let error = same_session(&[listed(false)], true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Wayland session"), "{error}");
        // A service without the session variables cannot list any display:
        // the mismatch must still be what Apply reports.
        if !crate::backend::session_is_x11() {
            let expected = ExpectedApply {
                assignments: by_connector("DP-1", "42"),
                targets: vec![listed(true)],
                owner: current_process_id(),
                config_path: "/nonexistent/assignments.json".into(),
                original_revision: None,
            };
            let error = plan(Some(&expected), true).err().unwrap().to_string();
            assert!(error.contains("X11 session"), "{error}");
        }
    }

    #[test]
    fn promoting_a_group_preserves_a_connected_legacy_connector_backup() {
        let mut display = output("DP-1", Some("Acme View 42"));
        display.serial = "42".into();
        let second = output("DP-2", None);
        let mut selected = by_display("Acme View 42", "222");
        selected.insert(&second, entry("222"));
        selected.group = Some(library::DisplayGroup {
            mode: GroupMode::Clone,
            members: [display.key(), second.key()].into(),
            connector_identities: Default::default(),
            assignment: entry("222"),
        });
        let plan = LaunchPlan {
            args: Vec::new(),
            selected,
            fallbacks: Config::default(),
            #[cfg(target_os = "linux")]
            has_web: false,
            previous: by_connector("DP-1", "111"),
            outputs: vec![display, second],
        };
        let last_safe = plan.last_safe();
        assert_eq!(last_safe.outputs.get("DP-1"), Some(&entry("111")));
        assert!(last_safe.displays.is_empty());
        assert_eq!(last_safe.group, plan.selected.group);
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn plans_one_verification_for_shared_wallpapers_and_requires_all_apply_targets() {
        let first = output("TEST-1", None);
        let second = output("TEST-2", Some("Display serial"));
        let outputs = [first.clone(), second.clone()];
        let mut requested = by_connector("TEST-1", "123");
        requested.insert(&second, entry("123"));
        let mut verifications = 0;
        let selection = choose(&requested, &Config::default(), &outputs, |id| {
            verifications += 1;
            at(id)
        });
        assert_eq!(verifications, 1);
        let mut plan = LaunchPlan {
            args: Vec::new(),
            selected: selection.selected,
            fallbacks: selection.fallbacks,
            has_web: false,
            previous: Config::default(),
            outputs: outputs.to_vec(),
        };
        assert!(plan.confirm_expected(&requested).is_ok());
        plan.selected.displays.clear();
        assert!(
            plan.confirm_expected(&requested)
                .unwrap_err()
                .is::<PropertyPlanError>()
        );
    }

    const DISPLAY: &str = "Acme Vista AC1";
    #[test]
    fn revalidates_fallback_and_stops_if_both_unsafe() {
        let outputs = [output("TEST-1", None)];
        let (requested, previous) = (by_connector("TEST-1", "456"), by_connector("TEST-1", "123"));
        let selection = choose(&requested, &previous, &outputs, |id| {
            ensure!(id == "123", "unreviewed");
            at(id)
        });
        assert_eq!(selection.selected.outputs["TEST-1"].wallpaper_id, "123");
        assert_eq!(selection.fallbacks.outputs["TEST-1"].wallpaper_id, "123");
        let selection = choose(&requested, &previous, &outputs, |_| {
            anyhow::bail!("changed after review")
        });
        assert!(selection.selected.is_empty());
    }
    #[test]
    fn display_entries_follow_the_display_to_its_new_connector() {
        let outputs = [output("DP-6", Some(DISPLAY))];
        let selection = choose(
            &by_display(DISPLAY, "123"),
            &Config::default(),
            &outputs,
            at,
        );
        assert_eq!(selection.paths["DP-6"], PathBuf::from("/fixture/123"));
        assert_eq!(
            selection.selected.displays.keys().collect::<Vec<_>>(),
            [DISPLAY]
        );
        assert!(selection.fallbacks.is_empty());
    }
    #[test]
    fn display_entry_wins_over_a_stale_connector_entry() {
        let outputs = [output("DP-6", Some(DISPLAY))];
        let mut requested = by_connector("DP-6", "111");
        requested.displays = by_display(DISPLAY, "222").displays;
        requested
            .outputs
            .extend(by_connector("DP-3", "333").outputs);
        let selection = choose(&requested, &Config::default(), &outputs, at);
        assert_eq!(selection.paths.len(), 1);
        assert_eq!(selection.paths["DP-6"], PathBuf::from("/fixture/222"));
        // A rejected display entry falls back to last safe, never to the stale connector entry.
        let selection = choose(&requested, &Config::default(), &outputs, |id| {
            ensure!(id != "222", "unreviewed");
            at(id)
        });
        assert!(selection.paths.is_empty() && selection.selected.is_empty());
    }
    #[test]
    fn connector_overrides_do_not_follow_a_new_display_identity() {
        let displays = [output("DP-6", Some(DISPLAY))];
        let mut previous = by_connector("DP-6", "123");
        previous
            .outputs
            .get_mut("DP-6")
            .unwrap()
            .properties
            .insert("visible".into(), serde_json::json!(true));
        let plan = choose(&previous, &Config::default(), &displays, at);
        assert!(plan.selected.is_empty());
        let plan = choose(&by_display(DISPLAY, "456"), &previous, &displays, |_| {
            anyhow::bail!("not reviewed")
        });
        assert!(plan.selected.is_empty());
    }

    #[test]
    fn a_rejected_display_backup_still_tries_the_connector_backup() {
        let outputs = [output("DP-6", Some(DISPLAY))];
        let mut previous = by_display(DISPLAY, "789");
        previous.outputs = by_connector("DP-6", "123").outputs;
        let selection = choose(&by_display(DISPLAY, "456"), &previous, &outputs, |id| {
            ensure!(id == "123", "unreviewed");
            at(id)
        });
        assert_eq!(selection.selected.displays[DISPLAY].wallpaper_id, "123");
        assert_eq!(selection.fallbacks.displays[DISPLAY].wallpaper_id, "123");
    }
    #[test]
    fn a_connector_named_like_a_display_never_takes_its_entry() {
        // A niri virtual output may be named anything; without an identity it only matches
        // connector entries.
        let outputs = [output(DISPLAY, None)];
        let selection = choose(
            &by_display(DISPLAY, "123"),
            &Config::default(),
            &outputs,
            at,
        );
        assert!(selection.paths.is_empty() && selection.selected.is_empty());
    }
    #[test]
    fn recording_keeps_absent_displays_backups() {
        let outputs = [output("DP-6", Some(DISPLAY))];
        let mut selected = by_display(DISPLAY, "123");
        let mut previous = by_display(DISPLAY, "999");
        previous
            .displays
            .extend(by_display("Dell U2720Q X", "456").displays);
        previous.outputs = by_connector("DP-3", "789").outputs;
        keep_absent(&mut selected, &previous, &outputs);
        assert_eq!(selected.displays[DISPLAY].wallpaper_id, "123");
        assert_eq!(selected.displays["Dell U2720Q X"].wallpaper_id, "456");
        assert_eq!(selected.outputs["DP-3"].wallpaper_id, "789");
    }
    #[test]
    fn wpe_output_prefers_a_display_identity_over_a_connector_name() {
        let outputs = [output(DISPLAY, None), output("DP-6", Some(DISPLAY))];
        let pick = |name: &str| legacy_output(&outputs, Some(name.into())).unwrap().name;
        assert_eq!(pick(DISPLAY), "DP-6");
        assert_eq!(pick("DP-6"), "DP-6");
        assert_eq!(legacy_output(&outputs, None).unwrap().name, DISPLAY);
    }
    #[cfg(unix)]
    #[test]
    fn runtime_store_enforces_private_dir_regular_files_and_no_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("run");
        std::fs::create_dir(&base).unwrap();

        // Loose permissions on XDG_RUNTIME_DIR are rejected.
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(runtime_store::RuntimeDir::open_in(&base, true).is_err());

        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = runtime_store::RuntimeDir::open_in(&base, true)
            .unwrap()
            .unwrap();
        dir.write_atomic(STATUS_FILE, br#"{"ok":true}"#).unwrap();
        assert_eq!(
            dir.read_bytes(STATUS_FILE).unwrap().as_deref(),
            Some(br#"{"ok":true}"#.as_slice())
        );

        // Symlinked status file is rejected.
        let sub = base.join("wpe-gallery");
        let outside = temp.path().join("outside");
        std::fs::write(&outside, b"{}").unwrap();
        std::fs::remove_file(sub.join("supervisor.json")).unwrap();
        std::os::unix::fs::symlink(&outside, sub.join("supervisor.json")).unwrap();
        assert!(dir.read_bytes(STATUS_FILE).is_err());

        // FIFO status file is rejected immediately without blocking.
        std::fs::remove_file(sub.join("supervisor.json")).unwrap();
        let fifo = std::ffi::CString::new(sub.join("supervisor.json").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(dir.read_bytes(STATUS_FILE).is_err());

        // Symlinked XDG_RUNTIME_DIR (even with a trailing slash) is rejected.
        let linked_base = temp.path().join("linked-run");
        std::os::unix::fs::symlink(&base, &linked_base).unwrap();
        assert!(runtime_store::RuntimeDir::open_in(&linked_base, false).is_err());
        let linked_base_slash = PathBuf::from(format!("{}/", linked_base.display()));
        assert!(runtime_store::RuntimeDir::open_in(&linked_base_slash, false).is_err());

        // Symlinked wpe-gallery subdir is rejected.
        std::fs::remove_dir_all(&sub).unwrap();
        let other = temp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&other, &sub).unwrap();
        assert!(runtime_store::RuntimeDir::open_in(&base, false).is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn process_identity_detects_mismatched_start_time() {
        let me = current_process_id();
        assert!(process_alive(me));
        assert!(!process_alive(ProcessId {
            pid: me.pid,
            start_time: me.start_time.wrapping_add(1),
        }));
    }
}
