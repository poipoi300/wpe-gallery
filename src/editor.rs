//! Opens local project files in the user's own tools. The command runs from
//! an argument list, never a shell, with the target as its last argument.
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{self, Read, Seek, SeekFrom},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const DEFAULT_COMMAND: &str = "xdg-open";
/// How long a launch may take to fail before it counts as started.
pub const LAUNCH_WINDOW: Duration = Duration::from_secs(2);
const MAX_COMMAND: usize = 4096;
const MAX_STDERR: usize = 4096;
const POLL: Duration = Duration::from_millis(20);

/// Splits a command line into arguments. Spaces separate arguments; single
/// quotes keep text literally; double quotes and backslashes escape as in a
/// POSIX shell. Nothing is expanded: `$HOME`, `~` and `*` stay as written.
pub fn parse(command: &str) -> Result<Vec<String>> {
    ensure!(
        command.len() <= MAX_COMMAND,
        "The editor command is longer than 4096 characters"
    );
    ensure!(
        !command.chars().any(char::is_control),
        "The editor command must be one line without control characters"
    );
    let mut args = Vec::new();
    let mut current: Option<String> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' => {
                args.extend(current.take());
            }
            '\'' => {
                let arg = current.get_or_insert_with(String::new);
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => arg.push(c),
                        None => bail!("Close the single quote in the editor command"),
                    }
                }
            }
            '"' => {
                let arg = current.get_or_insert_with(String::new);
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c @ ('"' | '\\' | '$' | '`')) => arg.push(c),
                            Some(c) => {
                                arg.push('\\');
                                arg.push(c);
                            }
                            None => bail!("Close the double quote in the editor command"),
                        },
                        Some(c) => arg.push(c),
                        None => bail!("Close the double quote in the editor command"),
                    }
                }
            }
            '\\' => match chars.next() {
                Some(c) => current.get_or_insert_with(String::new).push(c),
                None => bail!("The editor command ends with a backslash"),
            },
            c => current.get_or_insert_with(String::new).push(c),
        }
    }
    args.extend(current);
    let Some(program) = args.first() else {
        bail!("Enter an editor command, such as {DEFAULT_COMMAND}")
    };
    ensure!(
        !program.is_empty(),
        "The editor command needs a program name"
    );
    ensure!(
        !program.contains('/') || program.starts_with('/'),
        "Use a program name or a full path starting with / for the editor command"
    );
    if let Some(code) = args.iter().find(|arg| desktop_field(arg)) {
        bail!(
            "Remove {code} from the editor command. The file or folder is always added as the last argument."
        );
    }
    Ok(args)
}

/// Desktop-entry field codes such as `%f`, which this launcher never fills in.
fn desktop_field(arg: &str) -> bool {
    matches!(
        arg,
        "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%i" | "%c" | "%k"
    )
}

/// What the program had done when the launch window ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launched {
    /// Still running; it is reaped in the background when it exits.
    Running,
    /// Exited successfully, as `xdg-open` does after handing the file over.
    Exited,
}

/// Starts `argv` with `target` appended and waits up to `window` for an
/// early failure. Spawn errors, a non-zero exit and death by signal are
/// errors that include the end of the program's standard error.
pub fn launch(argv: &[String], target: &Path, window: Duration) -> Result<Launched> {
    let (program, args) = argv.split_first().context("Enter an editor command")?;
    // An unlinked file, not a pipe: a tool that outlives the gallery would
    // otherwise get SIGPIPE on its next error message after the gallery exits.
    let mut stderr = tempfile::tempfile().context("Create a file for the editor's errors")?;
    let mut child = Command::new(program)
        .args(args)
        .arg(target)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr.try_clone()?)
        // A separate group keeps the editor out of the gallery's job control
        // signals; the gallery never signals it.
        .process_group(0)
        .spawn()
        .map_err(|error| spawn_error(program, error))?;
    let deadline = Instant::now() + window;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            // Reap it whenever it exits so it never lingers as a zombie.
            thread::spawn(move || child.wait());
            return Ok(Launched::Running);
        }
        thread::sleep(POLL);
    };
    if status.success() {
        return Ok(Launched::Exited);
    }
    let tail = read_tail(&mut stderr)?;
    let reason = match status.code() {
        Some(code) => exit_reason(program, code),
        None => {
            use std::os::unix::process::ExitStatusExt;
            format!(
                "{program} was stopped by signal {}",
                status.signal().unwrap_or_default()
            )
        }
    };
    let tail = last_lines(&tail, 3);
    if tail.is_empty() {
        bail!("{reason}")
    }
    bail!("{reason}\n{tail}")
}

fn spawn_error(program: &str, error: io::Error) -> anyhow::Error {
    match error.kind() {
        io::ErrorKind::NotFound => anyhow::anyhow!(
            "{program} was not found. Set the editor command to an installed program or its full path."
        ),
        io::ErrorKind::PermissionDenied => {
            anyhow::anyhow!("{program} cannot be run. Check that it is an executable program.")
        }
        _ => anyhow::Error::new(error).context(format!("Cannot start {program}")),
    }
}

fn exit_reason(program: &str, code: i32) -> String {
    let xdg_open = Path::new(program)
        .file_name()
        .is_some_and(|name| name == "xdg-open");
    match (xdg_open, code) {
        (true, 2) => "xdg-open could not find the file".to_owned(),
        (true, 3) => "No application is set to open this type of file".to_owned(),
        (true, 4) => "The application chosen by xdg-open failed to open it".to_owned(),
        _ => format!("{program} exited with status {code}"),
    }
}

/// The last few kilobytes of what the tool wrote to standard error.
fn read_tail(file: &mut std::fs::File) -> Result<String> {
    let length = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_STDERR as u64)))?;
    let mut tail = Vec::new();
    file.take(MAX_STDERR as u64).read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail).into_owned())
}

fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_a_shell_without_expanding() {
        let ok = [
            ("xdg-open", vec!["xdg-open"]),
            ("  code   --new-window ", vec!["code", "--new-window"]),
            ("'/opt/My Editor/run' -a", vec!["/opt/My Editor/run", "-a"]),
            (r#"ed "a \"b\" \\ \x""#, vec!["ed", r#"a "b" \ \x"#]),
            ("ed a''b ''", vec!["ed", "ab", ""]),
            (r"ed a\ b", vec!["ed", "a b"]),
            ("ed $HOME ~ * ;", vec!["ed", "$HOME", "~", "*", ";"]),
        ];
        for (command, args) in ok {
            assert_eq!(parse(command).unwrap(), args, "{command:?}");
        }
        for command in [
            "",
            "   ",
            "''",
            "ed 'open",
            "ed \"open",
            "ed \\",
            "bin/ed",
            "./ed",
            "ed %f",
            "ed\tfile",
            "ed\nfile",
        ] {
            assert!(parse(command).is_err(), "{command:?}");
        }
        assert!(parse(&"x".repeat(MAX_COMMAND + 1)).is_err());
    }

    #[test]
    fn explains_xdg_open_failures() {
        assert_eq!(
            exit_reason("/usr/bin/xdg-open", 3),
            "No application is set to open this type of file"
        );
        assert_eq!(
            exit_reason("xdg-open", 2),
            "xdg-open could not find the file"
        );
        assert_eq!(exit_reason("code", 3), "code exited with status 3");
    }

    #[test]
    fn keeps_the_end_of_long_errors() {
        assert_eq!(last_lines("a\n\nb\nc\nd\n", 3), "b\nc\nd");
        let mut file = tempfile::tempfile().unwrap();
        io::Write::write_all(&mut file, &[b'x'; 10_000]).unwrap();
        assert_eq!(read_tail(&mut file).unwrap().len(), MAX_STDERR);
    }
}
