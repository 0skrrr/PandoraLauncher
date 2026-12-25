//! The worlds of Minecraft Bedrock Edition.
//!
//! Every player has their own folder with worlds, next to the `Shared` folder with the packs. The
//! game from before October 2025 has one folder for everything. Backups are made the way those of
//! Java Edition are, in Pandora's own folder.

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use bridge::bedrock::{BedrockWorld, BedrockWorldChange};
use walkdir::WalkDir;

use crate::{
    bedrock,
    cloud_sync::SYNC_LOCK,
    directories::LauncherDirectories,
    recently_deleted,
    worlds::{self, World},
};

pub const WORLDS: &str = "minecraftWorlds";
const NAME_FILE: &str = "levelname.txt";
const LEVEL_FILE: &str = "level.dat";
const MAX_NAME: usize = 100;
/// The names of the backups that Pandora made by itself.
const AUTOMATIC: &str = "automatic.json";
/// How many of those a world keeps.
const KEPT_BACKUPS: usize = 5;

/// The folders that can have worlds, with the name of the player's folder. `packs` is the folder that
/// the packs are in.
pub fn player_folders(packs: &Path) -> Vec<(String, PathBuf)> {
    let users = packs.ancestors().nth(3).filter(|users| packs == users.join("Shared/games/com.mojang"));
    let Some(users) = users else {
        return vec![("Shared".into(), packs.to_path_buf())];
    };
    std::fs::read_dir(users)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|user| Some((user.file_name().into_string().ok()?, user.path().join("games/com.mojang"))))
        .filter(|(_, folder)| folder.is_dir())
        .collect()
}

/// The folder of the player who played last.
pub fn last_player(packs: &Path) -> Option<PathBuf> {
    let folders = player_folders(packs);
    // The game writes it whenever it's open.
    let options = |folder: &Path| {
        folder
            .join("minecraftpe/options.txt")
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
    };
    if let Some((_, folder)) = folders
        .iter()
        .filter(|(_, folder)| options(folder).is_some())
        .max_by_key(|(_, folder)| options(folder))
    {
        return Some(folder.clone());
    }
    let mut with_worlds = folders.into_iter().filter(|(_, folder)| folder.join(WORLDS).is_dir());
    with_worlds.next().filter(|_| with_worlds.next().is_none()).map(|(_, folder)| folder)
}

/// Every world, by where it is in the folder of the game.
fn paths(packs: &Path) -> Vec<(String, PathBuf)> {
    player_folders(packs)
        .into_iter()
        .flat_map(|(player, folder)| {
            std::fs::read_dir(folder.join(WORLDS))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.path().join(LEVEL_FILE).is_file())
                .filter_map(move |entry| Some((format!("{player}/{}", entry.file_name().to_str()?), entry.path())))
        })
        .collect()
}

pub fn is_any_open(packs: &Path) -> bool {
    paths(packs).iter().any(|(_, world)| worlds::is_open(world))
}

pub fn name(world: &Path) -> String {
    let name = std::fs::read_to_string(world.join(NAME_FILE)).unwrap_or_default();
    let name = bedrock::without_colours(name.trim_start_matches('\u{feff}'));
    if name.is_empty() {
        world.file_name().unwrap_or_default().to_string_lossy().into_owned()
    } else {
        name
    }
}

/// When the world was saved last, in seconds since the Unix epoch. `level.dat` can be older than the
/// rest of it.
fn played(world: &Path) -> i64 {
    let database = std::fs::read_dir(world.join("db"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.metadata().ok());
    database
        .chain(world.join(LEVEL_FILE).metadata())
        .filter_map(|metadata| metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok())
        .map(|time| time.as_secs() as i64)
        .max()
        .unwrap_or(0)
}

/// Backs up the worlds that changed since their last backup, and deletes old backups that were made
/// this way. Those that the user made stay.
pub fn back_up_changed(packs: &Path, backups: &Path) -> io::Result<()> {
    let list = backups.join(AUTOMATIC);
    let mut automatic: BTreeSet<String> = crate::fs::read_json(&list).unwrap_or_default();
    let mut result = Ok(());
    for (_, folder) in paths(packs) {
        let world = World::at(folder.clone(), backups.to_path_buf())?;
        if !world.needs_backup() {
            continue;
        }
        if let Err(err) = world.back_up() {
            result = Err(io::Error::other(format!("{}: {err}", name(&folder))));
            continue;
        }
        let made = world.backups();
        automatic.extend(made.first().map(|backup| backup.filename.to_string()));
        for old in made.iter().filter(|backup| automatic.contains(&*backup.filename)).skip(KEPT_BACKUPS) {
            std::fs::remove_file(world.backup_path(&old.filename)?)?;
        }
        automatic.retain(|filename| backups.join(filename).is_file());
        crate::fs::write_safe(&list, &serde_json::to_vec(&automatic).map_err(io::Error::other)?)?;
    }
    result
}

pub fn list(packs: &Path, backups: &Path) -> Vec<BedrockWorld> {
    let mut worlds: Vec<_> = paths(packs)
        .into_iter()
        .map(|(path, folder)| BedrockWorld {
            path: path.into(),
            name: name(&folder).into(),
            icon: std::fs::read(folder.join("world_icon.jpeg")).ok().map(|icon| icon.as_slice().into()),
            played: played(&folder),
            size: WalkDir::new(&folder)
                .into_iter()
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .filter(|metadata| metadata.is_file())
                .map(|metadata| metadata.len())
                .sum(),
            backups: World::at(folder, backups.to_path_buf()).map(|world| world.backups()).unwrap_or_default(),
        })
        .collect();
    worlds.sort_by(|a, b| b.played.cmp(&a.played).then_with(|| a.path.cmp(&b.path)));
    worlds
}

/// Replaces the name in a `level.dat`. That is an 8 byte header, which ends with the length of the rest,
/// and then NBT with little-endian numbers. Answers nothing if it looks different.
fn with_name(level: &[u8], name: &str) -> Option<Vec<u8>> {
    /// A text, with a name of 9 bytes.
    const KEY: &[u8] = b"\x08\x09\x00LevelName";
    let length = u32::from_le_bytes(level.get(4..8)?.try_into().ok()?);
    if length as usize != level.len() - 8 {
        return None;
    }
    let start = level.windows(KEY.len()).position(|bytes| bytes == KEY)? + KEY.len();
    let old = u16::from_le_bytes(level.get(start..start + 2)?.try_into().ok()?) as usize;
    let rest = level.get(start + 2 + old..)?;
    let new = u16::try_from(name.len()).ok()?;

    let mut result = level[..start].to_vec();
    result.extend(new.to_le_bytes());
    result.extend(name.as_bytes());
    result.extend(rest);
    let length = u32::try_from(result.len() - 8).ok()?;
    result[4..8].copy_from_slice(&length.to_le_bytes());
    Some(result)
}

pub fn rename(world: &Path, name: &str) -> io::Result<()> {
    let name: String = name.trim().chars().filter(|character| !character.is_control()).take(MAX_NAME).collect();
    if name.is_empty() {
        return Err(io::Error::other("The world needs a name"));
    }
    if let Some(level) = with_name(&std::fs::read(world.join(LEVEL_FILE))?, &name) {
        crate::fs::write_safe(&world.join(LEVEL_FILE), &level)?;
    }
    crate::fs::write_safe(&world.join(NAME_FILE), name.as_bytes())
}

fn copy(world: &Path) -> io::Result<()> {
    let worlds = world.parent().ok_or_else(|| io::Error::other("Not a world"))?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    // Not between the worlds, where half a world would be one.
    let unfinished = worlds.with_file_name(format!(".copying {id}"));
    let result = WalkDir::new(world).into_iter().try_for_each(|entry| {
        let entry = entry?;
        let to = unfinished.join(entry.path().strip_prefix(world).map_err(io::Error::other)?);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(to)
        } else {
            std::fs::copy(entry.path(), to).map(|_| ())
        }
    });
    let result = result
        .and_then(|()| rename(&unfinished, &format!("Copy of {}", name(world))))
        .and_then(|()| std::fs::rename(&unfinished, worlds.join(&id[..12])));
    if result.is_err() {
        _ = std::fs::remove_dir_all(&unfinished);
    }
    result
}

fn export(world: &World, to: &Path) -> io::Result<()> {
    let to = if to.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("mcworld")) {
        to.to_path_buf()
    } else {
        to.with_added_extension("mcworld")
    };
    let unfinished = to.with_added_extension("unfinished");
    let result = world.write_zip(&unfinished, "").and_then(|()| std::fs::rename(&unfinished, &to));
    if result.is_err() {
        _ = std::fs::remove_file(&unfinished);
    }
    result
}

pub async fn change(
    path: &str,
    change: BedrockWorldChange,
    directories: std::sync::Arc<LauncherDirectories>,
) -> io::Result<()> {
    // The game doesn't start while this is locked, and nothing is synced.
    let _guard = SYNC_LOCK.lock().await;
    let path = path.to_string();
    tokio::task::spawn_blocking(move || {
        let game = bedrock::find_game(&directories);
        if game.is_running() {
            return Err(io::Error::other("Close the game first"));
        }
        let packs =
            bedrock::packs_folder(&game).ok_or_else(|| io::Error::other("Bedrock Edition isn't on this computer"))?;
        change_in(packs, &path, change, &bedrock::backups_folder(&game, &directories), &directories)
    })
    .await
    .map_err(io::Error::other)?
}

fn change_in(
    packs: &Path,
    path: &str,
    change: BedrockWorldChange,
    backups: &Path,
    directories: &LauncherDirectories,
) -> io::Result<()> {
    let (_, folder) = paths(packs)
        .into_iter()
        .find(|(known, _)| known == path)
        .ok_or_else(|| io::Error::other("The world is gone"))?;
    let world = World::at(folder.clone(), backups.to_path_buf())?;
    match change {
        BedrockWorldChange::BackUp => world.back_up(),
        BedrockWorldChange::Restore { backup } => world.restore(&backup, directories, &shown(&folder)),
        BedrockWorldChange::DeleteBackup { backup } => {
            recently_deleted::move_in(directories, &world.backup_path(&backup)?).map(|_| ())
        },
        BedrockWorldChange::Rename { name } => rename(&folder, &name),
        BedrockWorldChange::Copy => copy(&folder),
        BedrockWorldChange::Export { to } => export(&world, &to),
        BedrockWorldChange::Delete => {
            let id = folder.file_name().unwrap_or_default().to_string_lossy();
            recently_deleted::move_in_as(directories, &folder, &format!("{} - {id}", shown(&folder))).map(|_| ())
        },
    }
}

/// The name of a world for a file name.
fn shown(world: &Path) -> String {
    let name = sanitize_filename::sanitize_with_options(
        name(world),
        sanitize_filename::Options {
            windows: true,
            ..Default::default()
        },
    );
    name.chars().take(40).collect::<String>().trim().to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::world_scan::tests::TempDir;

    fn level(name: &str) -> Vec<u8> {
        let mut nbt = b"\x0a\x00\x00\x03\x04\x00Seed\x01\x00\x00\x00\x08\x09\x00LevelName".to_vec();
        nbt.extend((name.len() as u16).to_le_bytes());
        nbt.extend(name.as_bytes());
        nbt.extend(b"\x01\x04\x00Last\x01\x00");
        [&10u32.to_le_bytes(), &(nbt.len() as u32).to_le_bytes(), nbt.as_slice()].concat()
    }

    /// Makes a world for a player, and answers its folder.
    pub(crate) fn make_world(packs: &Path, player: &str, id: &str, name: &str) -> PathBuf {
        let world = packs
            .ancestors()
            .nth(3)
            .unwrap()
            .join(player)
            .join("games/com.mojang")
            .join(WORLDS)
            .join(id);
        std::fs::create_dir_all(world.join("db")).unwrap();
        std::fs::write(world.join(LEVEL_FILE), level(name)).unwrap();
        std::fs::write(world.join(NAME_FILE), name).unwrap();
        std::fs::write(world.join("db/CURRENT"), "MANIFEST-000001\n").unwrap();
        std::fs::write(world.join("db/000003.ldb"), name).unwrap();
        world
    }

    #[test]
    fn renames_in_both_files() {
        assert_eq!(with_name(&level("World"), "A longer näme"), Some(level("A longer näme")));
        assert_eq!(with_name(b"something else", "Name"), None);
        assert_eq!(with_name(b"", "Name"), None);
    }

    #[test]
    fn finds_the_worlds_of_every_player() {
        let temp = TempDir::new(line!());
        let packs = temp.path().join("Users/Shared/games/com.mojang");
        assert_eq!(last_player(&packs), None);
        make_world(&packs, "1", "a=", "§aFi§lrst");
        let first = packs.ancestors().nth(3).unwrap().join("1/games/com.mojang");
        assert_eq!(last_player(&packs), Some(first.clone()));
        let second = make_world(&packs, "2", "b=", "");
        assert_eq!(last_player(&packs), None);
        std::fs::create_dir_all(first.join("minecraftpe")).unwrap();
        std::fs::write(first.join("minecraftpe/options.txt"), "").unwrap();
        assert_eq!(last_player(&packs), Some(first));

        std::fs::create_dir(second.with_file_name("empty")).unwrap();
        let mut worlds: Vec<_> = list(&packs, temp.path())
            .into_iter()
            .map(|world| (world.path.to_string(), world.name.to_string()))
            .collect();
        worlds.sort();
        assert_eq!(worlds, [("1/a=".into(), "First".into()), ("2/b=".into(), "b=".into())]);

        let old = temp.path().join("LocalState/games/com.mojang");
        std::fs::create_dir_all(old.join(WORLDS).join("c=")).unwrap();
        std::fs::write(old.join(WORLDS).join("c=/level.dat"), "").unwrap();
        assert_eq!(list(&old, temp.path())[0].path, "Shared/c=".into());
    }

    #[test]
    fn backs_up_what_changed_and_keeps_the_newest() {
        let temp = TempDir::new(line!());
        let (packs, backups) = (temp.path().join("Users/Shared/games/com.mojang"), temp.path().join("backups"));
        let world = make_world(&packs, "1", "a=", "World");
        let count = || list(&packs, &backups)[0].backups.len();
        // Five that Pandora made, and an older one of the user.
        std::fs::create_dir_all(&backups).unwrap();
        let old: Vec<_> = (1..=5).map(|day| format!("2020-01-0{day}_10-00-00_a=.zip")).collect();
        for name in old.iter().map(String::as_str).chain(["2019-01-01_10-00-00_a=.zip"]) {
            std::fs::write(backups.join(name), "").unwrap();
        }
        assert_eq!(count(), 6);
        std::fs::write(backups.join(AUTOMATIC), serde_json::to_vec(&old).unwrap()).unwrap();

        back_up_changed(&packs, &backups).unwrap();
        assert_eq!(count(), 6);
        assert!(
            !backups.join(&old[0]).exists()
                && backups.join(&old[1]).exists()
                && backups.join("2019-01-01_10-00-00_a=.zip").exists()
        );

        // Nothing changed since then.
        for file in WalkDir::new(&world).into_iter().flatten().filter(|entry| entry.file_type().is_file()) {
            let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
            std::fs::File::options()
                .write(true)
                .open(file.path())
                .unwrap()
                .set_modified(an_hour_ago)
                .unwrap();
        }
        back_up_changed(&packs, &backups).unwrap();
        assert!(backups.join(&old[1]).exists());
    }

    #[test]
    fn changes_worlds() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().join("pandora").into());
        let (packs, backups) = (temp.path().join("Users/Shared/games/com.mojang"), temp.path().join("backups"));
        let world = make_world(&packs, "1", "a=", "World");
        let change = |change| change_in(&packs, "1/a=", change, &backups, &directories);
        let names = || {
            let mut names: Vec<_> = list(&packs, &backups).into_iter().map(|world| world.name.to_string()).collect();
            names.sort();
            names
        };

        change(BedrockWorldChange::BackUp).unwrap();
        change(BedrockWorldChange::Rename {
            name: " New\nname ".into(),
        })
        .unwrap();
        assert_eq!(names(), ["Newname"]);
        assert!(change(BedrockWorldChange::Rename { name: " ".into() }).is_err());
        change(BedrockWorldChange::Copy).unwrap();
        assert_eq!(names(), ["Copy of Newname", "Newname"]);
        assert_eq!(std::fs::read_dir(world.parent().unwrap().parent().unwrap()).unwrap().count(), 1);

        let backup = list(&packs, &backups)
            .into_iter()
            .find_map(|world| world.backups.first().cloned())
            .unwrap();
        change(BedrockWorldChange::Restore {
            backup: backup.filename,
        })
        .unwrap();
        assert_eq!(names(), ["Copy of Newname", "World"]);
        assert_eq!(std::fs::read(world.join("db/000003.ldb")).unwrap(), b"World");

        change(BedrockWorldChange::Export {
            to: temp.path().join("export"),
        })
        .unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(temp.path().join("export.mcworld")).unwrap()).unwrap();
        assert!(zip.by_name(LEVEL_FILE).is_ok() && zip.by_name("db/CURRENT").is_ok());

        change(BedrockWorldChange::Delete).unwrap();
        assert_eq!(names(), ["Copy of Newname"]);
        assert!(change(BedrockWorldChange::Delete).is_err());
        assert!(change_in(&packs, "1/../1/a=", BedrockWorldChange::Delete, &backups, &directories).is_err());
        assert_eq!(std::fs::read_dir(recently_deleted::folder(&directories)).unwrap().count(), 2);
    }
}
