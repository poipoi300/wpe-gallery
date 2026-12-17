use crate::{
    backend::Output,
    library::{self, Assignment, Config},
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
pub mod compat;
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
    pub expected: Option<ExpectedApply>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedApply {
    pub assignments: Config,
    pub require_readiness: bool,
}

static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn new_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{seq}", std::process::id())
}

#[cfg(target_os = "linux")]
fn proc_start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(')')?.1.trim_start();
    let mut fields = after.split_ascii_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X") {
        return None;
    }
    // Field 3 is `state` (already consumed); field 22 is `starttime`.
    fields.nth(18)?.parse().ok()
}

#[cfg(target_os = "linux")]
pub fn current_process_id() -> ProcessId {
    let pid = std::process::id();
    ProcessId {
        pid,
        start_time: proc_start_time(pid).unwrap_or(0),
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

        pub fn read_bytes(&self, name: &CStr) -> Result<Option<Vec<u8>>> {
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
pub fn read_supervisor_status() -> Option<SupervisorStatus> {
    let dir = runtime_store::RuntimeDir::open(false).ok()??;
    let bytes = dir.read_bytes(STATUS_FILE).ok()??;
    serde_json::from_slice(&bytes).ok()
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
pub(crate) fn write_apply_request(id: &str, expected: Option<ExpectedApply>) -> Result<()> {
    let dir = runtime_store::RuntimeDir::open(true)?
        .context("The renderer runtime directory is unavailable.")?;
    let bytes = serde_json::to_vec(&ApplyRequest {
        id: id.into(),
        expected,
    })?;
    dir.write_atomic(REQUEST_FILE, &bytes)
}

#[cfg(not(unix))]
pub(crate) fn write_apply_request(_id: &str, _expected: Option<ExpectedApply>) -> Result<()> {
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
}

#[cfg(not(unix))]
pub(crate) fn clear_apply_request_if(_id: &str) {}

#[cfg(target_os = "linux")]
pub(crate) fn take_apply_request() -> Option<ApplyRequest> {
    let dir = runtime_store::RuntimeDir::open(false).ok()??;
    let bytes = dir.read_bytes(REQUEST_FILE).ok()??;
    let req: ApplyRequest = serde_json::from_slice(&bytes).ok()?;
    dir.remove(REQUEST_FILE);
    Some(req)
}

#[cfg(target_os = "linux")]
pub(crate) fn write_supervisor_status(status: &SupervisorStatus) -> Result<()> {
    let Some(dir) = runtime_store::RuntimeDir::open(true)? else {
        return Ok(());
    };
    let bytes = serde_json::to_vec(status)?;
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

pub(crate) fn preflight_properties(
    requested: &Config,
    outputs: &[Output],
    targets: &[Output],
    assignment: &Assignment,
    verified: &VerifiedProject,
) -> Result<()> {
    let selection = choose(requested, &load_previous(), outputs, |id| {
        if id == assignment.wallpaper_id {
            Ok(verified.clone())
        } else {
            verify_runnable(id)
        }
    });
    property_arguments(&selection, outputs)?;
    for target in targets {
        ensure!(
            selection.selected.get_exact(target) == Some(assignment)
                && selection.fallbacks.get_exact(target).is_none(),
            "Wallpaper properties were rejected for {}. Check that the display is connected and that the wallpaper and files are available.",
            target.label()
        );
    }
    Ok(())
}

pub(crate) fn last_safe_has_properties() -> bool {
    let Ok(previous) = library::load_config(&previous_path()) else {
        return false;
    };
    previous.has_properties()
}

fn load_previous() -> Config {
    library::load_config(&previous_path()).unwrap_or_else(|e| {
        eprintln!("wallpaperengine-start: cannot load last-safe assignments: {e:#}");
        Config::default()
    })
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
                if selected.get(key) != Some(assignment) || fallbacks.contains_key(key) {
                    return Err(PropertyPlanError(format!(
                        "Display {key} changed or its assignment was rejected before the renderer started."
                    )).into());
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn targets(&self) -> Vec<Output> {
        self.outputs
            .iter()
            .filter(|output| self.selected.get_exact(output).is_some())
            .cloned()
            .collect()
    }

    pub fn record_last_safe(&self) -> Result<()> {
        let mut selected = self.selected.clone();
        keep_absent(&mut selected, &self.previous, &self.outputs);
        library::write_config(&previous_path(), &selected)
    }
}
pub(crate) fn plan(expected: Option<&Config>, launching: bool) -> Result<LaunchPlan> {
    let previous = load_previous();
    let discovered = crate::backend::discover();
    let requested = if library::config_path().exists() {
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
    ensure!(!outputs.is_empty(), "no enabled output");
    let mut selection = choose(&requested, &previous, &outputs, verify_runnable);
    let property_args = match property_arguments(&selection, &outputs) {
        Ok(args) => args,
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
            selection = fallback;
            args
        }
        Err(error) => return Err(error),
    };
    #[cfg(target_os = "linux")]
    let has_web = selection
        .projects
        .values()
        .any(|p| p.kind.eq_ignore_ascii_case("web"));
    let Selection {
        selected,
        paths,
        fallbacks,
        ..
    } = selection;
    let fps = std::env::var("WPE_FPS").unwrap_or("30".into());
    ensure!(
        fps.parse::<u32>().is_ok_and(|n| (1..=1000).contains(&n)),
        "WPE_FPS must be 1..1000"
    );
    let mut args = vec![
        compat::DEFAULT_RENDERER_PATH.into(),
        "--silent".into(),
        "--fps".into(),
        fps,
        "--fullscreen-pause-only-active".into(),
        "--fullscreen-pause-ignore-appid".into(),
        crate::APP_ID.into(),
        "--scaling".into(),
        "fill".into(),
    ];

    for (output, path) in paths {
        args.extend([
            "--screen-root".into(),
            output,
            "--bg".into(),
            path.to_string_lossy().into_owned(),
            "--scaling".into(),
            "fill".into(),
        ]);
    }
    args.extend(property_args);
    if launching && display_discovery_failed && (expected.is_some() || selected.has_properties()) {
        return Err(PropertyPlanError(
            "Cannot confirm connected displays for wallpaper properties.".into(),
        )
        .into());
    }
    let plan = LaunchPlan {
        args,
        selected,
        fallbacks,
        #[cfg(target_os = "linux")]
        has_web,
        previous,
        outputs,
    };
    if let Some(expected) = expected {
        plan.confirm_expected(expected)?;
    }
    ensure!(
        !plan.selected.is_empty(),
        "no reviewed-safe, hash-matching assignment; renderer not started"
    );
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
