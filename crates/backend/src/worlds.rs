//! Backing up, restoring and trimming the worlds of an instance.
//!
//! Backups are zip files in `.minecraft/backups`, made the way Minecraft's own Make Backup button
//! makes them, so either can use the other's.

use std::{
    fs::File,
    io::{self, BufReader, BufWriter},
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    instance::{ContentFolder, InstanceID},
    modal_action::{ModalAction, ProgressTrackerFinishType},
    safe_path::SafePath,
    worlds::{NeededMod, WorldBackup, WorldChange, WorldExtras, WorldScan},
};
use chrono::NaiveDateTime;
use walkdir::WalkDir;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    BackendState, cloud_sync::SYNC_LOCK, data_packs, directories::LauncherDirectories, instance::Instance,
    recently_deleted, world_scan,
};

const DATE_FORMAT: &str = "%Y-%m-%d_%H-%M-%S";
const DATE_LEN: usize = "2026-12-22_01-30-00".len();
/// Minecraft keeps this file open while the world is.
const LOCK_FILE: &str = "session.lock";

pub struct World {
    path: PathBuf,
    folder: String,
    backups: PathBuf,
}

impl World {
    /// A world that isn't in an instance. `backups` is the folder for its backups.
    pub fn at(path: PathBuf, backups: PathBuf) -> io::Result<Self> {
        let folder = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("Not a world"))?
            .to_string();
        Ok(Self { path, folder, backups })
    }

    fn new(dot_minecraft: &Path, saves: &Path, world: &SafePath) -> io::Result<Self> {
        let folder = world.file_name().ok_or_else(|| io::Error::other("Not a world"))?.to_string();
        Ok(Self {
            path: world.to_path(saves),
            folder,
            backups: dot_minecraft.join("backups"),
        })
    }

    fn of(instance: &Instance, world: &SafePath) -> io::Result<Self> {
        Self::new(&instance.dot_minecraft_path, &instance.saves_path, world)
    }

    /// The date in the name of a backup of this world. A number at the end is part of the name of
    /// another world: Minecraft calls the second "New World" "New World (1)".
    fn backup_date(&self, filename: &str) -> Option<NaiveDateTime> {
        let name = filename.strip_suffix(".zip")?;
        let date = name.get(..DATE_LEN)?;
        let is_this_world = name[DATE_LEN..].strip_prefix('_')? == self.folder;
        is_this_world.then(|| NaiveDateTime::parse_from_str(date, DATE_FORMAT).ok())?
    }

    /// Newest first.
    pub fn backups(&self) -> Vec<WorldBackup> {
        let entries = std::fs::read_dir(&self.backups).into_iter().flatten().flatten();
        let mut backups: Vec<_> = entries
            .filter_map(|entry| {
                let filename = entry.file_name().into_string().ok()?;
                let date = self.backup_date(&filename)?;
                let size = entry.metadata().ok()?.len();
                Some((
                    date,
                    WorldBackup {
                        filename: filename.into(),
                        date: date.format("%Y-%m-%d %H:%M").to_string(),
                        size,
                    },
                ))
            })
            .collect();
        backups.sort_by(|(a, _), (b, _)| b.cmp(a));
        backups.into_iter().map(|(_, backup)| backup).collect()
    }

    pub fn backup_path(&self, filename: &str) -> io::Result<PathBuf> {
        // This also makes sure that it's a name and not a path to somewhere else.
        let path = SafePath::new(filename).filter(|path| path.file_name() == Some(filename));
        match path {
            Some(path) if self.backup_date(filename).is_some() => Ok(path.to_path(&self.backups)),
            _ => Err(io::Error::other("Not a backup of this world")),
        }
    }

    pub fn back_up(&self) -> io::Result<()> {
        std::fs::create_dir_all(&self.backups)?;
        let path = self
            .backups
            .join(format!("{}_{}.zip", chrono::Local::now().format(DATE_FORMAT), self.folder));
        if path.exists() {
            return Err(io::Error::other("There is a backup from this second already"));
        }
        let unfinished = path.with_added_extension("unfinished");
        let result = self
            .write_zip(&unfinished, &format!("{}/", self.folder))
            .and_then(|()| std::fs::rename(&unfinished, &path));
        if result.is_err() {
            _ = std::fs::remove_file(&unfinished);
        }
        result
    }

    /// Whether something in the world changed after its last backup, or it has none.
    pub fn needs_backup(&self) -> bool {
        let entries = std::fs::read_dir(&self.backups).into_iter().flatten().flatten();
        let Some(last) = entries.filter_map(|entry| self.backup_date(entry.file_name().to_str()?)).max() else {
            return true;
        };
        WalkDir::new(&self.path).follow_links(true).into_iter().any(|entry| {
            entry.map_or(true, |entry| {
                entry.file_type().is_file()
                    && entry.file_name() != LOCK_FILE
                    && entry
                        .metadata()
                        .ok()
                        .and_then(|metadata| metadata.modified().ok())
                        .is_none_or(|modified| chrono::DateTime::<chrono::Local>::from(modified).naive_local() >= last)
            })
        })
    }

    /// `folder` is where the files go in the zip file. It's empty, or ends with a `/`.
    pub fn write_zip(&self, path: &Path, folder: &str) -> io::Result<()> {
        let mut zip = ZipWriter::new(BufWriter::new(File::create(path)?));
        // Files behind a link are part of the world too.
        for entry in WalkDir::new(&self.path).follow_links(true) {
            let entry = entry?;
            if !entry.file_type().is_file() || entry.file_name() == LOCK_FILE {
                continue;
            }
            let relative = entry.path().strip_prefix(&self.path).map_err(io::Error::other)?;
            let name = relative.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>().join("/");
            let size = entry.metadata()?.len();
            // Chunks are compressed already, so trying harder is a waste of time.
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .compression_level(Some(1))
                .large_file(size >= u32::MAX as u64);
            zip.start_file(format!("{folder}{name}"), options)?;
            io::copy(&mut File::open(entry.path())?, &mut zip)?;
        }
        zip.finish()?.into_inner().map_err(|err| err.into_error())?.sync_all()
    }

    /// The world that the backup replaces moves to Recently deleted. `owner` is shown there before its name.
    pub fn restore(&self, backup: &str, directories: &LauncherDirectories, owner: &str) -> io::Result<()> {
        let backup = self.backup_path(backup)?;
        // Next to the world, so that it can be moved in place at once.
        let unfinished = self.path.with_file_name(format!(".restoring {}", self.folder));
        _ = std::fs::remove_dir_all(&unfinished);
        let result = unzip(&backup, &unfinished).and_then(|()| {
            let old = if self.path.exists() {
                Some(recently_deleted::move_in_as(
                    directories,
                    &self.path,
                    &format!("{owner} - {}", self.folder),
                )?)
            } else {
                None
            };
            std::fs::rename(&unfinished, &self.path).inspect_err(|_| {
                if let Some(old) = old
                    && let Err(err) = crate::fs::rename_with_fallback_across_devices(&old, &self.path)
                {
                    log::error!("Can't put {} back after restoring a backup failed: {err}", self.path.display());
                }
            })
        });
        if result.is_err() {
            _ = std::fs::remove_dir_all(&unfinished);
        }
        result
    }
}

/// Whether a program has the world or database open. Minecraft locks a file in it, so this also finds a
/// game that another instance with the same worlds, another launcher or an earlier run of Pandora started.
/// The second file is the one in the worlds of Bedrock Edition, and the last one is in Voxy's databases.
pub fn is_open(world: &Path) -> bool {
    [LOCK_FILE, "db/LOCK", "LOCK"].iter().any(|file| is_locked(&world.join(file)))
}

fn is_locked(file: &Path) -> bool {
    let file = match File::options().read(true).write(true).open(file) {
        Ok(file) => file,
        // Windows doesn't let others open it at all, if the program asked for that.
        Err(err) => return cfg!(windows) && err.raw_os_error() == Some(32),
    };
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // Java makes this kind of lock, which `File::try_lock` doesn't see.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        lock.l_whence = libc::SEEK_SET as _;
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETLK, &mut lock) };
        result == 0 && lock.l_type != libc::F_UNLCK as libc::c_short
    }
    #[cfg(not(unix))]
    matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

/// Whether a game that is running or starting uses this folder with worlds. Instances that sync their
/// worlds share one.
fn is_in_use(instances: &[(PathBuf, bool)], saves: &Path) -> bool {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let saves = real(saves);
    instances.iter().any(|(other, in_use)| *in_use && real(other) == saves)
}

/// Unzips a backup without the folder that everything in it is in.
fn unzip(backup: &Path, to: &Path) -> io::Result<()> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(backup)?))?;
    for index in 0..zip.len() {
        let mut file = zip.by_index(index)?;
        let Some(path) = file.enclosed_name() else {
            return Err(io::Error::other("The backup is damaged"));
        };
        let path = to.join(path.iter().skip(1).collect::<PathBuf>());
        if file.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        io::copy(&mut file, &mut File::create(&path)?)?;
    }
    if to.join("level.dat").is_file() {
        Ok(())
    } else {
        Err(io::Error::other("The backup has no world in it"))
    }
}

pub fn all(instance: &Instance) -> Vec<World> {
    std::fs::read_dir(&instance.saves_path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("level.dat").is_file())
        .filter_map(|entry| World::of(instance, &SafePath::new(entry.file_name().to_str()?)?).ok())
        .collect()
}

/// Backs up the worlds that changed since their last backup.
pub async fn back_up_changed(worlds: Vec<World>, modal_action: &ModalAction) -> Result<(), String> {
    let tracker = modal_action.push_tracker("Backing up worlds".into());
    tracker.set_total(worlds.len());
    for world in worlds {
        if modal_action.has_requested_cancel() {
            break;
        }
        let name = world.folder.clone();
        let result =
            tokio::task::spawn_blocking(move || if world.needs_backup() { world.back_up() } else { Ok(()) }).await;
        if let Err(err) = result.map_err(io::Error::other).flatten() {
            tracker.set_finished(ProgressTrackerFinishType::Error);
            return Err(format!("{name} can't be backed up, so nothing was updated: {err}"));
        }
        tracker.add_count(1);
    }
    tracker.set_finished(ProgressTrackerFinishType::Normal);
    Ok(())
}

pub fn extras(backend: &BackendState, id: InstanceID, world: &SafePath) -> WorldExtras {
    let world = backend
        .instance_state
        .write()
        .instances
        .get_mut(id)
        .map(|instance| World::of(instance, world));
    world
        .and_then(Result::ok)
        .map(|world| WorldExtras {
            backups: world.backups(),
            data_packs: data_packs::list(&world.path),
        })
        .unwrap_or_default()
}

/// Reads the whole world, which can take a while. Stops when `cancelled`.
pub async fn scan(
    backend: Arc<BackendState>,
    id: InstanceID,
    world: SafePath,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> io::Result<WorldScan> {
    let world = backend
        .instance_state
        .write()
        .instances
        .get_mut(id)
        .map(|instance| World::of(instance, &world))
        .ok_or_else(|| io::Error::other("The instance is gone"))??;
    let mods = Instance::load_content(backend, id, ContentFolder::Mods).await.unwrap_or_default();
    tokio::task::spawn_blocking(move || {
        let size = WalkDir::new(&world.path)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.metadata().ok())
            .filter(|metadata| metadata.is_file())
            .map(|metadata| metadata.len())
            .sum();
        let scan = world_scan::scan(&world.path, &cancelled)?;
        let mut mods: Vec<_> = scan
            .namespaces
            .into_iter()
            .map(|id| {
                // The game doesn't load a mod that's off, and removes what it doesn't know from the world.
                let installed = mods
                    .iter()
                    .find(|summary| summary.enabled && summary.content_summary.id.as_deref() == Some(&id));
                NeededMod {
                    installed: installed
                        .map(|summary| summary.content_summary.name.clone().unwrap_or_else(|| id.as_str().into())),
                    id,
                }
            })
            .collect();
        // The missing ones first.
        mods.sort_by_key(|needed| (needed.installed.is_some(), needed.id.clone()));
        Ok(WorldScan {
            size,
            chunks: scan.chunks,
            unvisited: scan.unvisited,
            unvisited_size: scan.unvisited_size,
            mods,
        })
    })
    .await
    .map_err(io::Error::other)?
}

pub async fn change(
    backend: Arc<BackendState>,
    id: InstanceID,
    world: SafePath,
    change: WorldChange,
) -> io::Result<()> {
    // Launches wait for this lock, so the game can't open the world halfway, and sync doesn't
    // copy half a world.
    let _guard = SYNC_LOCK.lock().await;
    let (world, name, saves, instances) = {
        let instance_state = backend.instance_state.read();
        let instance = instance_state.instances.get(id).ok_or_else(|| io::Error::other("The instance is gone"))?;
        let instances: Vec<_> = instance_state
            .instances
            .iter()
            .map(|instance| (instance.saves_path.to_path_buf(), crate::mod_search::is_in_use(instance)))
            .collect();
        (World::of(instance, &world)?, instance.name, instance.saves_path.clone(), instances)
    };
    tokio::task::spawn_blocking(move || {
        if is_in_use(&instances, &saves) || is_open(&world.path) {
            return Err(io::Error::other(
                "Close the game first, also if another instance with the same worlds is running",
            ));
        }
        match change {
            WorldChange::BackUp => world.back_up(),
            WorldChange::Restore { backup } => world.restore(&backup, &backend.directories, &name),
            WorldChange::DeleteBackup { backup } => {
                recently_deleted::move_in(&backend.directories, &world.backup_path(&backup)?).map(|_| ())
            },
            WorldChange::Trim => {
                world.back_up()?;
                world_scan::trim(&world.path)
            },
            WorldChange::AddDataPacks { files } => data_packs::add(&world.path, &files),
            WorldChange::SwitchDataPack { name } => data_packs::switch(&world.path, &name),
            WorldChange::DeleteDataPack { name } => data_packs::delete(&world.path, &name, &backend.directories),
        }
    })
    .await
    .map_err(io::Error::other)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_scan::tests::{TempDir, make_world};

    fn world(dot_minecraft: &Path) -> World {
        let world =
            World::new(dot_minecraft, &dot_minecraft.join("saves"), &SafePath::new("New World").unwrap()).unwrap();
        make_world(&world.path);
        std::fs::write(world.path.join("level.dat"), "1").unwrap();
        std::fs::write(world.path.join(LOCK_FILE), "").unwrap();
        world
    }

    fn files(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<_> = WalkDir::new(folder)
            .into_iter()
            .flatten()
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| {
                (
                    entry.path().strip_prefix(folder).unwrap().to_path_buf(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    #[cfg(unix)]
    #[test]
    fn worlds_are_in_use_by_every_instance_that_shares_them() {
        let temp = TempDir::new(line!());
        let [shared, own, link] = ["shared", "own", "link"].map(|name| temp.path().join(name));
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        std::os::unix::fs::symlink(&shared, &link).unwrap();
        assert!(is_in_use(&[(shared.clone(), true), (link.clone(), false)], &link));
        assert!(!is_in_use(&[(shared.clone(), false), (own, true)], &link));
    }

    #[test]
    fn backs_up_and_restores() {
        let temp = TempDir::new(line!());
        let world = world(&temp.path().join("instances/Survival/.minecraft"));
        let directories = LauncherDirectories::new(temp.path().into());
        world.back_up().unwrap();
        let backups = world.backups();
        assert_eq!(backups.len(), 1);

        let mut before = files(&world.path);
        std::fs::write(world.path.join("level.dat"), "2").unwrap();
        std::fs::write(world.path.join("new.dat"), "").unwrap();
        world.restore(&backups[0].filename, &directories, "Survival").unwrap();
        before.retain(|(path, _)| path != Path::new(LOCK_FILE));
        assert_eq!(files(&world.path), before);

        let deleted: Vec<_> = std::fs::read_dir(recently_deleted::folder(&directories))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        assert_eq!(deleted.len(), 1);
        assert!(deleted[0].to_str().unwrap().ends_with("Survival - New World"));
        assert_eq!(std::fs::read(deleted[0].join("level.dat")).unwrap(), b"2");
        assert_eq!(std::fs::read_dir(world.path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn only_changed_worlds_need_a_backup() {
        let temp = TempDir::new(line!());
        let world = world(&temp.path().join(".minecraft"));
        assert!(world.needs_backup());
        let backup = |date: &str| {
            std::fs::create_dir_all(&world.backups).unwrap();
            std::fs::write(world.backups.join(format!("{date}_New World.zip")), "").unwrap();
        };
        backup("2020-01-01_10-00-00");
        assert!(world.needs_backup());
        backup("2999-01-01_10-00-00");
        assert!(!world.needs_backup());
    }

    #[test]
    fn a_damaged_backup_changes_nothing() {
        let temp = TempDir::new(line!());
        let world = world(&temp.path().join(".minecraft"));
        let before = files(&world.path);
        std::fs::create_dir_all(&world.backups).unwrap();
        std::fs::write(world.backups.join("2026-01-01_10-00-00_New World.zip"), "no zip").unwrap();
        assert!(
            world
                .restore(
                    "2026-01-01_10-00-00_New World.zip",
                    &LauncherDirectories::new(temp.path().into()),
                    "Survival"
                )
                .is_err()
        );
        assert_eq!(files(&world.path), before);
        assert_eq!(std::fs::read_dir(world.path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn knows_the_backups_of_a_world() {
        let world = World::new(Path::new("a"), Path::new("a/saves"), &SafePath::new("New World").unwrap()).unwrap();
        for (filename, is_backup) in [
            ("2026-12-22_01-30-00_New World.zip", true),
            ("2026-12-22_01-30-00_New World (1).zip", false),
            ("2026-12-22_01-30-00_New World 2.zip", false),
            ("2026-12-22_01-30-00_New World.zip.unfinished", false),
            ("New World.zip", false),
            ("../2026-12-22_01-30-00_New World.zip", false),
        ] {
            assert_eq!(world.backup_path(filename).is_ok(), is_backup, "{filename}");
        }
        let second =
            World::new(Path::new("a"), Path::new("a/saves"), &SafePath::new("New World (1)").unwrap()).unwrap();
        assert!(second.backup_path("2026-12-22_01-30-00_New World (1).zip").is_ok());
        assert!(second.backup_path("2026-12-22_01-30-00_New World.zip").is_err());
    }
}
