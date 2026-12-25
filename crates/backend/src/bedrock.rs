//! The add-ons of Minecraft Bedrock Edition.
//!
//! On Windows they are folders in `com.mojang`, which the game reads when it starts. An add-on is
//! a zip file (`.mcpack`) with one pack, or one with several (`.mcaddon`). On a Mac, the same
//! folders are inside the Windows that Blockintosh makes (see `bedrock_mac`).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Cursor, Read, Seek},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use bridge::{
    bedrock::{Bedrock, BedrockGame, BedrockPack, BedrockPackKind, BedrockSetup},
    safe_path::SafePath,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::{bedrock_sync, bedrock_worlds, cloud_sync::SYNC_LOCK, directories::LauncherDirectories, recently_deleted};

const MANIFEST: &str = "manifest.json";
/// Minecraft can't read files whose whole path is too long.
const MAX_NAME: usize = 32;

/// What was chosen on the Bedrock page.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The setup that's used on a Mac, if it isn't the first one.
    pub setup: Option<String>,
    /// The versions that setups start, if it isn't the newest one.
    pub versions: BTreeMap<String, String>,
    /// The folder to sync with, if the user chose one. This isn't called `sync_folder`, because versions
    /// of Pandora that read that can lose worlds.
    pub sync_with: Option<PathBuf>,
    pub no_sync: bool,
    pub seconds_played: u64,
}

impl Settings {
    fn path(directories: &LauncherDirectories) -> PathBuf {
        own_folder(directories).join("settings.json")
    }

    pub fn load(directories: &LauncherDirectories) -> Self {
        crate::fs::read_json(&Self::path(directories)).unwrap_or_default()
    }

    pub fn change(directories: &LauncherDirectories, change: impl FnOnce(&mut Self)) -> io::Result<()> {
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock();
        let mut settings = Self::load(directories);
        change(&mut settings);
        std::fs::create_dir_all(own_folder(directories))?;
        crate::fs::write_safe(
            &Self::path(directories),
            &serde_json::to_vec_pretty(&settings).map_err(io::Error::other)?,
        )
    }
}

/// The folder for what Pandora keeps about Bedrock Edition.
pub fn own_folder(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join("bedrock")
}

/// The folder with the backups of worlds.
pub fn backups_folder(game: &BedrockGame, directories: &LauncherDirectories) -> PathBuf {
    let setup = match game {
        BedrockGame::Mac(mac) if !mac.setup.is_empty() => &*mac.setup,
        _ => BedrockSetup::DEFAULT,
    };
    own_folder(directories).join("backups").join(setup)
}

/// Looks for the game, and what it has. `cloud_folder` is the one of Java Edition.
pub fn find(directories: &LauncherDirectories, cloud_folder: Option<&Path>) -> Bedrock {
    let game = find_game(directories);
    let settings = Settings::load(directories);
    let packs = packs_folder(&game).map(list).unwrap_or_default();
    let worlds = packs_folder(&game)
        .map(|packs| bedrock_worlds::list(packs, &backups_folder(&game, directories)))
        .unwrap_or_default();
    Bedrock {
        folder: packs_folder(&game)
            .map(|packs| bedrock_worlds::last_player(packs).unwrap_or_else(|| packs.to_path_buf())),
        sync_folder: bedrock_sync::folder(&settings, cloud_folder),
        can_sync_automatically: bedrock_sync::automatic_folder(cloud_folder).is_some(),
        seconds_played: settings.seconds_played,
        game,
        packs,
        worlds,
    }
}

/// The folder that the packs are in.
pub fn packs_folder(game: &BedrockGame) -> Option<&Path> {
    match game {
        BedrockGame::Windows { folder, .. } => Some(folder),
        BedrockGame::Mac(mac) => mac.packs.as_deref(),
        BedrockGame::Missing | BedrockGame::Unavailable => None,
    }
}

pub fn find_game(directories: &LauncherDirectories) -> BedrockGame {
    if cfg!(target_os = "macos") {
        return BedrockGame::Mac(crate::bedrock_mac::find(directories));
    }
    if !cfg!(windows) {
        return BedrockGame::Unavailable;
    }
    let folder = |variable: &str, path: &str| std::env::var_os(variable).map(|base| Path::new(&base).join(path));
    // The second one is from before October 2025.
    let folders = [
        folder("APPDATA", r"Minecraft Bedrock\Users\Shared\games\com.mojang"),
        folder(
            "LOCALAPPDATA",
            r"Packages\Microsoft.MinecraftUWP_8wekyb3d8bbwe\LocalState\games\com.mojang",
        ),
    ];
    folders
        .into_iter()
        .flatten()
        .find(|folder| folder.is_dir())
        .map_or(BedrockGame::Missing, |folder| {
            // The game locks the world that's played, so this also finds it if its program has another name.
            let running = bedrock_sync::PLAYING.load(Ordering::SeqCst)
                || is_open_on_windows()
                || bedrock_worlds::is_any_open(&folder);
            BedrockGame::Windows { folder, running }
        })
}

/// If that can't be found out, it counts as open.
#[cfg(windows)]
pub fn is_open_on_windows() -> bool {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
        },
    };

    let programs = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(programs) => programs,
        Err(err) => {
            log::error!("Unable to see whether Minecraft is open: {err}");
            return true;
        },
    };
    let mut program = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut next = unsafe { Process32FirstW(programs, &mut program) };
    let mut is_open = false;
    while next.is_ok() && !is_open {
        let name = String::from_utf16_lossy(&program.szExeFile);
        is_open = name.trim_end_matches('\0').eq_ignore_ascii_case("Minecraft.Windows.exe");
        next = unsafe { Process32NextW(programs, &mut program) };
    }
    _ = unsafe { CloseHandle(programs) };
    is_open
}

#[cfg(not(windows))]
pub fn is_open_on_windows() -> bool {
    false
}

fn list(folder: &Path) -> Vec<BedrockPack> {
    let mut packs = Vec::new();
    for kind in BedrockPackKind::ALL {
        for entry in std::fs::read_dir(folder.join(kind.folder())).into_iter().flatten().flatten() {
            let (path, Ok(name)) = (entry.path(), entry.file_name().into_string()) else {
                continue;
            };
            let Some(manifest) =
                std::fs::read(path.join(MANIFEST)).ok().and_then(|manifest| Manifest::parse(&manifest))
            else {
                continue;
            };
            let language = std::fs::read_to_string(path.join("texts/en_US.lang")).ok();
            packs.push(BedrockPack {
                path: format!("{}/{name}", kind.folder()).into(),
                kind,
                name: manifest.name(language.as_deref()).into(),
                version: manifest.version.into(),
                icon: std::fs::read(path.join("pack_icon.png")).ok().map(|icon| icon.as_slice().into()),
                size: WalkDir::new(&path)
                    .into_iter()
                    .flatten()
                    .filter_map(|entry| entry.metadata().ok())
                    .filter(|metadata| metadata.is_file())
                    .map(|metadata| metadata.len())
                    .sum(),
            });
        }
    }
    packs.sort_by_cached_key(|pack| (pack.name.to_lowercase(), pack.path.clone()));
    packs
}

struct Manifest {
    uuid: String,
    name: String,
    version: String,
    kind: Option<BedrockPackKind>,
}

impl Manifest {
    fn parse(json: &[u8]) -> Option<Self> {
        let json: serde_json::Value = serde_json::from_str(&without_comments(std::str::from_utf8(json).ok()?)).ok()?;
        let header = &json["header"];
        // Either [1, 2, 3] or "1.2.3"
        let version = match &header["version"] {
            serde_json::Value::Array(parts) => parts.iter().map(ToString::to_string).collect::<Vec<_>>().join("."),
            version => version.as_str().unwrap_or_default().to_string(),
        };
        let kind = json["modules"].as_array()?.iter().find_map(|module| match module["type"].as_str()? {
            "data" | "script" => Some(BedrockPackKind::Behavior),
            "resources" => Some(BedrockPackKind::Resources),
            "skin_pack" => Some(BedrockPackKind::Skins),
            _ => None,
        });
        Some(Self {
            uuid: header["uuid"].as_str()?.to_lowercase(),
            name: header["name"].as_str().unwrap_or_default().to_string(),
            version,
            kind,
        })
    }

    /// The name as the game shows it, which can be in a language file.
    fn name(&self, language: Option<&str>) -> String {
        let translated = language
            .into_iter()
            .flat_map(str::lines)
            .find_map(|line| line.trim_start_matches('\u{feff}').strip_prefix(&self.name)?.strip_prefix('='));
        let name = translated.map(|name| name.split("\t#").next().unwrap_or(name)).unwrap_or(&self.name);
        without_colours(name)
    }
}

/// Colours are a § and one more character.
pub fn without_colours(name: &str) -> String {
    let mut characters = name.chars();
    let mut plain = String::new();
    while let Some(character) = characters.next() {
        if character == '§' {
            characters.next();
        } else {
            plain.push(character);
        }
    }
    plain.trim().to_string()
}

/// The game allows comments in JSON.
fn without_comments(json: &str) -> String {
    let mut result = String::with_capacity(json.len());
    let mut characters = json.trim_start_matches('\u{feff}').chars().peekable();
    let mut in_text = false;
    while let Some(character) = characters.next() {
        match (character, characters.peek()) {
            ('\\', Some(_)) if in_text => {
                result.push(character);
                result.extend(characters.next());
                continue;
            },
            ('"', _) => in_text = !in_text,
            ('/', Some('/')) if !in_text => {
                while characters.next_if(|character| *character != '\n').is_some() {}
                continue;
            },
            ('/', Some('*')) if !in_text => {
                characters.next();
                let mut last = ' ';
                while let Some(character) = characters.next()
                    && !(last == '*' && character == '/')
                {
                    last = character;
                }
                continue;
            },
            _ => {},
        }
        result.push(character);
    }
    result
}

/// A pack from an add-on, unpacked to a temporary folder.
struct Unpacked {
    folder: PathBuf,
    name: String,
    kind: BedrockPackKind,
    uuid: String,
}

/// Adds the packs in `files`, in place of other versions of them. Returns how many there were.
pub fn add_to(game: &Path, files: &[PathBuf], directories: &LauncherDirectories) -> io::Result<usize> {
    let temp = directories.temp_dir.join(format!("bedrock-{}", uuid::Uuid::new_v4()));
    let result = unpack_all(files, &temp).and_then(|packs| {
        for pack in &packs {
            install(game, pack, directories)?;
        }
        Ok(packs.len())
    });
    _ = std::fs::remove_dir_all(&temp);
    result
}

/// Nothing is added if there is something wrong with one of the files.
fn unpack_all(files: &[PathBuf], temp: &Path) -> io::Result<Vec<Unpacked>> {
    let mut packs = Vec::new();
    for file in files {
        let shown = file.file_name().unwrap_or_default().to_string_lossy();
        let wrong = |err: io::Error| io::Error::other(format!("{shown}: {err}"));
        let before = packs.len();
        unpack(File::open(file).map_err(wrong)?, temp, &mut packs, true).map_err(wrong)?;
        if packs.len() == before {
            return Err(io::Error::other(format!("{shown} isn't a Bedrock add-on (.mcpack or .mcaddon)")));
        }
    }
    Ok(packs)
}

fn unpack(file: impl Read + Seek, temp: &Path, packs: &mut Vec<Unpacked>, look_inside: bool) -> io::Result<()> {
    let mut zip = ZipArchive::new(file)?;
    // Some programs that make add-ons write Windows paths.
    let names: Vec<String> = (0..zip.len())
        .map(|index| Ok(zip.by_index_raw(index)?.name().replace('\\', "/")))
        .collect::<io::Result<_>>()?;
    let folders: BTreeSet<&str> = names
        .iter()
        .filter_map(|name| name.strip_suffix(MANIFEST))
        .filter(|folder| folder.is_empty() || folder.ends_with('/'))
        .collect();
    for folder in &folders {
        // A pack can have others in it, which belong to it.
        if folders.iter().any(|outer| outer != folder && folder.starts_with(outer)) {
            continue;
        }
        let to = temp.join(packs.len().to_string());
        for (index, name) in names.iter().enumerate() {
            let Some(path) = name.strip_prefix(folder).filter(|path| !path.is_empty() && !path.ends_with('/')) else {
                continue;
            };
            let path = SafePath::new(path).ok_or_else(|| io::Error::other("The add-on is damaged"))?.to_path(&to);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            io::copy(&mut zip.by_index(index)?, &mut File::create(path)?)?;
        }
        let manifest = Manifest::parse(&std::fs::read(to.join(MANIFEST))?)
            .ok_or_else(|| io::Error::other("The manifest is damaged"))?;
        let kind = manifest
            .kind
            .ok_or_else(|| io::Error::other("This kind of pack can only be added in the game itself"))?;
        let name = manifest.name(std::fs::read_to_string(to.join("texts/en_US.lang")).ok().as_deref());
        packs.push(Unpacked {
            folder: to,
            name,
            kind,
            uuid: manifest.uuid,
        });
    }
    if look_inside {
        for (index, name) in names.iter().enumerate() {
            let is_pack = Path::new(name).extension().is_some_and(|extension| {
                extension.eq_ignore_ascii_case("mcpack") || extension.eq_ignore_ascii_case("zip")
            });
            if is_pack && !folders.iter().any(|folder| name.starts_with(folder)) {
                let mut inner = Vec::new();
                zip.by_index(index)?.read_to_end(&mut inner)?;
                unpack(Cursor::new(inner), temp, packs, false)?;
            }
        }
    }
    Ok(())
}

fn install(game: &Path, pack: &Unpacked, directories: &LauncherDirectories) -> io::Result<()> {
    let folder = game.join(pack.kind.folder());
    std::fs::create_dir_all(&folder)?;
    // The game shows only one of two packs with the same id.
    for entry in std::fs::read_dir(&folder)?.flatten() {
        let manifest = std::fs::read(entry.path().join(MANIFEST))
            .ok()
            .and_then(|manifest| Manifest::parse(&manifest));
        if manifest.is_some_and(|manifest| manifest.uuid == pack.uuid) {
            recently_deleted::move_in(directories, &entry.path())?;
        }
    }
    let name: String = sanitize_filename::sanitize_with_options(
        &pack.name,
        sanitize_filename::Options {
            windows: true,
            ..Default::default()
        },
    )
    .chars()
    .take(MAX_NAME)
    .collect();
    let name = if name.trim().is_empty() {
        "Pack"
    } else {
        name.trim().trim_end_matches('.')
    };
    let to = folder.join(&*crate::fs::unique_name(&folder, name, true));
    crate::fs::rename_with_fallback_across_devices(&pack.folder, &to)
}

/// Moves all but the newest of the packs with the same id to Recently deleted. Every computer picks the same one.
pub fn remove_doubles(game: &Path, directories: &LauncherDirectories) -> io::Result<()> {
    for kind in BedrockPackKind::ALL {
        let mut packs: Vec<_> = std::fs::read_dir(game.join(kind.folder()))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let manifest = Manifest::parse(&std::fs::read(entry.path().join(MANIFEST)).ok()?)?;
                let version: Vec<u32> = manifest.version.split('.').map(|part| part.parse().unwrap_or(0)).collect();
                Some((manifest.uuid, std::cmp::Reverse(version), entry.path()))
            })
            .collect();
        packs.sort();
        for [first, second] in packs.array_windows() {
            if first.0 == second.0 {
                recently_deleted::move_in(directories, &second.2)?;
            }
        }
    }
    Ok(())
}

/// Moves a pack to Recently deleted.
pub fn delete(path: &str, directories: &LauncherDirectories) -> io::Result<()> {
    let _guard = SYNC_LOCK.blocking_lock();
    let game = find_game(directories);
    let folder = packs_folder(&game).ok_or_else(|| io::Error::other("Minecraft for Windows isn't on this computer"))?;
    delete_from(folder, path, directories)
}

fn delete_from(game: &Path, path: &str, directories: &LauncherDirectories) -> io::Result<()> {
    let is_pack = path.split_once('/').is_some_and(|(folder, name)| {
        !name.contains('/') && BedrockPackKind::ALL.iter().any(|kind| kind.folder() == folder)
    });
    let path = SafePath::new(path).filter(|_| is_pack).ok_or_else(|| io::Error::other("Not a pack"))?;
    recently_deleted::move_in(directories, &path.to_path(game)).map(|_| ())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;
    use crate::world_scan::tests::TempDir;

    pub(crate) fn manifest(name: &str, uuid: &str, version: &str, kind: &str) -> String {
        format!(
            r#"{{"format_version": 2, // comment
            "header": {{"name": "{name}", "uuid": "{uuid}", "version": {version}}}, "modules": [{{"type": "{kind}"}}] /* end */}}"#
        )
    }

    pub(crate) fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn show(game: &Path) -> Vec<String> {
        list(game)
            .into_iter()
            .map(|pack| format!("{} {} {}", pack.path, pack.name, pack.version))
            .collect()
    }

    #[test]
    fn adds_replaces_and_deletes() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().join("pandora").into());
        let game = temp.path().join("com.mojang");
        let write = |name: &str, content: Vec<u8>| {
            let path = temp.path().join(name);
            std::fs::write(&path, content).unwrap();
            path
        };

        let one = manifest("pack.name", "A", "[1, 0, 0]", "resources");
        let one = write(
            "one.mcpack",
            zip(&[
                ("manifest.json", one.as_bytes()),
                ("texts/en_US.lang", "pack.name=§aBright: Skies\t#\n".as_bytes()),
                ("textures/a.png", b"a"),
            ]),
        );
        let inner = zip(&[("manifest.json", manifest("Mobs RP", "B", r#""2.0.0""#, "resources").as_bytes())]);
        let behavior = manifest("Mobs BP", "C", "[2, 0, 0]", "data");
        // One pack as a folder with another pack in it, and one as a file.
        let both = write(
            "both.mcaddon",
            zip(&[
                ("bp\\manifest.json", behavior.as_bytes()),
                ("bp/subpacks/x/manifest.json", b"{}"),
                ("rp.mcpack", &inner),
            ]),
        );

        assert_eq!(add_to(&game, &[one, both], &directories).unwrap(), 3);
        let all = [
            "resource_packs/Bright Skies Bright: Skies 1.0.0",
            "behavior_packs/Mobs BP Mobs BP 2.0.0",
            "resource_packs/Mobs RP Mobs RP 2.0.0",
        ];
        assert_eq!(show(&game), all);
        assert!(game.join("resource_packs/Bright Skies/textures/a.png").is_file());

        let update = write(
            "two.mcpack",
            zip(&[("manifest.json", manifest("Bright", "a", "[1, 1, 0]", "resources").as_bytes())]),
        );
        assert_eq!(add_to(&game, &[update], &directories).unwrap(), 1);
        assert_eq!(show(&game)[0], "resource_packs/Bright Bright 1.1.0");
        assert_eq!(std::fs::read_dir(recently_deleted::folder(&directories)).unwrap().count(), 1);

        delete_from(&game, "resource_packs/Bright", &directories).unwrap();
        assert_eq!(show(&game), all[1..]);
        for wrong in [
            "resource_packs",
            "../com.mojang",
            "worlds/x",
            "resource_packs/../resource_packs/Mobs RP",
            "",
        ] {
            assert!(delete_from(&game, wrong, &directories).is_err(), "{wrong}");
        }
        assert_eq!(show(&game), all[1..]);
    }

    #[test]
    fn refuses_other_files() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().join("pandora").into());
        let game = temp.path().join("com.mojang");
        let template = manifest("World", "D", "[1, 0, 0]", "world_template");
        let good = manifest("Good", "E", "[1, 0, 0]", "data");
        for (name, wrong) in [
            ("a.zip", zip(&[("pack.mcmeta", b"{}")])),
            ("b.mcpack", b"nothing".to_vec()),
            ("c.mcpack", zip(&[("manifest.json", b"{")])),
            ("d.mctemplate", zip(&[("manifest.json", template.as_bytes())])),
            ("e.mcpack", zip(&[("manifest.json", good.as_bytes()), ("../../evil.txt", b"x")])),
        ] {
            let (path, fine) = (temp.path().join(name), temp.path().join("fine.mcpack"));
            std::fs::write(&path, wrong).unwrap();
            std::fs::write(&fine, zip(&[("manifest.json", good.as_bytes())])).unwrap();
            assert!(add_to(&game, &[fine, path], &directories).is_err(), "{name}");
            assert!(list(&game).is_empty(), "{name}");
        }
        assert!(!temp.path().join("evil.txt").exists());
    }

    #[test]
    fn comments_are_not_in_text() {
        assert_eq!(
            without_comments(r#"{"a": "http://x \" /* y */", /* b */ "c": 1} // d"#),
            r#"{"a": "http://x \" /* y */",  "c": 1} "#
        );
    }
}
