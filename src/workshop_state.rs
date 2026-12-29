//! Steam's local download record for Wallpaper Engine Workshop items,
//! `steamapps/workshop/appworkshop_431960.acf` in each library folder.
//!
//! Only installed items' times and manifest IDs, and the newest time and
//! manifest Steam knows of, are read; each item yields just a date and
//! whether an update is waiting. Every other value, including the account
//! that subscribed, is dropped as it is read, so nothing here can carry it
//! into the gallery, its output or its errors.

use std::{cmp::Ordering, collections::HashMap, path::Path};

/// Steam's record of one installed Workshop item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItemRecord {
    /// When the installed version was published on the Workshop, in Unix
    /// seconds.
    pub installed_updated: Option<i64>,
    /// Expected total byte size on disk from `WorkshopItemsInstalled`.
    pub installed_size: Option<u64>,
    /// Installed Workshop manifest ID from `WorkshopItemsInstalled`.
    pub installed_manifest: Option<u64>,
    /// Steam knows of a newer version than the installed one.
    pub update_waiting: bool,
}

/// Why a download record was not used. It carries nothing from the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManifestError {
    Unreadable,
    TooLarge,
    Malformed,
    WrongApp,
}

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOKEN: usize = 4096;
const MAX_DEPTH: usize = 8;
const MAX_ITEMS: usize = 200_000;
/// The start of the year 3000: later times are not plausible.
const MAX_TIME: u64 = 32_503_680_000;
const APP_ID: &str = "431960";

/// Reads `steamapps`'s record. `None` when it is missing or unusable.
pub fn read_steamapps(steamapps: &Path) -> Option<HashMap<u64, ItemRecord>> {
    read_file(&steamapps.join("workshop/appworkshop_431960.acf")).ok()
}

/// Reads `root`'s record. `None` when it is missing or unusable.
pub fn read(root: &Path) -> Option<HashMap<u64, ItemRecord>> {
    read_steamapps(&root.join("steamapps"))
}

fn read_file(path: &Path) -> Result<HashMap<u64, ItemRecord>, ManifestError> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| ManifestError::Unreadable)?;
    let meta = file.metadata().map_err(|_| ManifestError::Unreadable)?;
    if !meta.is_file() {
        return Err(ManifestError::Unreadable);
    }
    if meta.len() > MAX_BYTES {
        return Err(ManifestError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ManifestError::Unreadable)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ManifestError::TooLarge);
    }
    parse(&bytes)
}

enum Token {
    Text(String),
    Open,
    Close,
}

/// Steam's KeyValues text: quoted strings, braces and `//` comments. A
/// backslash keeps the next character, as in `library::vdf_paths`.
struct Lexer<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Lexer<'_> {
    fn next(&mut self) -> Result<Option<Token>, ManifestError> {
        loop {
            match self.bytes.get(self.at) {
                None => return Ok(None),
                Some(byte) if byte.is_ascii_whitespace() => self.at += 1,
                Some(b'/') if self.bytes.get(self.at + 1) == Some(&b'/') => {
                    while self.bytes.get(self.at).is_some_and(|&byte| byte != b'\n') {
                        self.at += 1;
                    }
                }
                Some(b'{') => {
                    self.at += 1;
                    return Ok(Some(Token::Open));
                }
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Some(Token::Close));
                }
                Some(b'"') => {
                    self.at += 1;
                    let mut text = Vec::new();
                    loop {
                        let byte = *self.bytes.get(self.at).ok_or(ManifestError::Malformed)?;
                        self.at += 1;
                        match byte {
                            b'"' => break,
                            b'\\' => {
                                text.push(
                                    *self.bytes.get(self.at).ok_or(ManifestError::Malformed)?,
                                );
                                self.at += 1;
                            }
                            byte => text.push(byte),
                        }
                        if text.len() > MAX_TOKEN {
                            return Err(ManifestError::Malformed);
                        }
                    }
                    let text = String::from_utf8(text).map_err(|_| ManifestError::Malformed)?;
                    return Ok(Some(Token::Text(text)));
                }
                Some(_) => return Err(ManifestError::Malformed),
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Installed,
    Details,
    Other,
}

/// One value as read; a second, different value makes the item unknown.
#[derive(Default)]
struct Field<T>(Option<Option<T>>);

impl<T: PartialEq> Field<T> {
    fn set(&mut self, value: Option<T>, conflict: &mut bool) {
        match &self.0 {
            Some(old) if *old != value => *conflict = true,
            Some(_) => {}
            None => self.0 = Some(value),
        }
    }

    fn get(self) -> Option<T> {
        self.0.flatten()
    }
}

#[derive(Default)]
struct Item {
    installed: bool,
    conflict: bool,
    updated: Field<i64>,
    size: Field<u64>,
    manifest: Field<u64>,
    latest_updated: Field<i64>,
    latest_manifest: Field<u64>,
}

fn number(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// Item IDs and manifest IDs; Steam writes 0 for an unknown one.
fn nonzero(text: &str) -> Option<u64> {
    number(text).filter(|&id| id != 0)
}

fn time(text: &str) -> Option<i64> {
    number(text)
        .filter(|&time| (1..=MAX_TIME).contains(&time))
        .map(|time| time as i64)
}

fn parse(bytes: &[u8]) -> Result<HashMap<u64, ItemRecord>, ManifestError> {
    let mut lexer = Lexer { bytes, at: 0 };
    match lexer.next()? {
        Some(Token::Text(root)) if root.eq_ignore_ascii_case("AppWorkshop") => {}
        _ => return Err(ManifestError::Malformed),
    }
    if !matches!(lexer.next()?, Some(Token::Open)) {
        return Err(ManifestError::Malformed);
    }
    // Open blocks below the root: the section, then the item.
    let mut path: Vec<(Section, Option<u64>)> = Vec::new();
    let mut app = None;
    let mut items: HashMap<u64, Item> = HashMap::new();
    loop {
        match lexer.next()?.ok_or(ManifestError::Malformed)? {
            Token::Open => return Err(ManifestError::Malformed),
            Token::Close => {
                if path.pop().is_none() {
                    break;
                }
            }
            Token::Text(key) => match lexer.next()?.ok_or(ManifestError::Malformed)? {
                Token::Close => return Err(ManifestError::Malformed),
                Token::Open => {
                    if path.len() + 1 >= MAX_DEPTH {
                        return Err(ManifestError::Malformed);
                    }
                    let entry = match path.as_slice() {
                        [] if key.eq_ignore_ascii_case("appid") => {
                            return Err(ManifestError::Malformed);
                        }
                        [] if key.eq_ignore_ascii_case("WorkshopItemsInstalled") => {
                            (Section::Installed, None)
                        }
                        [] if key.eq_ignore_ascii_case("WorkshopItemDetails") => {
                            (Section::Details, None)
                        }
                        [(section, None)] if *section != Section::Other => {
                            let id = nonzero(&key);
                            if let Some(id) = id {
                                if !items.contains_key(&id) && items.len() >= MAX_ITEMS {
                                    return Err(ManifestError::TooLarge);
                                }
                                let item = items.entry(id).or_default();
                                item.installed |= *section == Section::Installed;
                            }
                            (*section, id)
                        }
                        _ => (Section::Other, None),
                    };
                    path.push(entry);
                }
                Token::Text(value) => match path.as_slice() {
                    [] if key.eq_ignore_ascii_case("appid") => {
                        if app.is_some_and(|app| app != (value == APP_ID)) {
                            return Err(ManifestError::Malformed);
                        }
                        app = Some(value == APP_ID);
                    }
                    [(section, None), (_, Some(id))] => {
                        let item = items.get_mut(id).expect("item opened");
                        let conflict = &mut item.conflict;
                        let key = key.to_ascii_lowercase();
                        match (section, key.as_str()) {
                            (Section::Installed, "timeupdated") => {
                                item.updated.set(time(&value), conflict)
                            }
                            (Section::Installed, "size") => {
                                item.size.set(nonzero(&value), conflict)
                            }
                            (Section::Installed, "manifest") => {
                                item.manifest.set(nonzero(&value), conflict)
                            }
                            (Section::Details, "latest_timeupdated") => {
                                item.latest_updated.set(time(&value), conflict)
                            }
                            (Section::Details, "latest_manifest") => {
                                item.latest_manifest.set(nonzero(&value), conflict)
                            }
                            // Everything else, the subscribing account
                            // included, is dropped here.
                            _ => {}
                        }
                    }
                    _ => {}
                },
            },
        }
    }
    if lexer.next()?.is_some() {
        return Err(ManifestError::Malformed);
    }
    if app != Some(true) {
        return Err(ManifestError::WrongApp);
    }
    Ok(items
        .into_iter()
        .filter(|(_, item)| item.installed && !item.conflict)
        .map(|(id, item)| {
            let updated = item.updated.get();
            let size = item.size.get();
            let manifest = item.manifest.get();
            let times = item
                .latest_updated
                .get()
                .zip(updated)
                .map(|(latest, installed)| latest.cmp(&installed));
            // Manifests name the files, so they decide when both are known:
            // a new time alone can be an edit that changed no files. They
            // have no order, so details older than the installed copy are
            // stale rather than an update.
            let update_waiting = match item.latest_manifest.get().zip(manifest) {
                Some((latest, installed)) => latest != installed && times != Some(Ordering::Less),
                None => times == Some(Ordering::Greater),
            };
            (
                id,
                ItemRecord {
                    installed_updated: updated,
                    installed_size: size,
                    installed_manifest: manifest,
                    update_waiting,
                },
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in account ID that must never appear in any output.
    const ACCOUNT: &str = "76561190000000001";

    fn manifest(installed: &str, details: &str) -> String {
        format!(
            r#""AppWorkshop"
{{
	"appid"		"431960"
	"SizeOnDisk"		"12345"
	"NeedsUpdate"		"0"
	"NeedsDownload"		"0"
	"TimeLastUpdated"		"1700000000"
	"WorkshopItemsInstalled"
	{{
{installed}
	}}
	"WorkshopItemDetails"
	{{
{details}
	}}
}}
"#
        )
    }

    fn installed(id: &str, updated: &str, manifest: &str) -> String {
        format!(
            "\t\t\"{id}\"\n\t\t{{\n\t\t\t\"size\"\t\t\"100\"\n\t\t\t\"timeupdated\"\t\t\"{updated}\"\n\t\t\t\"manifest\"\t\t\"{manifest}\"\n\t\t}}\n"
        )
    }

    fn details(id: &str, latest: &str, latest_manifest: &str) -> String {
        format!(
            "\t\t\"{id}\"\n\t\t{{\n\t\t\t\"manifest\"\t\t\"1\"\n\t\t\t\"timeupdated\"\t\t\"1\"\n\t\t\t\"timetouched\"\t\t\"1700000500\"\n\t\t\t\"subscribedby\"\t\t\"{ACCOUNT}\"\n\t\t\t\"latest_timeupdated\"\t\t\"{latest}\"\n\t\t\t\"latest_manifest\"\t\t\"{latest_manifest}\"\n\t\t}}\n"
        )
    }

    #[test]
    fn reads_installed_items_and_waiting_updates() {
        let text = manifest(
            &(installed("1001", "1700000000", "111") + &installed("1002", "1700000100", "222")),
            &(details("1001", "1700000000", "111") + &details("1002", "1700009999", "333")),
        );
        let items = parse(text.as_bytes()).unwrap();
        assert_eq!(
            items[&1001],
            ItemRecord {
                installed_updated: Some(1_700_000_000),
                installed_size: Some(100),
                installed_manifest: Some(111),
                update_waiting: false
            }
        );
        assert_eq!(
            items[&1002],
            ItemRecord {
                installed_updated: Some(1_700_000_100),
                installed_size: Some(100),
                installed_manifest: Some(222),
                update_waiting: true
            }
        );
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn a_new_manifest_alone_means_an_update_is_waiting() {
        let text = manifest(
            &installed("7", "1700000000", "111"),
            &details("7", "1700000000", "112"),
        );
        assert!(parse(text.as_bytes()).unwrap()[&7].update_waiting);
    }

    #[test]
    fn the_same_manifest_is_current_whatever_the_time() {
        // A Workshop edit that changed no files.
        let text = manifest(
            &installed("7", "1700000000", "111"),
            &details("7", "1700000500", "111"),
        );
        assert!(!parse(text.as_bytes()).unwrap()[&7].update_waiting);
    }

    #[test]
    fn details_older_than_the_installed_copy_are_stale() {
        let text = manifest(
            &installed("7", "1700000500", "222"),
            &details("7", "1700000000", "111"),
        );
        assert!(!parse(text.as_bytes()).unwrap()[&7].update_waiting);
    }

    #[test]
    fn a_zero_or_missing_manifest_falls_back_to_times() {
        let text = manifest(
            &installed("7", "1700000000", "111"),
            &details("7", "1700000000", "0"),
        );
        assert!(!parse(text.as_bytes()).unwrap()[&7].update_waiting);
        let text = manifest(
            &installed("7", "1700000000", "0"),
            &details("7", "1700000500", "111"),
        );
        assert!(parse(text.as_bytes()).unwrap()[&7].update_waiting);
        let text = manifest(
            &installed("7", "1700000000", "0"),
            &details("7", "1700000000", "111"),
        );
        assert!(!parse(text.as_bytes()).unwrap()[&7].update_waiting);
    }

    #[test]
    fn partial_records_keep_what_they_have() {
        // Installed only: no newer version known.
        let text = manifest(&installed("5", "1700000000", "1"), "");
        assert_eq!(
            parse(text.as_bytes()).unwrap()[&5],
            ItemRecord {
                installed_updated: Some(1_700_000_000),
                installed_size: Some(100),
                installed_manifest: Some(1),
                update_waiting: false
            }
        );
        // Details only: subscribed but not installed, so not reported.
        let text = manifest("", &details("6", "1700000000", "1"));
        assert!(parse(text.as_bytes()).unwrap().is_empty());
        // Neither section.
        let text = "\"AppWorkshop\" { \"appid\" \"431960\" }";
        assert!(parse(text.as_bytes()).unwrap().is_empty());
        // An installed item without a time or manifest keeps its size.
        let text = manifest("\t\t\"8\" { \"size\" \"1\" }\n", "");
        assert_eq!(
            parse(text.as_bytes()).unwrap()[&8],
            ItemRecord {
                installed_size: Some(1),
                ..ItemRecord::default()
            }
        );
        // Zero size is treated as unknown.
        let text = manifest("\t\t\"9\" { \"size\" \"0\" }\n", "");
        assert_eq!(parse(text.as_bytes()).unwrap()[&9], ItemRecord::default());
    }

    #[test]
    fn another_app_or_root_is_refused() {
        let text = manifest(&installed("1", "1700000000", "1"), "").replace("431960", "4000");
        assert_eq!(parse(text.as_bytes()), Err(ManifestError::WrongApp));
        let text = "\"AppWorkshop\" { \"WorkshopItemsInstalled\" { } }";
        assert_eq!(parse(text.as_bytes()), Err(ManifestError::WrongApp));
        let text =
            manifest(&installed("1", "1700000000", "1"), "").replace("AppWorkshop", "AppState");
        assert_eq!(parse(text.as_bytes()), Err(ManifestError::Malformed));
    }

    #[test]
    fn broken_files_are_refused() {
        let good = manifest(&installed("1", "1700000000", "1"), "");
        for text in [
            String::new(),
            good[..good.len() / 2].to_owned(),
            good.replace("\"431960\"", "\"431960"),
            good.clone() + "}",
            good.clone() + "\"extra\"",
            good.replace("\"appid\"", "appid"),
            "\"AppWorkshop\" { \"appid\" { } }".to_owned(),
            "\"AppWorkshop\" \"431960\"".to_owned(),
        ] {
            assert_eq!(
                parse(text.as_bytes()),
                Err(ManifestError::Malformed),
                "{text:?}"
            );
        }
    }

    #[test]
    fn deep_nesting_is_refused_without_recursion() {
        // Balanced, so only the depth limit can refuse it.
        let depth = 100_000;
        let text = format!(
            "\"AppWorkshop\" {{ \"appid\" \"431960\" {}{}}}",
            "\"a\" {".repeat(depth),
            "}".repeat(depth)
        );
        assert_eq!(parse(text.as_bytes()), Err(ManifestError::Malformed));
        let text = format!(
            "\"AppWorkshop\" {{ \"appid\" \"431960\" {}{}}}",
            "\"a\" {".repeat(MAX_DEPTH - 1),
            "}".repeat(MAX_DEPTH - 1)
        );
        assert_eq!(parse(text.as_bytes()), Ok(HashMap::new()));
    }

    #[test]
    fn long_tokens_are_refused() {
        let text = manifest(&installed("1", &"9".repeat(5000), "1"), "");
        assert_eq!(parse(text.as_bytes()), Err(ManifestError::Malformed));
    }

    #[test]
    fn bad_ids_times_and_manifests_are_ignored() {
        let text = manifest(
            &[
                installed("0", "1700000000", "1"),
                installed("12a", "1700000000", "1"),
                installed("18446744073709551616", "1700000000", "1"),
                installed("20", "99999999999999999999", "1"),
                installed("21", "-5", "1"),
                installed("22", "0", "1"),
                installed("23", "1e9", "1"),
                installed("24", " 123", "1"),
                installed("25", "32503680001", "1"),
                installed("26", "32503680000", "x"),
            ]
            .concat(),
            &details("26", "32503680000", "y"),
        );
        let items = parse(text.as_bytes()).unwrap();
        let mut ids: Vec<_> = items.keys().copied().collect();
        ids.sort();
        assert_eq!(ids, [20, 21, 22, 23, 24, 25, 26]);
        for id in 20..=25 {
            assert_eq!(items[&id].installed_updated, None, "{id}");
        }
        assert_eq!(
            items[&26],
            ItemRecord {
                installed_updated: Some(32_503_680_000),
                installed_size: Some(100),
                installed_manifest: None,
                update_waiting: false
            }
        );
    }

    #[test]
    fn conflicting_duplicates_make_the_item_unknown() {
        let text = manifest(
            &(installed("1", "1700000000", "1")
                + &installed("1", "1700000001", "1")
                + &installed("2", "1700000000", "1")
                + &installed("2", "1700000000", "1")),
            "",
        );
        let items = parse(text.as_bytes()).unwrap();
        assert!(!items.contains_key(&1));
        assert_eq!(items[&2].installed_updated, Some(1_700_000_000));
    }

    #[test]
    fn escapes_and_comments_are_tokenized() {
        let text = manifest(
            &("\t\t// \"9\" { \"timeupdated\" \"1700000000\" }\n".to_owned()
                + &installed("4\\\"1", "1700000000", "1")
                + &installed("41", "1700000005", "1")),
            "",
        );
        let items = parse(text.as_bytes()).unwrap();
        assert!(!items.contains_key(&9));
        assert_eq!(items.len(), 1);
        assert_eq!(items[&41].installed_updated, Some(1_700_000_005));
    }

    #[test]
    fn keys_ignore_case_like_steam() {
        let text = manifest(&installed("3", "1700000000", "1"), "")
            .replace("WorkshopItemsInstalled", "workshopitemsinstalled")
            .replace("\"timeupdated\"", "\"TimeUpdated\"");
        assert_eq!(
            parse(text.as_bytes()).unwrap()[&3].installed_updated,
            Some(1_700_000_000)
        );
    }

    #[test]
    fn the_account_never_leaves_the_parser() {
        let good = manifest(
            &installed("1", "1700000000", "1"),
            &details("1", "1700000009", "2"),
        );
        let items = parse(good.as_bytes()).unwrap();
        assert!(!format!("{items:?}").contains(ACCOUNT));
        for broken in [
            good.replace("}\n}", "}"),
            good.replace("431960", "1"),
            good.repeat(2),
        ] {
            let error = parse(broken.as_bytes()).unwrap_err();
            assert!(!format!("{error:?}").contains(ACCOUNT));
        }
    }

    #[test]
    fn reads_only_a_small_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), None);
        let folder = dir.path().join("steamapps/workshop");
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("appworkshop_431960.acf");
        std::fs::write(&path, manifest(&installed("1", "1700000000", "1"), "")).unwrap();
        assert_eq!(
            read(dir.path()).unwrap()[&1].installed_updated,
            Some(1_700_000_000)
        );

        // Too large: a sparse file past the cap.
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_BYTES + 1).unwrap();
        assert_eq!(read_file(&path), Err(ManifestError::TooLarge));

        // A symlink and a FIFO are refused without blocking.
        #[cfg(unix)]
        {
            std::fs::remove_file(&path).unwrap();
            let real = dir.path().join("real.acf");
            std::fs::write(&real, manifest(&installed("1", "1700000000", "1"), "")).unwrap();
            std::os::unix::fs::symlink(&real, &path).unwrap();
            assert_eq!(read(dir.path()), None);
            std::fs::remove_file(&path).unwrap();
            let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
            assert_eq!(read_file(&path), Err(ManifestError::Unreadable));
        }
    }
}
