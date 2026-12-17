#![cfg(target_os = "linux")]
//! Launches use `/bin/sh` with a script argument, so no freshly written file
//! is ever executed directly (which can fail with "text file busy" while
//! other tests fork).

use std::{fs, path::Path, time::Duration};
use wpe_gallery::editor::{Launched, launch};

const LONG: Duration = Duration::from_secs(30);

fn stub(dir: &Path, body: &str) -> Vec<String> {
    let script = dir.join("stub.sh");
    fs::write(&script, body).unwrap();
    vec!["/bin/sh".into(), script.to_str().unwrap().into()]
}

#[test]
fn passes_the_target_as_one_literal_argument() {
    let scratch = tempfile::tempdir().unwrap();
    let log = scratch.path().join("argv");
    let mut argv = stub(
        scratch.path(),
        "log=$1; shift; printf '%s\\0' \"$@\" > \"$log\"\n",
    );
    argv.push(log.to_str().unwrap().into());
    argv.push("--flag with space".into());
    let target = scratch.path().join("a b $HOME ; * ' \" \\ \n end");
    fs::write(&target, b"").unwrap();
    assert_eq!(launch(&argv, &target, LONG).unwrap(), Launched::Exited);
    let mut expected = b"--flag with space\0".to_vec();
    expected.extend_from_slice(target.as_os_str().as_encoded_bytes());
    expected.push(0);
    assert_eq!(fs::read(log).unwrap(), expected);
}

#[test]
fn reports_a_failed_exit_with_the_end_of_stderr() {
    let scratch = tempfile::tempdir().unwrap();
    // A megabyte of stderr must not block the tool, and only its end is shown.
    let argv = stub(
        scratch.path(),
        "head -c 1048576 /dev/zero | tr '\\0' x >&2\necho >&2\necho 'MARKER: cannot open' >&2\nexit 3\n",
    );
    let error = launch(&argv, scratch.path(), LONG).unwrap_err().to_string();
    assert!(
        error.starts_with("/bin/sh exited with status 3\n"),
        "{error}"
    );
    assert!(error.ends_with("MARKER: cannot open"), "{error}");
    assert!(error.len() < 8192);
}

#[test]
fn reports_a_missing_program_by_name() {
    let error = launch(
        &["/nonexistent/wpe-test-editor".into()],
        Path::new("/"),
        LONG,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("/nonexistent/wpe-test-editor was not found"),
        "{error}"
    );
}

#[test]
fn leaves_a_running_editor_in_its_own_process_group() {
    let scratch = tempfile::tempdir().unwrap();
    let pid_file = scratch.path().join("pid");
    let mut argv = stub(
        scratch.path(),
        "echo $$ > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exec sleep 30\n",
    );
    argv.push(pid_file.to_str().unwrap().into());
    assert_eq!(
        launch(&argv, scratch.path(), Duration::from_millis(300)).unwrap(),
        Launched::Running
    );
    let mut pid = None;
    for _ in 0..250 {
        if let Ok(text) = fs::read_to_string(&pid_file) {
            pid = text.trim().parse::<libc::pid_t>().ok();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = pid.expect("stub wrote its pid");
    let group = unsafe { libc::getpgid(pid) };
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    assert_eq!(group, pid);
}

#[test]
fn standard_error_is_not_a_pipe() {
    // A pipe would kill a tool that outlives the gallery with SIGPIPE.
    let scratch = tempfile::tempdir().unwrap();
    let argv = stub(scratch.path(), "[ -p /dev/stderr ] && exit 9\nexit 0\n");
    assert_eq!(
        launch(&argv, scratch.path(), LONG).unwrap(),
        Launched::Exited
    );
}
