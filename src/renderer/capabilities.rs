//! Renderer gaps the gallery explains in the inspector (#8).
//!
//! Each gap is reported only while evidence ties it to the installed
//! renderer, so a fixed renderer stops showing the notice without a gallery
//! release:
//!
//! - Cursor events: SceneScript cursor callbacks never run. The probe reads
//!   the renderer's own files: the tested build names `cursorLeftDown` and
//!   none of the documented cursor events. A build that names any of them is
//!   taken as fixed.
//! - Mono audio, the still audio vortex and a button state that never reads
//!   pressed (`input.cursorLeftDown`): nothing in the files shows these, so
//!   they are reported only for package builds of the commits they were
//!   found on, [`TESTED_AFFECTED_COMMITS`]. Any other build is unknown and
//!   gets no notice until someone re-tests it and adds its commit.
//!
//! Everything here reads files without running the renderer.

use super::compat;
use crate::media::CURSOR_EVENTS;
use serde::Serialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
};

/// Upstream commits whose package builds were shown to capture sound in mono,
/// keep audio-driven vortex particles still and never report the left button
/// pressed to scripts (VALIDATION.md, issue #8).
pub const TESTED_AFFECTED_COMMITS: &[&str] = &["a0ddce58"];

pub const PACKAGE_DB: &str = "/var/lib/pacman/local";
const CURSOR_ANCHOR: &[u8] = b"cursorLeftDown\0";
const CHUNK: usize = 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_DESC_BYTES: u64 = 64 * 1024;
const MAX_FILES_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PACKAGES: usize = 100_000;

/// Gaps confirmed for the installed renderer. The default confirms none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RendererGaps {
    /// SceneScript cursor callbacks never run.
    pub cursor_events: bool,
    /// The package version of a tested build with the audio and button
    /// gaps of [`TESTED_AFFECTED_COMMITS`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tested_build: Option<String>,
}

pub fn probe_default() -> RendererGaps {
    probe(
        Path::new(compat::DEFAULT_RENDERER_PATH),
        Path::new(PACKAGE_DB),
    )
}

/// Probes the renderer at `renderer_path`, checking package ownership in the
/// pacman database at `package_db`.
pub fn probe(renderer_path: &Path, package_db: &Path) -> RendererGaps {
    let images = compat::renderer_images(renderer_path);
    RendererGaps {
        cursor_events: cursor_gap(&images) == Some(true),
        // The helper library holds the renderer's code when there is one.
        tested_build: images
            .last()
            .and_then(|owned| tested_build(package_db, owned)),
    }
}

/// `Some(true)` when the images show the cursor gap, `Some(false)` when one
/// names a documented cursor event, `None` when it cannot be told.
fn cursor_gap(images: &[PathBuf]) -> Option<bool> {
    let events: Vec<Vec<u8>> = CURSOR_EVENTS
        .iter()
        .map(|event| [event.as_bytes(), b"\0"].concat())
        .collect();
    let needles: Vec<&[u8]> = std::iter::once(CURSOR_ANCHOR)
        .chain(events.iter().map(Vec::as_slice))
        .collect();
    let (mut anchor, mut fixed) = (false, false);
    for image in images {
        let found = find_markers(image, &needles, CHUNK).ok()?;
        anchor |= found[0];
        fixed |= found[1..].iter().any(|&found| found);
    }
    if fixed {
        Some(false)
    } else {
        anchor.then_some(true)
    }
}

/// Which of `needles` occur in the file, read in `chunk`-sized pieces.
fn find_markers(path: &Path, needles: &[&[u8]], chunk: usize) -> std::io::Result<Vec<bool>> {
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "file too large");
    let mut file = compat::open_regular_file(path)?;
    if file.metadata()?.len() > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    // Keep enough of each piece to find a needle that spans the next.
    let keep = needles.iter().map(|needle| needle.len()).max().unwrap_or(1) - 1;
    let mut found = vec![false; needles.len()];
    let mut window = Vec::with_capacity(keep + chunk);
    let mut piece = vec![0; chunk.max(1)];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut piece)?;
        if read == 0 {
            return Ok(found);
        }
        total += read as u64;
        if total > MAX_IMAGE_BYTES {
            return Err(too_large());
        }
        window.extend_from_slice(&piece[..read]);
        for (needle, found) in needles.iter().zip(&mut found) {
            *found = *found || contains(&window, needle);
        }
        window.drain(..window.len().saturating_sub(keep));
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    let mut at = 0;
    while let Some(offset) = haystack[at..].iter().position(|&byte| byte == first) {
        let start = at + offset + 1;
        if haystack[start..].starts_with(rest) {
            return true;
        }
        at = start;
    }
    false
}

/// The package version when exactly one `linux-wallpaperengine*` package owns
/// `owned`, is a git build of a tested commit, and the file is unchanged
/// since it was installed.
fn tested_build(package_db: &Path, owned: &Path) -> Option<String> {
    tested_build_within(package_db, owned, MAX_PACKAGES)
}

/// [`tested_build`], unknown past `limit` database entries rather than
/// deciding from whichever entries the directory listed first.
fn tested_build_within(package_db: &Path, owned: &Path, limit: usize) -> Option<String> {
    // The database lists paths without the leading slash.
    let relative = owned.to_str()?.strip_prefix('/')?;
    let mut owner = None;
    for (index, entry) in std::fs::read_dir(package_db).ok()?.enumerate() {
        if index >= limit {
            return None;
        }
        let entry = entry.ok()?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("linux-wallpaperengine"))
        {
            continue;
        }
        let files = read_text(&entry.path().join("files"), MAX_FILES_BYTES)?;
        if files.lines().any(|line| line == relative) && owner.replace(entry.path()).is_some() {
            return None;
        }
    }
    let desc = read_text(&owner?.join("desc"), MAX_DESC_BYTES)?;
    let version = field(&desc, "%VERSION%")?;
    let installed: u64 = field(&desc, "%INSTALLDATE%")?.parse().ok()?;
    let commit = git_commit(version)?;
    TESTED_AFFECTED_COMMITS
        .iter()
        .any(|tested| tested.starts_with(commit) || commit.starts_with(tested))
        .then_some(())?;
    let modified = std::fs::metadata(owned)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    (modified <= installed).then(|| version.to_owned())
}

fn read_text(path: &Path, limit: u64) -> Option<String> {
    let file = compat::open_regular_file(path).ok()?;
    String::from_utf8(compat::read_bounded(file, limit).ok()?).ok()
}

/// The single value under `key` in a pacman `desc` file.
fn field<'a>(desc: &'a str, key: &str) -> Option<&'a str> {
    let mut lines = desc.lines();
    let mut value = None;
    while let Some(line) = lines.next() {
        if line == key {
            let next = lines.next().filter(|next| !next.is_empty())?;
            if value.is_some_and(|value| value != next) {
                return None;
            }
            value = Some(next);
        }
    }
    value
}

/// The commit in a VCS package version such as `r643.a0ddce58-2`.
fn git_commit(version: &str) -> Option<&str> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let (count, rest) = version.strip_prefix('r')?.split_once('.')?;
    let (commit, release) = rest.split_once('-')?;
    let release = match release.split_once('.') {
        Some((major, minor)) => digits(major) && digits(minor),
        None => digits(release),
    };
    (digits(count)
        && release
        && (7..=40).contains(&commit.len())
        && commit
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(commit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer::compat::tests::synthetic_elf64;
    use std::fs;

    const TESTED: &str = "r643.a0ddce58-2";

    fn image(dir: &Path, name: &str, strings: &[&[u8]]) -> PathBuf {
        let path = dir.join(name);
        let mut bytes = b"\x7fELF-not-parsed\0".to_vec();
        for string in strings {
            bytes.extend_from_slice(string);
            bytes.push(0);
        }
        fs::write(&path, bytes).unwrap();
        path
    }

    /// A wrapper, executable and helper laid out like the Arch package.
    fn renderer(root: &Path, helper_strings: &[&[u8]]) -> PathBuf {
        let opt = root.join("opt/linux-wallpaperengine");
        fs::create_dir_all(&opt).unwrap();
        fs::write(
            opt.join("linux-wallpaperengine"),
            synthetic_elf64(
                &["liblinux-wallpaperengine-lib.so", "libc.so.6"],
                Some("$ORIGIN"),
            ),
        )
        .unwrap();
        let mut helper = synthetic_elf64(&["libc.so.6"], None);
        for string in helper_strings {
            helper.extend_from_slice(string);
            helper.push(0);
        }
        fs::write(opt.join("liblinux-wallpaperengine-lib.so"), helper).unwrap();
        let wrapper = root.join("linux-wallpaperengine");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/bash\ncd {}\nexec ./linux-wallpaperengine \"$@\"\n",
                opt.display()
            ),
        )
        .unwrap();
        wrapper
    }

    /// A pacman package entry owning `owned`.
    fn package(db: &Path, name: &str, version: &str, installed: i64, owned: &[&Path]) {
        let dir = db.join(format!("{name}-{version}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("desc"),
            format!(
                "%NAME%\n{name}\n\n%VERSION%\n{version}\n\n%BASE%\n{name}\n\n%INSTALLDATE%\n{installed}\n\n%SIZE%\n1\n\n"
            ),
        )
        .unwrap();
        let files: String = owned
            .iter()
            .map(|path| format!("{}\n", path.to_str().unwrap().trim_start_matches('/')))
            .collect();
        fs::write(dir.join("files"), format!("%FILES%\n{files}\n")).unwrap();
    }

    fn mtime(path: &Path) -> i64 {
        fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[test]
    fn the_tested_build_shows_every_gap() {
        let dir = tempfile::tempdir().unwrap();
        let wrapper = renderer(dir.path(), &[b"cursorLeftDown", b"cursorScreenPosition"]);
        let images = compat::renderer_images(&wrapper);
        assert_eq!(images.len(), 2, "{images:?}");
        let db = dir.path().join("db");
        package(
            &db,
            "linux-wallpaperengine-git",
            TESTED,
            mtime(&images[1]) + 60,
            &[&images[0], &images[1]],
        );
        assert_eq!(
            probe(&wrapper, &db),
            RendererGaps {
                cursor_events: true,
                tested_build: Some(TESTED.into()),
            }
        );
    }

    #[test]
    fn a_documented_cursor_event_means_fixed() {
        for event in CURSOR_EVENTS {
            let dir = tempfile::tempdir().unwrap();
            let wrapper = renderer(dir.path(), &[b"cursorLeftDown", event.as_bytes()]);
            assert!(
                !probe(&wrapper, &dir.path().join("db")).cursor_events,
                "{event}"
            );
        }
        // In the executable rather than the helper.
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a", &[b"cursorLeftDown"]);
        let b = image(dir.path(), "b", &[b"cursorMove"]);
        assert_eq!(cursor_gap(&[b, a]), Some(false));
    }

    #[test]
    fn similar_names_are_not_cursor_events() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(
            dir.path(),
            "a",
            &[
                b"cursorLeftDown",
                b"cursorUpdate",
                b"cursorMoved",
                b"CursorDown",
            ],
        );
        assert_eq!(cursor_gap(&[a]), Some(true));
    }

    #[test]
    fn without_the_anchor_the_cursor_gap_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a", &[b"cursorScreenPosition"]);
        assert_eq!(cursor_gap(&[a]), None);
        assert_eq!(cursor_gap(&[]), None);
        let wrapper = renderer(dir.path(), &[b"cursorScreenPosition"]);
        assert!(!probe(&wrapper, &dir.path().join("db")).cursor_events);
    }

    #[test]
    fn an_unreadable_image_makes_the_cursor_gap_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a", &[b"cursorLeftDown"]);
        assert_eq!(cursor_gap(&[a.clone(), dir.path().join("missing")]), None);
        assert_eq!(cursor_gap(&[a.clone(), dir.path().to_path_buf()]), None);
        let big = dir.path().join("big");
        fs::File::create(&big)
            .unwrap()
            .set_len(MAX_IMAGE_BYTES + 1)
            .unwrap();
        assert_eq!(cursor_gap(&[a, big]), None);
    }

    #[test]
    fn markers_split_across_chunks_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("split");
        let needle: &[u8] = b"cursorLeftDown\0";
        for offset in 0..needle.len() {
            let mut bytes = vec![b'x'; 64 - offset];
            bytes.extend_from_slice(needle);
            bytes.extend_from_slice(&[b'y'; 50]);
            fs::write(&path, &bytes).unwrap();
            for chunk in [1, 7, 16, 64, 4096] {
                assert_eq!(
                    find_markers(&path, &[needle, b"absent\0"], chunk).unwrap(),
                    [true, false],
                    "offset {offset} chunk {chunk}"
                );
            }
        }
    }

    #[test]
    fn audio_gaps_need_a_tested_commit() {
        let dir = tempfile::tempdir().unwrap();
        let lib = image(dir.path(), "lib.so", &[]);
        let installed = mtime(&lib) + 60;
        for (version, expected) in [
            (TESTED, true),
            ("r643.a0ddce5-1", true),
            ("r700.a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe-1", true),
            ("r644.b1c2d3e4-1", false),
            ("r643.a0ddce-1", false),
            ("0.6.1-1", false),
            ("1:r643.a0ddce58-2", false),
            ("r643.a0ddce58", false),
            ("r643.A0DDCE58-2", false),
        ] {
            let db = dir.path().join(format!("db-{version}"));
            package(
                &db,
                "linux-wallpaperengine-git",
                version,
                installed,
                &[&lib],
            );
            assert_eq!(tested_build(&db, &lib).is_some(), expected, "{version}");
        }
    }

    #[test]
    fn audio_gaps_need_one_unchanged_owner() {
        let dir = tempfile::tempdir().unwrap();
        let lib = image(dir.path(), "lib.so", &[]);
        let other = image(dir.path(), "other.so", &[]);
        let installed = mtime(&lib) + 60;

        // No database, or no package owns the file.
        assert_eq!(tested_build(&dir.path().join("missing"), &lib), None);
        let db = dir.path().join("none");
        package(
            &db,
            "linux-wallpaperengine-git",
            TESTED,
            installed,
            &[&other],
        );
        assert_eq!(tested_build(&db, &lib), None);

        // Two packages claim it.
        let db = dir.path().join("two");
        package(&db, "linux-wallpaperengine-git", TESTED, installed, &[&lib]);
        package(&db, "linux-wallpaperengine", TESTED, installed, &[&lib]);
        assert_eq!(tested_build(&db, &lib), None);

        // Another package's ownership doesn't count.
        let db = dir.path().join("foreign");
        package(&db, "wallpaper-tools", TESTED, installed, &[&lib]);
        assert_eq!(tested_build(&db, &lib), None);

        // The file changed after the package was installed.
        let db = dir.path().join("rebuilt");
        package(
            &db,
            "linux-wallpaperengine-git",
            TESTED,
            mtime(&lib) - 60,
            &[&lib],
        );
        assert_eq!(tested_build(&db, &lib), None);

        // A path that only shares a prefix.
        let db = dir.path().join("prefix");
        let longer = PathBuf::from(format!("{}.1", lib.display()));
        package(
            &db,
            "linux-wallpaperengine-git",
            TESTED,
            installed,
            &[&longer],
        );
        assert_eq!(tested_build(&db, &lib), None);
    }

    #[test]
    fn malformed_package_entries_are_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let lib = image(dir.path(), "lib.so", &[]);
        let installed = mtime(&lib) + 60;
        let owned = format!(
            "%FILES%\n{}\n",
            lib.to_str().unwrap().trim_start_matches('/')
        );
        for desc in [
            String::new(),
            format!("%VERSION%\n{TESTED}\n"),
            format!("%INSTALLDATE%\n{installed}\n"),
            format!("%VERSION%\n\n%INSTALLDATE%\n{installed}\n"),
            format!("%VERSION%\n{TESTED}\n\n%INSTALLDATE%\nsoon\n"),
            format!("%VERSION%\n{TESTED}\n\n%INSTALLDATE%\n-5\n"),
            format!(
                "%VERSION%\n{TESTED}\n\n%VERSION%\nr644.b1c2d3e4-1\n\n%INSTALLDATE%\n{installed}\n"
            ),
            format!(
                "%VERSION%\n{TESTED}\n\n%INSTALLDATE%\n{installed}\n\n%DESC%\n{}\n",
                "x".repeat(MAX_DESC_BYTES as usize)
            ),
        ] {
            let db = dir.path().join("db");
            let package = db.join("linux-wallpaperengine-git-x");
            fs::create_dir_all(&package).unwrap();
            fs::write(package.join("desc"), &desc).unwrap();
            fs::write(package.join("files"), &owned).unwrap();
            assert_eq!(tested_build(&db, &lib), None, "{desc:.80}");
            fs::remove_dir_all(&db).unwrap();
        }
        // The same entry within the size limit works, as a control.
        let db = dir.path().join("db");
        let entry = db.join("linux-wallpaperengine-git-x");
        fs::create_dir_all(&entry).unwrap();
        fs::write(
            entry.join("desc"),
            format!("%VERSION%\n{TESTED}\n\n%INSTALLDATE%\n{installed}\n\n%DESC%\nshort\n"),
        )
        .unwrap();
        fs::write(entry.join("files"), &owned).unwrap();
        assert_eq!(tested_build(&db, &lib), Some(TESTED.into()));
        fs::remove_dir_all(&db).unwrap();
        // A well-formed entry works, as a control.
        let db = dir.path().join("db");
        package(&db, "linux-wallpaperengine-git", TESTED, installed, &[&lib]);
        assert_eq!(tested_build(&db, &lib), Some(TESTED.into()));
    }

    #[test]
    fn too_many_database_entries_are_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let lib = image(dir.path(), "lib.so", &[]);
        let db = dir.path().join("db");
        package(
            &db,
            "linux-wallpaperengine-git",
            TESTED,
            mtime(&lib) + 60,
            &[&lib],
        );
        package(&db, "zlib", "1.3-1", 1, &[]);
        assert_eq!(tested_build_within(&db, &lib, 2), Some(TESTED.into()));
        package(&db, "zstd", "1.5-1", 1, &[]);
        assert_eq!(tested_build_within(&db, &lib, 2), None);
    }

    #[test]
    fn a_missing_renderer_confirms_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            probe(&dir.path().join("missing"), &dir.path().join("db")),
            RendererGaps::default()
        );
    }
}
