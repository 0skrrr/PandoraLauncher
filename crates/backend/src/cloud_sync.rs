//! Syncs the synced folder with a cloud folder (such as one in OneDrive), only while no game is running.
//!
//! Instances always use the local synced folder (`<launcher>/synced`), so nothing writes into
//! the cloud folder while Minecraft is running. Before an instance launches, and after the last
//! running instance closes, the two folders are synced both ways:
//!
//! - A file that changed on one side since the last sync is copied to the other side.
//! - A file that changed on both sides: the newer one wins, and the older local copy goes to
//!   Recently deleted.
//! - A file deleted on one side and unchanged on the other is deleted there too. Local files go
//!   to Recently deleted; cloud files are left to the cloud's own recycle bin.
//! - Nothing under a `.voxy` folder is ever deleted on either side, only copied.
//!
//! What both sides held after the last sync is kept in `cloud_sync_state.json` in the launcher
//! folder, which is how a deletion is told apart from a file that is simply new.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};

use bridge::handle::FrontendHandle;
use parking_lot::{Mutex, RwLock};
use schema::backend_config::BackendConfig;

use crate::{BackendState, BackendStateInstances, directories::LauncherDirectories, persistent::Persistent};

/// Only one sync runs at a time, and launches wait for it.
pub(crate) static SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Modification times closer than this count as the same. Some file systems and cloud
/// clients round modification times to 2 seconds.
const TIME_TOLERANCE_SECS: u64 = 2;

/// Folders whose files are never deleted by sync, only copied.
const NEVER_DELETE: &[&str] = &[".voxy"];

/// Files the operating system leaves in folders someone looked at. Not worth syncing.
const SYSTEM_FILES: &[&str] = &[".DS_Store", "desktop.ini", "Thumbs.db"];

const STATE_FILE: &str = "cloud_sync_state.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: u64,
}

impl FileStamp {
    fn of(metadata: &std::fs::Metadata) -> Self {
        let modified = metadata.modified().ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        Self { size: metadata.len(), modified }
    }

    pub fn same_as(&self, other: &FileStamp) -> bool {
        self.size == other.size && self.modified.abs_diff(other.modified) <= TIME_TOLERANCE_SECS
    }
}

/// What both sides held after the last sync, by path relative to the synced folder.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncState {
    pub files: BTreeMap<String, FileStamp>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub copied_down: usize,
    pub copied_up: usize,
    pub deleted_here: usize,
    pub deleted_in_cloud: usize,
}

#[derive(Debug, Default)]
pub struct Scan {
    /// Every regular file, by its path relative to the scanned folder with `/` separators.
    pub files: BTreeMap<String, FileStamp>,
    /// Links and junctions, by the same kind of path. They aren't followed.
    links: BTreeSet<String>,
}

impl Scan {
    /// Whether `relative` is a link, or is reached through one.
    fn is_behind_link(&self, relative: &str) -> bool {
        !self.links.is_empty() && (self.links.contains(relative)
            || relative.match_indices('/').any(|(end, _)| self.links.contains(&relative[..end])))
    }
}

pub fn scan(root: &Path) -> io::Result<Scan> {
    let mut scan = Scan::default();
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(io::Error::other)?;
        let is_link = entry.depth() > 0 && entry.file_type().is_symlink();
        if !entry.file_type().is_file() && !is_link {
            continue;
        }
        if entry.file_name().to_str().is_some_and(|name| SYSTEM_FILES.contains(&name)) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let Some(relative) = relative.to_str() else {
            log::warn!("Skipping {:?} in sync, its name isn't valid UTF-8", entry.path());
            continue;
        };
        if relative.ends_with(".pandora-sync-tmp") {
            continue;
        }
        let relative = relative.replace('\\', "/");
        if is_link {
            scan.links.insert(relative);
        } else {
            scan.files.insert(relative, FileStamp::of(&entry.metadata().map_err(io::Error::other)?));
        }
    }
    Ok(scan)
}

fn is_protected(relative: &str) -> bool {
    relative.split('/').any(|part| NEVER_DELETE.contains(&part))
}

fn to_path(root: &Path, relative: &str) -> PathBuf {
    relative.split('/').fold(root.to_path_buf(), |path, part| path.join(part))
}

/// Copies `from` to `to` through a temporary file, keeping its modification time.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut temp = to.as_os_str().to_owned();
    temp.push(".pandora-sync-tmp");
    let temp = PathBuf::from(temp);

    std::fs::copy(from, &temp)?;
    let modified = std::fs::metadata(from)?.modified()?;
    std::fs::File::options().write(true).open(&temp)?.set_modified(modified)?;
    if let Err(err) = std::fs::rename(&temp, to) {
        _ = std::fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}

/// Syncs `local` and `cloud` both ways. `trash` takes a local file that is about to be
/// replaced or deleted, and must move it out of the way. Files that `skip` picks, and files
/// behind a link on either side, are left alone.
pub fn two_way_sync(
    local: &Path,
    cloud: &Path,
    state: &mut SyncState,
    skip: &dyn Fn(&str) -> bool,
    trash: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<SyncSummary> {
    if !cloud.is_dir() {
        return Err(io::Error::other(format!("The cloud folder {cloud:?} isn't there")));
    }
    std::fs::create_dir_all(local)?;

    let local_scan = scan(local)?;
    let cloud_scan = scan(cloud)?;
    let (local_files, cloud_files) = (&local_scan.files, &cloud_scan.files);

    // An empty side that held files at the last sync is far more likely an unmounted or
    // unsynced folder than a deliberate delete of everything, so stop instead.
    if !state.files.is_empty() && (local_files.is_empty() || cloud_files.is_empty()) {
        return Err(io::Error::other("One side of the sync is empty although it had files before, so nothing was synced"));
    }

    let mut summary = SyncSummary::default();
    let paths: BTreeSet<&String> = local_files.keys().chain(cloud_files.keys()).chain(state.files.keys()).collect();
    let mut new_state = BTreeMap::new();

    for relative in paths {
        if skip(relative) {
            continue;
        }
        if local_scan.is_behind_link(relative) || cloud_scan.is_behind_link(relative) {
            if let Some(before) = state.files.get(relative) {
                new_state.insert(relative.clone(), *before);
            }
            continue;
        }
        let here = local_files.get(relative);
        let there = cloud_files.get(relative);
        let before = state.files.get(relative);
        let local_path = to_path(local, relative);
        let cloud_path = to_path(cloud, relative);

        let changed = |now: Option<&FileStamp>| match (now, before) {
            (Some(now), Some(before)) => !now.same_as(before),
            (None, None) => false,
            _ => true,
        };

        match (here, there) {
            (Some(here), Some(there)) if here.same_as(there) => {
                new_state.insert(relative.clone(), *here);
            },
            (Some(here), Some(there)) => {
                let cloud_wins = match (changed(Some(here)), changed(Some(there))) {
                    (false, true) => true,
                    (true, false) => false,
                    // Changed on both sides, or never synced before: the newer one wins.
                    _ => there.modified > here.modified,
                };
                if cloud_wins {
                    trash(&local_path)?;
                    copy_file(&cloud_path, &local_path)?;
                    summary.copied_down += 1;
                    new_state.insert(relative.clone(), *there);
                } else {
                    copy_file(&local_path, &cloud_path)?;
                    summary.copied_up += 1;
                    new_state.insert(relative.clone(), *here);
                }
            },
            (None, Some(there)) => {
                if before.is_some() && !changed(Some(there)) && !is_protected(relative) {
                    // Deleted here since the last sync, unchanged in the cloud.
                    std::fs::remove_file(&cloud_path)?;
                    summary.deleted_in_cloud += 1;
                } else {
                    copy_file(&cloud_path, &local_path)?;
                    summary.copied_down += 1;
                    new_state.insert(relative.clone(), *there);
                }
            },
            (Some(here), None) => {
                if before.is_some() && !changed(Some(here)) && !is_protected(relative) {
                    // Deleted in the cloud since the last sync, unchanged here.
                    trash(&local_path)?;
                    summary.deleted_here += 1;
                } else {
                    copy_file(&local_path, &cloud_path)?;
                    summary.copied_up += 1;
                    new_state.insert(relative.clone(), *here);
                }
            },
            (None, None) => {},
        }
    }

    state.files = new_state;
    Ok(summary)
}

fn state_path(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join(STATE_FILE)
}

fn load_state(directories: &LauncherDirectories) -> SyncState {
    std::fs::read(state_path(directories)).ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_state(directories: &LauncherDirectories, state: &SyncState) -> io::Result<()> {
    let bytes = serde_json::to_vec(state).map_err(io::Error::other)?;
    crate::fs::write_safe(&state_path(directories), &bytes)
}

/// The parts of the backend that sync uses, so it can run on its own task.
#[derive(Clone)]
pub struct SyncContext {
    directories: Arc<LauncherDirectories>,
    config: Arc<Mutex<Persistent<BackendConfig>>>,
    instance_state: Arc<RwLock<BackendStateInstances>>,
    send: FrontendHandle,
}

impl SyncContext {
    pub fn new(backend: &BackendState) -> Self {
        Self {
            directories: backend.directories.clone(),
            config: backend.config.clone(),
            instance_state: backend.instance_state.clone(),
            send: backend.send.clone(),
        }
    }

    fn any_instance_running(&self) -> bool {
        self.instance_state.read().instances.iter()
            .any(|instance| !instance.processes.is_empty() || !instance.closing_processes.is_empty())
    }

    /// If the synced folder is still a link into the cloud folder (how it worked before), turns
    /// it into a plain local folder and remembers the link's target as the cloud folder.
    /// The files are copied down by the next sync.
    fn unlink_synced_dir(&self) -> io::Result<()> {
        let synced_dir = &*self.directories.synced_dir;

        #[cfg(unix)]
        let target = match std::fs::symlink_metadata(synced_dir) {
            Ok(metadata) if metadata.file_type().is_symlink() => Some(std::fs::read_link(synced_dir)?),
            _ => None,
        };
        #[cfg(windows)]
        let target = if junction::exists(synced_dir).unwrap_or(false) { Some(junction::get_target(synced_dir)?) } else { None };

        let Some(target) = target else {
            return Ok(());
        };
        let target = if target.is_absolute() { target } else { synced_dir.parent().unwrap_or(Path::new(".")).join(target) };

        log::info!("The synced folder links to {target:?}; making it a local folder that syncs with {target:?} while no game runs");
        self.config.lock().modify(|config| {
            if config.cloud_folder.is_none() {
                config.cloud_folder = Some(target.clone());
            }
        });

        #[cfg(unix)]
        std::fs::remove_file(synced_dir)?;
        #[cfg(windows)]
        {
            junction::delete(synced_dir)?;
            _ = std::fs::remove_dir(synced_dir);
        }
        std::fs::create_dir_all(synced_dir)
    }

    /// Syncs with the cloud folder, if one is set and no game is running.
    /// Waits for any sync already running.
    pub async fn sync_now(self, reason: &'static str) {
        let _guard = SYNC_LOCK.lock().await;

        let Some(cloud) = self.config.lock().get().cloud_folder.clone() else {
            return;
        };
        if self.any_instance_running() {
            log::info!("Not syncing with the cloud folder ({reason}): a game is running");
            return;
        }

        let directories = self.directories.clone();
        let result = tokio::task::spawn_blocking(move || {
            let synced_dir = directories.synced_dir.clone();
            let mut state = load_state(&directories);
            let trash = crate::recently_deleted::FileBatch::new(&directories, &synced_dir, "Synced files".to_string());
            let summary = two_way_sync(&synced_dir, &cloud, &mut state, &|_| false, &|path| trash.move_in(path))?;
            save_state(&directories, &state)?;
            Ok::<_, io::Error>(summary)
        }).await;

        match result {
            Ok(Ok(summary)) => {
                log::info!("Synced with the cloud folder ({reason}): {summary:?}");
                if summary.deleted_here > 0 {
                    self.send.send_info(format!(
                        "{} synced files deleted on another computer were moved to Recently Deleted",
                        summary.deleted_here
                    ));
                }
            },
            Ok(Err(err)) => self.send.send_error(format!("Unable to sync with the cloud folder: {err}")),
            Err(err) => log::error!("Cloud sync task failed: {err}"),
        }
    }

    /// Run once when the launcher starts: moves away from the old live link, then syncs.
    pub async fn startup(self) {
        if let Err(err) = self.unlink_synced_dir() {
            self.send.send_error(format!("Unable to make the synced folder local: {err}"));
            return;
        }
        self.sync_now("launcher started").await;
    }

    /// Sets the cloud folder chosen in the settings, and syncs with it.
    pub async fn set_cloud_folder(self, folder: PathBuf) {
        {
            let _guard = SYNC_LOCK.lock().await;
            if let Err(err) = self.unlink_synced_dir() {
                self.send.send_error(format!("Unable to make the synced folder local: {err}"));
                return;
            }
            // A different cloud folder starts from scratch: nothing in it was synced before.
            _ = std::fs::remove_file(state_path(&self.directories));
            self.config.lock().modify(|config| config.cloud_folder = Some(folder));
        }
        self.sync_now("cloud folder changed").await;
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, time::{Duration, SystemTime}};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pandora-cloud-sync-{test}-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("local")).unwrap();
            std::fs::create_dir_all(path.join("cloud")).unwrap();
            Self(path)
        }
        fn local(&self) -> PathBuf {
            self.0.join("local")
        }
        fn cloud(&self) -> PathBuf {
            self.0.join("cloud")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: PathBuf, text: &str, seconds_ago: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let time = SystemTime::now() - Duration::from_secs(seconds_ago);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    }

    fn read(path: PathBuf) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn run(dir: &TempDir, state: &mut SyncState) -> (SyncSummary, Vec<PathBuf>) {
        let trashed = RefCell::new(Vec::new());
        let summary = two_way_sync(&dir.local(), &dir.cloud(), state, &|_| false, &|path| {
            trashed.borrow_mut().push(path.to_path_buf());
            std::fs::remove_file(path)
        }).unwrap();
        (summary, trashed.into_inner())
    }

    #[test]
    fn first_sync_copies_both_ways() {
        let dir = TempDir::new("first");
        write(dir.local().join("saves/a.dat"), "local", 100);
        write(dir.cloud().join(".voxy/db/1.sst"), "cloud", 100);
        let mut state = SyncState::default();
        let (summary, trashed) = run(&dir, &mut state);
        assert_eq!(summary, SyncSummary { copied_down: 1, copied_up: 1, ..Default::default() });
        assert!(trashed.is_empty());
        assert_eq!(read(dir.cloud().join("saves/a.dat")).as_deref(), Some("local"));
        assert_eq!(read(dir.local().join(".voxy/db/1.sst")).as_deref(), Some("cloud"));
        assert_eq!(state.files.len(), 2);

        // Nothing changed, so a second sync does nothing.
        let (summary, _) = run(&dir, &mut state);
        assert_eq!(summary, SyncSummary::default());
    }

    #[test]
    fn changes_flow_from_the_side_that_changed() {
        let dir = TempDir::new("changes");
        write(dir.local().join("config/a.toml"), "v1", 1000);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        // Another computer changed the cloud copy, even with an older clock.
        write(dir.cloud().join("config/a.toml"), "v2 from cloud", 2000);
        let (summary, trashed) = run(&dir, &mut state);
        assert_eq!(summary.copied_down, 1);
        assert_eq!(trashed.len(), 1);
        assert_eq!(read(dir.local().join("config/a.toml")).as_deref(), Some("v2 from cloud"));

        // Then this computer changed it.
        write(dir.local().join("config/a.toml"), "v3 local", 10);
        let (summary, _) = run(&dir, &mut state);
        assert_eq!(summary.copied_up, 1);
        assert_eq!(read(dir.cloud().join("config/a.toml")).as_deref(), Some("v3 local"));
    }

    #[test]
    fn deletes_follow_but_never_in_voxy() {
        let dir = TempDir::new("deletes");
        write(dir.local().join("saves/old.dat"), "x", 100);
        write(dir.local().join("saves/keep.dat"), "k", 100);
        write(dir.local().join(".voxy/db/1.sst"), "v", 100);
        write(dir.local().join("config/c.toml"), "c", 100);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        // Deleted on this computer: goes from the cloud too.
        std::fs::remove_file(dir.local().join("saves/old.dat")).unwrap();
        // Deleted on another computer: goes from here too, into the trash.
        std::fs::remove_file(dir.cloud().join("config/c.toml")).unwrap();
        // Voxy data deleted in the cloud is copied back up instead.
        std::fs::remove_file(dir.cloud().join(".voxy/db/1.sst")).unwrap();

        let (summary, trashed) = run(&dir, &mut state);
        assert_eq!(summary.deleted_in_cloud, 1);
        assert_eq!(summary.deleted_here, 1);
        assert_eq!(trashed, vec![dir.local().join("config/c.toml")]);
        assert!(!dir.cloud().join("saves/old.dat").exists());
        assert!(dir.local().join(".voxy/db/1.sst").exists());
        assert!(dir.cloud().join(".voxy/db/1.sst").exists());
        assert!(dir.cloud().join("saves/keep.dat").exists());
    }

    #[test]
    fn empty_side_stops_the_sync() {
        let dir = TempDir::new("empty");
        write(dir.local().join("saves/a.dat"), "a", 100);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        // The cloud folder looks empty, as when OneDrive isn't mounted: nothing may be deleted.
        std::fs::remove_dir_all(dir.cloud()).unwrap();
        std::fs::create_dir_all(dir.cloud()).unwrap();
        let result = two_way_sync(&dir.local(), &dir.cloud(), &mut state, &|_| false, &|_| panic!("nothing should be trashed"));
        assert!(result.is_err());
        assert!(dir.local().join("saves/a.dat").exists());

        // A missing cloud folder stops it too.
        std::fs::remove_dir_all(dir.cloud()).unwrap();
        assert!(two_way_sync(&dir.local(), &dir.cloud(), &mut state, &|_| false, &|_| Ok(())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_links() {
        let dir = TempDir::new("links");
        write(dir.0.join("elsewhere/a.dat"), "linked", 100);
        write(dir.local().join("mods/a.jar"), "jar", 100);
        std::os::unix::fs::symlink(dir.0.join("elsewhere"), dir.local().join("saves")).unwrap();
        write(dir.cloud().join("saves/a.dat"), "from another computer", 10);
        let mut state = SyncState::default();
        let (summary, _) = run(&dir, &mut state);
        assert_eq!(summary, SyncSummary { copied_up: 1, ..Default::default() });
        assert_eq!(read(dir.0.join("elsewhere/a.dat")).as_deref(), Some("linked"));
        assert_eq!(read(dir.cloud().join("saves/a.dat")).as_deref(), Some("from another computer"));
    }

    #[test]
    fn edited_on_both_sides_newer_wins_and_older_is_kept() {
        let dir = TempDir::new("conflict");
        write(dir.local().join("options.txt"), "base", 1000);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        write(dir.local().join("options.txt"), "local edit", 500);
        write(dir.cloud().join("options.txt"), "cloud edit, newer", 100);
        let (summary, trashed) = run(&dir, &mut state);
        assert_eq!(summary.copied_down, 1);
        assert_eq!(trashed, vec![dir.local().join("options.txt")]);
        assert_eq!(read(dir.local().join("options.txt")).as_deref(), Some("cloud edit, newer"));
    }
}
