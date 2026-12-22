//! Keeps every instance the same on all computers, through a folder in a cloud drive.
//!
//! Each instance has a copy in the instance sync folder. An instance is synced both ways when the
//! launcher starts, before it launches, after its game closes, and every few minutes while no game
//! runs. A running instance is never touched. What happens to the files is described in
//! [`crate::cloud_sync`]. On top of that:
//!
//! - An instance keeps the same id on every computer (`.pandora_sync_id`), so a rename is followed
//!   as a rename.
//! - An instance deleted in Pandora is deleted from the sync folder. Other computers then move
//!   theirs to Recently deleted, unless it was played there since the last sync.
//! - `info_v1.json` is merged setting by setting, and settings that only make sense on one
//!   computer (see [`COMPUTER_SETTINGS`]) stay there.
//! - Playtime from all computers is added up.
//!
//! What was last synced is kept per instance in the `instance_sync` folder in the launcher folder.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bridge::handle::FrontendHandle;
use parking_lot::{Mutex, RwLock};
use schema::backend_config::BackendConfig;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    BackendState, BackendStateFileWatching, BackendStateInstances,
    cloud_sync::{SYNC_LOCK, SyncState, scan, two_way_sync},
    directories::LauncherDirectories,
    instance::{Instance, InstanceStats},
    persistent::Persistent,
    recently_deleted::{self, FileBatch},
};

/// The instance sync folder chosen in the settings.
static FOLDER: RwLock<Option<PathBuf>> = RwLock::new(None);

const TIMER: Duration = Duration::from_secs(5 * 60);

const ID_FILE: &str = ".pandora_sync_id";
const INFO_FILE: &str = "info_v1.json";
const STATS_FILE: &str = "stats_v1.json";

/// Settings in `info_v1.json` that point at files on this computer or only fit this computer.
const COMPUTER_SETTINGS: &[&str] = &["jvm_binary", "system_libraries", "wrapper_command", "linux_wrapper"];

type Settings = serde_json::Map<String, serde_json::Value>;

/// What an instance looked like after its last sync.
#[derive(Debug, Default, Serialize, Deserialize)]
struct InstanceSyncState {
    id: String,
    #[serde(flatten)]
    files: SyncState,
    #[serde(default)]
    settings: Settings,
    #[serde(default)]
    stats: InstanceStats,
}

/// Changes made on other computers that were followed here, and what couldn't be followed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Followed {
    added: usize,
    renamed: usize,
    deleted: usize,
    errors: Vec<String>,
}

fn is_synced_separately(relative: &str) -> bool {
    matches!(relative, ID_FILE | INFO_FILE | STATS_FILE) || crate::undo_update::is_undo_file(relative)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    crate::fs::write_safe(path, &serde_json::to_vec(value).map_err(io::Error::other)?)
}

fn read_id(instance: &Path) -> Option<String> {
    let id = fs::read_to_string(instance.join(ID_FILE)).ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
}

fn new_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

/// The instances in `folder`, by name, with their id if they have one.
fn list_instances(folder: &Path) -> io::Result<BTreeMap<String, Option<String>>> {
    let mut instances = BTreeMap::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with('.') && entry.file_type()?.is_dir() && entry.path().join(INFO_FILE).is_file() {
            instances.insert(name, read_id(&entry.path()));
        }
    }
    Ok(instances)
}

fn read_settings(instance: &Path) -> Option<Settings> {
    read_json(&instance.join(INFO_FILE))
}

fn shared_settings(mut settings: Settings) -> Settings {
    settings.retain(|key, _| !COMPUTER_SETTINGS.contains(&key.as_str()));
    settings
}

/// Takes each setting from the side that changed it since `before`. This computer wins if both did.
fn merge_settings(here: &Settings, there: &Settings, before: &Settings) -> Settings {
    let keys: BTreeSet<&String> = here.keys().chain(there.keys()).collect();
    keys.into_iter().filter_map(|key| {
        let side = if here.get(key) == before.get(key) { there } else { here };
        side.get(key).map(|value| (key.clone(), value.clone()))
    }).collect()
}

/// Adds what each side played since `before`. Without a last sync, both started from the same copy.
fn merge_stats(here: &InstanceStats, there: &InstanceStats, before: Option<&InstanceStats>) -> InstanceStats {
    let merge = |here: u64, there: u64, before: Option<u64>| match before {
        Some(before) => here.saturating_add(there.saturating_sub(before)),
        None => here.max(there),
    };
    InstanceStats {
        total_playtime_secs: merge(here.total_playtime_secs, there.total_playtime_secs, before.map(|b| b.total_playtime_secs)),
        session_count: merge(here.session_count, there.session_count, before.map(|b| b.session_count)),
        last_played_unix_ms: here.last_played_unix_ms.max(there.last_played_unix_ms),
    }
}

/// One sync between this computer's instances and the sync folder.
struct InstanceSync<'a> {
    directories: &'a LauncherDirectories,
    cloud: &'a Path,
    /// Instances that are launching or running, which are left alone.
    busy: &'a HashSet<String>,
    /// Instances that were deleted or renamed in Pandora on this computer.
    deleted: &'a BTreeSet<String>,
    rename_local: &'a dyn Fn(&str, &str) -> io::Result<()>,
}

impl InstanceSync<'_> {
    fn local_path(&self, name: &str) -> PathBuf {
        self.directories.instances_dir.join(name)
    }

    fn cloud_path(&self, name: &str) -> PathBuf {
        self.cloud.join(name)
    }

    fn state_dir(&self) -> PathBuf {
        self.directories.root_launcher_dir.join("instance_sync")
    }

    fn state_path(&self, name: &str) -> PathBuf {
        self.state_dir().join(format!("{name}.json"))
    }

    fn forget(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.state_path(name)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    /// Loads what is known from the last sync. A different sync folder starts from scratch.
    fn load_states(&self) -> io::Result<BTreeMap<String, InstanceSyncState>> {
        let state_dir = self.state_dir();
        let folder_file = state_dir.join("folder.txt");
        let cloud = self.cloud.to_string_lossy();
        if fs::read_to_string(&folder_file).ok().as_deref() != Some(&*cloud) {
            _ = fs::remove_dir_all(&state_dir);
            crate::fs::write_safe(&folder_file, cloud.as_bytes())?;
        }

        let mut states = BTreeMap::new();
        for entry in fs::read_dir(&state_dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|extension| extension == "json")
                && let Some(name) = path.file_stem().and_then(|name| name.to_str())
                && let Some(state) = read_json(&path)
            {
                states.insert(name.to_string(), state);
            }
        }
        Ok(states)
    }

    fn is_unchanged(&self, instance: &Path, state: &InstanceSyncState) -> io::Result<bool> {
        let files = scan(instance)?.files;
        let count = files.keys().filter(|path| !is_synced_separately(path)).count();
        Ok(count == state.files.files.len()
            && files.iter().all(|(path, stamp)| is_synced_separately(path) || state.files.files.get(path).is_some_and(|before| before.same_as(stamp))))
    }

    /// Follows renames and deletes both ways, so that afterwards an instance has the same name on
    /// both sides. Returns the names to sync, and the deleted names that are dealt with.
    fn follow_renames_and_deletes(&self, followed: &mut Followed) -> io::Result<(BTreeSet<String>, Vec<String>)> {
        let mut local = list_instances(&self.directories.instances_dir)?;
        let mut cloud = list_instances(self.cloud)?;
        let mut states = self.load_states()?;
        let mut dealt_with = Vec::new();
        // Instances whose rename or delete failed, for example because a file is open. They wait for the next sync.
        let mut failed = BTreeSet::new();

        // An empty sync folder that held instances before is far more likely an unmounted or
        // signed out cloud drive than a deliberate delete of everything.
        if cloud.is_empty() && !states.is_empty() {
            return Err(io::Error::other("The instance sync folder is empty although it had instances before, so nothing was synced"));
        }

        // A duplicated instance also has the id of the original. The original keeps it.
        let ids: Vec<String> = local.values().flatten().cloned().collect();
        for id in ids {
            let same: Vec<String> = local.iter().filter(|(_, other)| other.as_ref() == Some(&id)).map(|(name, _)| name.clone()).collect();
            if same.len() < 2 {
                continue;
            }
            let original = same.iter().find(|name| states.get(*name).is_some_and(|state| state.id == id)).unwrap_or(&same[0]).clone();
            for name in same.into_iter().filter(|name| *name != original && !self.busy.contains(name)) {
                let id = new_id();
                crate::fs::write_safe(&self.local_path(&name).join(ID_FILE), id.as_bytes())?;
                local.insert(name, Some(id));
            }
        }

        // Renames
        for old in states.keys().cloned().collect::<Vec<_>>() {
            let id = Some(states[&old].id.clone());
            let renamed_to = |instances: &BTreeMap<String, Option<String>>| {
                instances.iter().find(|(name, other)| **other == id && !states.contains_key(*name)).map(|(name, _)| name.clone())
            };
            let (new, result) = if !local.contains_key(&old) && cloud.get(&old) == Some(&id) {
                // Renamed here
                let Some(new) = renamed_to(&local).filter(|new| !cloud.contains_key(new) && !self.busy.contains(new)) else {
                    continue;
                };
                let result = fs::rename(self.cloud_path(&old), self.cloud_path(&new));
                if result.is_ok() {
                    cloud.remove(&old);
                    cloud.insert(new.clone(), id);
                }
                (new, result)
            } else if local.get(&old) == Some(&id) && !self.cloud_path(&old).exists() && !self.busy.contains(&old) {
                // Renamed on another computer
                let Some(new) = renamed_to(&cloud).filter(|new| !local.contains_key(new)) else {
                    continue;
                };
                let result = (self.rename_local)(&old, &new);
                if result.is_ok() {
                    local.remove(&old);
                    local.insert(new.clone(), id);
                    followed.renamed += 1;
                }
                (new, result)
            } else {
                continue;
            };
            if let Err(err) = result {
                followed.errors.push(format!("Unable to rename instance '{old}' to '{new}': {err}"));
                failed.extend([old, new]);
                continue;
            }
            fs::rename(self.state_path(&old), self.state_path(&new))?;
            let state = states.remove(&old).unwrap_or_default();
            states.insert(new, state);
            dealt_with.push(old);
        }

        // Deletes
        for (name, state) in &states {
            if self.busy.contains(name) || failed.contains(name) {
                continue;
            }
            if let Err(err) = self.follow_delete(name, state, &mut local, &mut cloud, &mut dealt_with, followed) {
                followed.errors.push(format!("Unable to follow the delete of instance '{name}': {err}"));
                failed.insert(name.clone());
            }
        }

        // Two different instances that happen to have the same name: keep both.
        let clashes: Vec<String> = local.iter()
            .filter(|(name, id)| id.is_some() && cloud.get(*name).is_some_and(|there| there.is_some() && there != *id))
            .map(|(name, _)| name.clone()).collect();
        for name in clashes {
            if self.busy.contains(&name) {
                cloud.remove(&name);
                local.remove(&name);
                continue;
            }
            let new = (2..).map(|n| format!("{name} ({n})"))
                .find(|new| !self.local_path(new).exists() && !self.cloud_path(new).exists())
                .unwrap_or_default();
            if let Err(err) = (self.rename_local)(&name, &new) {
                followed.errors.push(format!("Unable to rename instance '{name}' to '{new}': {err}"));
                failed.insert(name);
                continue;
            }
            let id = local.remove(&name).flatten();
            local.insert(new, id);
        }

        // A name that is in use again is no longer deleted.
        dealt_with.extend(self.deleted.iter().filter(|name| local.contains_key(*name)).cloned());

        let mut names: BTreeSet<String> = local.keys().cloned().collect();
        names.extend(cloud.into_keys().filter(|name| !self.deleted.contains(name) || dealt_with.contains(name)));
        names.retain(|name| !self.busy.contains(name) && !failed.contains(name));
        Ok((names, dealt_with))
    }

    /// Follows the delete of one instance that was synced before, if it was deleted on either side.
    fn follow_delete(
        &self,
        name: &str,
        state: &InstanceSyncState,
        local: &mut BTreeMap<String, Option<String>>,
        cloud: &mut BTreeMap<String, Option<String>>,
        dealt_with: &mut Vec<String>,
        followed: &mut Followed,
    ) -> io::Result<()> {
        let deleted_here = self.deleted.contains(name);
        match (local.get(name).cloned(), cloud.get(name).cloned()) {
            (None, Some(_)) => {
                // Only a delete in Pandora is followed. If the folder went missing in another
                // way, it's copied back.
                if deleted_here {
                    self.delete_from_cloud(name, state)?;
                    cloud.remove(name);
                    dealt_with.push(name.to_string());
                }
                self.forget(name)
            },
            (Some(_), None) if !self.cloud_path(name).exists() => {
                // Deleted on another computer. If it was played here since, it's kept and copied up again.
                if self.is_unchanged(&self.local_path(name), state)? {
                    recently_deleted::move_in(self.directories, &self.local_path(name))?;
                    local.remove(name);
                    followed.deleted += 1;
                }
                self.forget(name)
            },
            (Some(here), Some(there)) => {
                let replaced_there = there.is_some_and(|id| id != state.id);
                if here.as_ref().map_or(deleted_here, |id| *id != state.id) {
                    // Deleted here, and then a new one was made with the same name.
                    if !replaced_there {
                        self.delete_from_cloud(name, state)?;
                        cloud.remove(name);
                    }
                    self.forget(name)
                } else if replaced_there {
                    // The same, but on another computer.
                    recently_deleted::move_in(self.directories, &self.local_path(name))?;
                    local.remove(name);
                    followed.deleted += 1;
                    self.forget(name)
                } else {
                    Ok(())
                }
            },
            (None, None) => {
                if deleted_here {
                    dealt_with.push(name.to_string());
                }
                self.forget(name)
            },
            _ => Ok(()),
        }
    }

    /// Deletes an instance from the sync folder. If another computer changed it since the last
    /// sync, that version goes to Recently deleted here.
    fn delete_from_cloud(&self, name: &str, state: &InstanceSyncState) -> io::Result<()> {
        let path = self.cloud_path(name);
        if self.is_unchanged(&path, state)? {
            fs::remove_dir_all(path)
        } else {
            recently_deleted::move_in(self.directories, &path).map(|_| ())
        }
    }

    /// Syncs the files, settings and stats of one instance both ways.
    fn sync_instance(&self, name: &str, followed: &mut Followed) -> io::Result<()> {
        let local = self.local_path(name);
        let cloud = self.cloud_path(name);
        let state: Option<InstanceSyncState> = read_json(&self.state_path(name));
        let in_cloud = cloud.join(INFO_FILE).is_file();

        if !local.exists() {
            if !in_cloud {
                return Ok(());
            }
            // Copied to a temporary folder first, so the launcher only sees it once it's complete.
            let temp = self.directories.temp_dir.join("instance_sync").join(name);
            _ = fs::remove_dir_all(&temp);
            let state = self.sync_contents(name, &temp, &cloud, None)?;
            crate::fs::rename_with_fallback_across_devices(&temp, &local)?;
            write_json(&self.state_path(name), &state)?;
            followed.added += 1;
            return Ok(());
        }
        if !local.join(INFO_FILE).is_file() {
            return Ok(());
        }
        if state.is_some() && !in_cloud {
            // Renamed or deleted on another computer, or not fully there yet.
            // The next full sync deals with it.
            log::info!("Not syncing instance {name:?} yet, its copy in the sync folder isn't complete");
            return Ok(());
        }

        fs::create_dir_all(&cloud)?;
        let state = self.sync_contents(name, &local, &cloud, state)?;
        write_json(&self.state_path(name), &state)
    }

    fn sync_contents(&self, name: &str, local: &Path, cloud: &Path, before: Option<InstanceSyncState>) -> io::Result<InstanceSyncState> {
        let settings_here = read_settings(local);
        let settings_there = read_settings(cloud).map(shared_settings);
        let stats_before = before.as_ref().map(|before| before.stats.clone());

        let mut state = match before {
            Some(before) => before,
            // The first sync of an instance that is on both sides. Combining the two would bring
            // back old versions of updated mods, so the side that was used last is copied as it
            // is. That's done by treating the other side as what both had before.
            None if settings_here.is_some() && settings_there.is_some() => {
                let (here, there) = (scan(local)?, scan(cloud)?);
                let newest = |files: &BTreeMap<String, crate::cloud_sync::FileStamp>| {
                    files.iter().filter(|(path, _)| !is_synced_separately(path)).map(|(_, stamp)| stamp.modified).max()
                };
                let here_is_newer = newest(&here.files) >= newest(&there.files);
                InstanceSyncState {
                    files: SyncState { files: if here_is_newer { there.files } else { here.files } },
                    settings: if here_is_newer { settings_there.clone() } else { settings_here.clone().map(shared_settings) }.unwrap_or_default(),
                    ..Default::default()
                }
            },
            None => InstanceSyncState::default(),
        };

        state.id = match (read_id(local), read_id(cloud)) {
            (Some(id), _) | (None, Some(id)) => id,
            (None, None) if state.id.is_empty() => new_id(),
            (None, None) => state.id,
        };

        let trash = FileBatch::new(self.directories, local, format!("{name} (files replaced by sync)"));
        let summary = two_way_sync(local, cloud, &mut state.files, &is_synced_separately, &|path| trash.move_in(path))?;
        if summary != Default::default() {
            log::info!("Synced instance {name:?}: {summary:?}");
        }
        if summary.deleted_here > 0 {
            remove_empty_worlds(local);
        }
        if summary.deleted_in_cloud > 0 {
            remove_empty_worlds(cloud);
        }

        let stats_here: Option<InstanceStats> = read_json(&local.join(STATS_FILE));
        let stats_there: Option<InstanceStats> = read_json(&cloud.join(STATS_FILE));
        state.stats = match (&stats_here, &stats_there) {
            (Some(here), Some(there)) => merge_stats(here, there, stats_before.as_ref()),
            (here, there) => here.as_ref().or(there.as_ref()).cloned().unwrap_or_default(),
        };
        if stats_here.as_ref() != Some(&state.stats) {
            write_json(&local.join(STATS_FILE), &state.stats)?;
        }
        if stats_there.as_ref() != Some(&state.stats) {
            write_json(&cloud.join(STATS_FILE), &state.stats)?;
        }

        for side in [local, cloud] {
            if read_id(side).as_ref() != Some(&state.id) {
                crate::fs::write_safe(&side.join(ID_FILE), state.id.as_bytes())?;
            }
        }

        // The settings go last, because a folder only counts as an instance once they are there.
        state.settings = match (settings_here.clone().map(shared_settings), &settings_there) {
            (Some(here), Some(there)) => merge_settings(&here, there, &state.settings),
            (Some(here), None) => here,
            (None, Some(there)) => there.clone(),
            (None, None) => return Err(io::Error::other(format!("Unable to read the settings of instance {name:?}"))),
        };
        let mut merged_here = state.settings.clone();
        for (key, value) in settings_here.iter().flatten() {
            if COMPUTER_SETTINGS.contains(&key.as_str()) {
                merged_here.insert(key.clone(), value.clone());
            }
        }
        if settings_here.as_ref() != Some(&merged_here) {
            write_json(&local.join(INFO_FILE), &merged_here)?;
        }
        if read_settings(cloud).as_ref() != Some(&state.settings) {
            write_json(&cloud.join(INFO_FILE), &state.settings)?;
        }
        Ok(state)
    }
}

/// Removes the empty folders that deleted worlds leave behind, which would show up as broken worlds.
fn remove_empty_worlds(instance: &Path) {
    for entry in fs::read_dir(instance.join(".minecraft").join("saves")).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|file_type| file_type.is_dir())
            && walkdir::WalkDir::new(entry.path()).into_iter().all(|entry| entry.is_ok_and(|entry| entry.file_type().is_dir()))
        {
            _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// The parts of the backend that instance sync uses, so it can run on its own task.
#[derive(Clone)]
pub struct InstanceSyncContext {
    directories: Arc<LauncherDirectories>,
    config: Arc<Mutex<Persistent<BackendConfig>>>,
    instance_state: Arc<RwLock<BackendStateInstances>>,
    /// Windows can't rename a folder that has watched folders in it.
    #[cfg_attr(not(windows), allow(dead_code))]
    file_watching: Arc<RwLock<BackendStateFileWatching>>,
    send: FrontendHandle,
}

impl InstanceSyncContext {
    pub fn new(backend: &BackendState) -> Self {
        Self {
            directories: backend.directories.clone(),
            config: backend.config.clone(),
            instance_state: backend.instance_state.clone(),
            file_watching: backend.file_watching.clone(),
            send: backend.send.clone(),
        }
    }

    /// Sets the sync folder chosen in the settings, and syncs with it.
    pub async fn set_folder(self, folder: PathBuf) {
        let instances_dir = fs::canonicalize(&self.directories.instances_dir).unwrap_or_else(|_| self.directories.instances_dir.to_path_buf());
        if fs::canonicalize(&folder).is_ok_and(|folder| folder.starts_with(&instances_dir) || instances_dir.starts_with(&folder)) {
            self.send.send_warning("The instance sync folder and the instances folder can't be inside each other");
            return;
        }
        *FOLDER.write() = Some(folder);
        self.sync_all(true).await;
    }

    /// Syncs every few minutes while no game is running.
    pub async fn run_timer(self) {
        loop {
            tokio::time::sleep(TIMER).await;
            if self.names(|instance| is_running(instance) || is_launching(instance)).is_empty() {
                self.clone().sync_all(false).await;
            }
        }
    }

    /// Remembers that an instance was deleted or renamed in Pandora on this computer, and follows
    /// that in the sync folder.
    pub fn deleted_or_renamed(self, instance_dir: &Path) {
        if let Some(name) = instance_dir.file_name() {
            let name = name.to_string_lossy().into_owned();
            self.config.lock().modify(|config| _ = config.deleted_instances.insert(name));
            tokio::task::spawn(self.sync_all(false));
        }
    }

    fn names(&self, filter: impl Fn(&Instance) -> bool) -> HashSet<String> {
        self.instance_state.read().instances.iter()
            .filter(|instance| filter(instance))
            .filter_map(|instance| Some(instance.root_path.file_name()?.to_string_lossy().into_owned()))
            .collect()
    }

    /// Runs `sync` on its own thread, while no other sync runs.
    async fn run<T: Send + 'static>(
        &self,
        include_launching: bool,
        sync: impl FnOnce(&InstanceSync) -> io::Result<T> + Send + 'static,
    ) -> io::Result<Option<T>> {
        let _guard = SYNC_LOCK.lock().await;
        let Some(folder) = FOLDER.read().clone() else {
            return Ok(None);
        };
        let context = self.clone();
        tokio::task::spawn_blocking(move || {
            let deleted = context.config.lock().get().deleted_instances.clone();
            sync(&InstanceSync {
                directories: &context.directories,
                cloud: &folder,
                busy: &context.names(|instance| is_running(instance) || (!include_launching && is_launching(instance))),
                deleted: &deleted,
                rename_local: &|old, new| context.rename_local(old, new),
            }).map(Some)
        }).await.map_err(io::Error::other)?
    }

    fn rename_local(&self, old: &str, new: &str) -> io::Result<()> {
        #[cfg(windows)]
        if let Some(id) = self.instance_state.read().instances.iter().find(|instance| instance.name == old).map(|instance| instance.id) {
            self.file_watching.write().unwatch_subdirectories_of_instance(id);
        }
        fs::rename(self.directories.instances_dir.join(old), self.directories.instances_dir.join(new))
    }

    /// Syncs all instances that aren't running, and returns whether that worked. With
    /// `show_errors`, tells the user when it didn't.
    pub async fn sync_all(self, show_errors: bool) -> bool {
        let mut errors = Vec::new();
        let mut followed = Followed::default();

        match self.run(false, |sync| {
            let mut followed = Followed::default();
            let result = sync.follow_renames_and_deletes(&mut followed)?;
            Ok((result, followed))
        }).await {
            Ok(Some(((names, dealt_with), renames_and_deletes))) => {
                followed = renames_and_deletes;
                errors.append(&mut followed.errors);
                if !dealt_with.is_empty() {
                    self.config.lock().modify(|config| config.deleted_instances.retain(|name| !dealt_with.contains(name)));
                }
                // One at a time, so that a launch never waits for more than one instance.
                for name in names {
                    let error_name = name.clone();
                    match self.run(false, move |sync| {
                        let mut followed = Followed::default();
                        if !sync.busy.contains(&name) {
                            sync.sync_instance(&name, &mut followed)?;
                        }
                        Ok(followed.added)
                    }).await {
                        Ok(added) => followed.added += added.unwrap_or(0),
                        Err(err) => errors.push(format!("Unable to sync instance '{error_name}': {err}")),
                    }
                }
            },
            Ok(None) => return false,
            Err(err) => errors.push(format!("Unable to sync instances: {err}")),
        }

        let worked = errors.is_empty();
        for error in errors {
            log::error!("{error}");
            if show_errors {
                self.send.send_error(error);
            }
        }
        let changes: Vec<String> = [(followed.added, "added"), (followed.renamed, "renamed"), (followed.deleted, "moved to Recently Deleted")]
            .into_iter().filter(|(count, _)| *count > 0).map(|(count, what)| format!("{count} {what}")).collect();
        if !changes.is_empty() {
            self.send.send_info(format!("Instances synced from your other computers: {}", changes.join(", ")));
        }
        worked
    }

    /// Syncs one instance, before it launches or after its game closed.
    pub async fn sync_one(self, instance_dir: Arc<Path>) {
        let Some(name) = instance_dir.file_name().map(|name| name.to_string_lossy().into_owned()) else {
            return;
        };
        let result = self.run(true, {
            let name = name.clone();
            move |sync| if sync.busy.contains(&name) { Ok(()) } else { sync.sync_instance(&name, &mut Followed::default()) }
        }).await;
        if let Err(err) = result {
            self.send.send_error(format!("Unable to sync instance '{name}': {err}"));
        }
        // Don't wait for the file watcher to notice, the instance may be about to launch.
        if let Some(instance) = self.instance_state.write().instances.iter_mut().find(|instance| instance.root_path == instance_dir) {
            instance.configuration.mark_changed(&instance_dir.join(INFO_FILE));
            instance.stats.mark_changed(&instance_dir.join(STATS_FILE));
        }
    }
}

fn is_running(instance: &Instance) -> bool {
    !instance.processes.is_empty() || !instance.closing_processes.is_empty()
}

fn is_launching(instance: &Instance) -> bool {
    instance.launch_keepalive.as_ref().is_some_and(|keepalive| keepalive.is_alive())
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    /// Computers that share one sync folder.
    struct Computers(PathBuf);

    impl Computers {
        fn new(test: &str) -> Self {
            let root = std::env::temp_dir().join(format!("pandora-instance-sync-{test}-{}", std::process::id()));
            _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("cloud")).unwrap();
            Self(root)
        }

        fn cloud(&self) -> PathBuf {
            self.0.join("cloud")
        }

        fn computer(&self, name: &str) -> Computer {
            let directories = LauncherDirectories::new(self.0.join(name).into());
            fs::create_dir_all(&directories.instances_dir).unwrap();
            Computer { directories, cloud: self.cloud(), deleted: BTreeSet::new(), busy: HashSet::new() }
        }
    }

    impl Drop for Computers {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Computer {
        directories: LauncherDirectories,
        cloud: PathBuf,
        deleted: BTreeSet<String>,
        busy: HashSet<String>,
    }

    impl Computer {
        fn instance(&self, name: &str) -> PathBuf {
            self.directories.instances_dir.join(name)
        }

        fn create(&self, name: &str) {
            write(self.instance(name).join(INFO_FILE), r#"{"minecraft_version":"1.21"}"#, 1000);
            write(self.instance(name).join(".minecraft/mods/a.jar"), name, 1000);
        }

        /// What Pandora does when the user deletes an instance.
        fn delete(&mut self, name: &str) {
            recently_deleted::move_in(&self.directories, &self.instance(name)).unwrap();
            self.deleted.insert(name.to_string());
        }

        /// What Pandora does when the user renames an instance.
        fn rename(&mut self, old: &str, new: &str) {
            fs::rename(self.instance(old), self.instance(new)).unwrap();
            self.deleted.insert(old.to_string());
        }

        fn try_sync(&mut self) -> io::Result<Followed> {
            let mut followed = Followed::default();
            let sync = InstanceSync {
                directories: &self.directories,
                cloud: &self.cloud,
                busy: &self.busy,
                deleted: &self.deleted,
                rename_local: &|old, new| fs::rename(self.instance(old), self.instance(new)),
            };
            let (names, dealt_with) = sync.follow_renames_and_deletes(&mut followed)?;
            for name in names {
                sync.sync_instance(&name, &mut followed)?;
            }
            self.deleted.retain(|name| !dealt_with.contains(name));
            assert_eq!(followed.errors, Vec::<String>::new());
            Ok(followed)
        }

        fn sync(&mut self) -> Followed {
            self.try_sync().unwrap()
        }

        fn instances(&self) -> Vec<String> {
            list_instances(&self.directories.instances_dir).unwrap().into_keys().collect()
        }

        fn recently_deleted(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(recently_deleted::folder(&self.directories)).into_iter().flatten().flatten()
                .map(|entry| bridge::recently_deleted::split_entry_name(entry.file_name().to_str().unwrap()).unwrap().1.to_string())
                .collect();
            names.sort();
            names
        }
    }

    fn write(path: PathBuf, text: &str, seconds_ago: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let time = SystemTime::now() - Duration::from_secs(seconds_ago);
        fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    }

    fn read(path: PathBuf) -> Option<String> {
        fs::read_to_string(path).ok()
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    /// Two computers that both have the synced instances "One" and "Two".
    fn synced_pair(computers: &Computers) -> (Computer, Computer) {
        let (mut a, mut b) = (computers.computer("a"), computers.computer("b"));
        a.create("One");
        a.create("Two");
        assert_eq!(a.sync(), Followed::default());
        assert_eq!(b.sync(), Followed { added: 2, ..Default::default() });
        assert_eq!(b.instances(), names(&["One", "Two"]));
        (a, b)
    }

    #[test]
    fn new_and_changed_instances_reach_the_other_computer() {
        let computers = Computers::new("changes");
        let (mut a, mut b) = synced_pair(&computers);
        assert_eq!(read(b.instance("One").join(".minecraft/mods/a.jar")).as_deref(), Some("One"));

        // An updated mod: the new file arrives and the old one goes to Recently deleted.
        fs::remove_file(b.instance("One").join(".minecraft/mods/a.jar")).unwrap();
        write(b.instance("One").join(".minecraft/mods/a-2.jar"), "new", 10);
        b.sync();
        assert_eq!(a.sync(), Followed::default());
        assert!(!a.instance("One").join(".minecraft/mods/a.jar").exists());
        assert!(a.instance("One").join(".minecraft/mods/a-2.jar").exists());
        assert_eq!(a.recently_deleted(), names(&["One (files replaced by sync)"]));
    }

    #[test]
    fn renames_are_followed() {
        let computers = Computers::new("renames");
        let (mut a, mut b) = synced_pair(&computers);
        a.rename("One", "Uno");
        assert_eq!(a.sync(), Followed::default());
        assert!(a.deleted.is_empty());
        assert_eq!(list_instances(&computers.cloud()).unwrap().into_keys().collect::<Vec<_>>(), names(&["Two", "Uno"]));

        // Still followed as a rename after it was played on the other computer.
        write(b.instance("One").join(".minecraft/played.txt"), "b", 5);
        assert_eq!(b.sync(), Followed { renamed: 1, ..Default::default() });
        assert_eq!(b.instances(), names(&["Two", "Uno"]));
        assert!(b.recently_deleted().is_empty());
        a.sync();
        assert!(a.instance("Uno").join(".minecraft/played.txt").exists());
    }

    #[test]
    fn deletes_are_followed_into_recently_deleted() {
        let computers = Computers::new("deletes");
        let (mut a, mut b) = synced_pair(&computers);
        a.delete("One");
        a.sync();
        assert!(!computers.cloud().join("One").exists());
        assert_eq!(b.sync(), Followed { deleted: 1, ..Default::default() });
        assert_eq!(b.instances(), names(&["Two"]));
        assert_eq!(b.recently_deleted(), names(&["One"]));

        // Restoring it on one computer brings it back on both.
        let entry = fs::read_dir(recently_deleted::folder(&b.directories)).unwrap().next().unwrap().unwrap().file_name();
        recently_deleted::restore(&b.directories, entry.to_str().unwrap()).unwrap();
        b.sync();
        assert_eq!(a.sync(), Followed { added: 1, ..Default::default() });
        assert_eq!(a.instances(), names(&["One", "Two"]));
    }

    #[test]
    fn deleted_elsewhere_but_played_here_is_kept() {
        let computers = Computers::new("delete-played");
        let (mut a, mut b) = synced_pair(&computers);
        a.delete("One");
        a.sync();
        write(b.instance("One").join(".minecraft/saves/World/level.dat"), "played", 5);
        assert_eq!(b.sync(), Followed::default());
        assert_eq!(b.instances(), names(&["One", "Two"]));
        assert_eq!(a.sync(), Followed { added: 1, ..Default::default() });
    }

    #[test]
    fn missing_folders_never_delete_anything() {
        let computers = Computers::new("missing");
        let (mut a, mut b) = synced_pair(&computers);

        // Not deleted in Pandora, so the folder comes back.
        fs::remove_dir_all(a.instance("One")).unwrap();
        assert_eq!(a.sync(), Followed { added: 1, ..Default::default() });

        // A cloud drive that isn't there, or is empty.
        fs::rename(computers.cloud(), computers.0.join("away")).unwrap();
        assert!(b.try_sync().is_err());
        fs::create_dir_all(computers.cloud()).unwrap();
        assert!(b.try_sync().is_err());
        assert_eq!(b.instances(), names(&["One", "Two"]));
        assert_eq!(a.instances(), names(&["One", "Two"]));
    }

    #[test]
    fn running_instances_are_left_alone() {
        let computers = Computers::new("running");
        let (mut a, mut b) = synced_pair(&computers);
        a.delete("One");
        write(a.instance("Two").join(".minecraft/new.txt"), "a", 5);
        a.sync();
        b.busy = HashSet::from(["One".to_string(), "Two".to_string()]);
        assert_eq!(b.sync(), Followed::default());
        assert_eq!(b.instances(), names(&["One", "Two"]));
        assert!(!b.instance("Two").join(".minecraft/new.txt").exists());

        b.busy.clear();
        assert_eq!(b.sync(), Followed { deleted: 1, ..Default::default() });
        assert!(b.instance("Two").join(".minecraft/new.txt").exists());
    }

    #[test]
    fn first_sync_takes_the_side_used_last() {
        let computers = Computers::new("first");
        let (mut a, mut b) = (computers.computer("a"), computers.computer("b"));
        a.create("Pack");
        b.create("Pack");
        write(a.instance("Pack").join(".minecraft/mods/voxy-1.jar"), "old", 900);
        write(b.instance("Pack").join(".minecraft/mods/voxy-2.jar"), "new", 100);
        a.sync();
        b.sync();
        a.sync();
        for computer in [&a, &b] {
            assert!(!computer.instance("Pack").join(".minecraft/mods/voxy-1.jar").exists());
            assert!(computer.instance("Pack").join(".minecraft/mods/voxy-2.jar").exists());
        }
        assert_eq!(a.recently_deleted(), names(&["Pack (files replaced by sync)"]));
        assert_eq!(read_id(&a.instance("Pack")), read_id(&b.instance("Pack")));
    }

    #[test]
    fn duplicates_and_same_names_stay_separate() {
        let computers = Computers::new("duplicates");
        let (mut a, mut b) = synced_pair(&computers);

        // A duplicate has the id of the original.
        write(a.instance("A copy").join(INFO_FILE), "{}", 10);
        fs::copy(a.instance("One").join(ID_FILE), a.instance("A copy").join(ID_FILE)).unwrap();
        a.sync();
        assert_ne!(read_id(&a.instance("A copy")), read_id(&a.instance("One")));
        assert_eq!(b.sync(), Followed { added: 1, ..Default::default() });

        // Deleted, and made again with the same name.
        a.delete("One");
        a.create("One");
        write(a.instance("One").join(".minecraft/mods/a.jar"), "remade", 5);
        a.sync();
        assert_eq!(b.sync(), Followed { added: 1, deleted: 1, ..Default::default() });
        assert_eq!(read(b.instance("One").join(".minecraft/mods/a.jar")).as_deref(), Some("remade"));
        assert_eq!(b.recently_deleted(), names(&["One"]));
    }

    #[test]
    fn settings_and_playtime_are_merged() {
        let computers = Computers::new("settings");
        let (mut a, mut b) = synced_pair(&computers);
        let stats = |secs, played| format!(r#"{{"total_playtime_secs":{secs},"session_count":1,"last_played_unix_ms":{played}}}"#);
        write(a.instance("One").join(STATS_FILE), &stats(100, 1), 50);
        a.sync();
        b.sync();

        // Both computers change something before either syncs.
        write(a.instance("One").join(INFO_FILE), r#"{"minecraft_version":"1.21","group":"Friends","jvm_binary":{"enabled":true,"path":"/mac/java"}}"#, 5);
        write(a.instance("One").join(STATS_FILE), &stats(130, 10), 5);
        write(b.instance("One").join(INFO_FILE), r#"{"minecraft_version":"26.1","jvm_binary":{"enabled":true,"path":"C:/java"}}"#, 5);
        write(b.instance("One").join(STATS_FILE), &stats(107, 20), 5);
        a.sync();
        b.sync();
        a.sync();

        for (computer, java) in [(&a, "/mac/java"), (&b, "C:/java")] {
            let settings = read_settings(&computer.instance("One")).unwrap();
            assert_eq!(settings["minecraft_version"], "26.1");
            assert_eq!(settings["group"], "Friends");
            assert_eq!(settings["jvm_binary"]["path"], java);
            let stats: InstanceStats = read_json(&computer.instance("One").join(STATS_FILE)).unwrap();
            assert_eq!((stats.total_playtime_secs, stats.last_played_unix_ms), (137, Some(20)));
        }
        assert!(!read_settings(&computers.cloud().join("One")).unwrap().contains_key("jvm_binary"));
    }

    #[test]
    fn deleted_worlds_leave_no_empty_folder() {
        let computers = Computers::new("worlds");
        let (mut a, mut b) = (computers.computer("a"), computers.computer("b"));
        a.create("One");
        write(a.instance("One").join(".minecraft/saves/World/region/r.0.0.mca"), "x", 100);
        a.sync();
        b.sync();
        fs::remove_dir_all(a.instance("One").join(".minecraft/saves/World")).unwrap();
        a.sync();
        b.sync();
        assert!(!b.instance("One").join(".minecraft/saves/World").exists());
    }
}
