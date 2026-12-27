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
//! - Which mods are on, and which version of a mod is used if there are more, is up to each
//!   computer, see [`crate::mod_switches`].
//! - Playtime from all computers is added up.
//! - Where mods and other content came from is shared too, in one file for all instances
//!   ([`SOURCES_FILE`]), because Pandora keeps that by the hash of the file and not in the instance.
//!
//! What was last synced is kept per instance in the `instance_sync` folder in the launcher folder.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bridge::{
    handle::{BackendHandle, FrontendHandle},
    message::MessageToBackend,
};
use parking_lot::{Mutex, RwLock};
use schema::backend_config::BackendConfig;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    BackendState, BackendStateFileWatching, BackendStateInstances,
    cloud_sync::{
        PendingSync, SYNC_LOCK, SyncState, SyncSummary, are_nested, is_protected, scan_instance, two_way_sync_instance,
    },
    directories::LauncherDirectories,
    instance::{Instance, InstanceStats},
    mod_metadata::{ModMetadataManager, SyncedSources},
    mod_switches::Switches,
    persistent::Persistent,
    recently_deleted::{self, FileBatch},
};

/// The instance sync folder chosen in the settings.
static FOLDER: RwLock<Option<PathBuf>> = RwLock::new(None);

const TIMER: Duration = Duration::from_secs(5 * 60);

pub(crate) const ID_FILE: &str = ".pandora_sync_id";
const INFO_FILE: &str = "info_v1.json";
const STATS_FILE: &str = "stats_v1.json";

/// The file in the sync folder with the sources of all content.
const SOURCES_FILE: &str = ".pandora_content_sources.json";

/// Settings in `info_v1.json` that point at files on this computer or only fit this computer.
const COMPUTER_SETTINGS: &[&str] = &[
    "jvm_binary",
    "system_libraries",
    "wrapper_command",
    "linux_wrapper",
    "mod_versions",
];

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
    /// Which mods were on.
    #[serde(default)]
    switches: Switches,
}

/// Changes made on other computers that were followed here, and what couldn't be followed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Followed {
    added: usize,
    renamed: usize,
    deleted: usize,
    /// Worlds that were played on two computers.
    conflicts: Vec<String>,
    errors: Vec<String>,
}

fn is_synced_separately(relative: &str) -> bool {
    matches!(relative, ID_FILE | INFO_FILE | STATS_FILE) || crate::undo_update::is_undo_file(relative)
}

/// The hidden instance of the Quick play page, which every computer makes for itself.
fn is_quick_play(name: &str) -> bool {
    name == schema::quickplay::INSTANCE_NAME
}

/// Forgets what was synced with another folder than `cloud`.
fn forget_other_folder(directories: &LauncherDirectories, cloud: &Path) -> io::Result<()> {
    let state_dir = state_dir(directories);
    let folder_file = state_dir.join("folder.txt");
    let cloud = cloud.to_string_lossy();
    if fs::read_to_string(&folder_file).ok().as_deref() != Some(&*cloud) {
        _ = fs::remove_dir_all(&state_dir);
        crate::fs::write_safe(&folder_file, cloud.as_bytes())?;
    }
    Ok(())
}

/// The sync folder, if one is set.
pub fn sync_folder() -> Option<PathBuf> {
    FOLDER.read().clone()
}

fn state_dir(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join("instance_sync")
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
        if !is_quick_play(&name)
            && !name.starts_with('.')
            && entry.file_type()?.is_dir()
            && entry.path().join(INFO_FILE).is_file()
        {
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
    keys.into_iter()
        .filter_map(|key| {
            let side = if here.get(key) == before.get(key) { there } else { here };
            side.get(key).map(|value| (key.clone(), value.clone()))
        })
        .collect()
}

/// Adds what each side played since `before`. Without a last sync, both started from the same copy.
fn merge_stats(here: &InstanceStats, there: &InstanceStats, before: Option<&InstanceStats>) -> InstanceStats {
    let merge = |here: u64, there: u64, before: Option<u64>| match before {
        Some(before) => here.saturating_add(there.saturating_sub(before)),
        None => here.max(there),
    };
    InstanceStats {
        total_playtime_secs: merge(
            here.total_playtime_secs,
            there.total_playtime_secs,
            before.map(|b| b.total_playtime_secs),
        ),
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

    fn state_path(&self, name: &str) -> PathBuf {
        state_dir(self.directories).join(format!("{name}.json"))
    }

    fn forget(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.state_path(name)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    /// Loads what is known from the last sync.
    fn load_states(&self) -> io::Result<BTreeMap<String, InstanceSyncState>> {
        let mut states = BTreeMap::new();
        for entry in fs::read_dir(state_dir(self.directories))? {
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
        let files = scan_instance(instance)?.files;
        let before = state.files.instance_files();
        // Files that a `.voxy` database removed itself are still known.
        Ok(before.keys().all(|path| files.contains_key(path) || is_protected(path))
            && files.iter().all(|(path, stamp)| {
                is_synced_separately(path) || before.get(path).is_some_and(|before| before.same_as(stamp))
            }))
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
            return Err(io::Error::other(
                "The instance sync folder is empty although it had instances before, so nothing was synced",
            ));
        }

        // A duplicated instance also has the id of the original. The original keeps it.
        let ids: Vec<String> = local.values().flatten().cloned().collect();
        for id in ids {
            let same: Vec<String> = local
                .iter()
                .filter(|(_, other)| other.as_ref() == Some(&id))
                .map(|(name, _)| name.clone())
                .collect();
            if same.len() < 2 {
                continue;
            }
            let original = same
                .iter()
                .find(|name| states.get(*name).is_some_and(|state| state.id == id))
                .unwrap_or(&same[0])
                .clone();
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
                instances
                    .iter()
                    .find(|(name, other)| **other == id && !states.contains_key(*name))
                    .map(|(name, _)| name.clone())
            };
            let (new, result) = if !local.contains_key(&old) && cloud.get(&old) == Some(&id) {
                // Renamed here
                let Some(new) = renamed_to(&local).filter(|new| !cloud.contains_key(new) && !self.busy.contains(new))
                else {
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
        let clashes: Vec<String> = local
            .iter()
            .filter(|(name, id)| id.is_some() && cloud.get(*name).is_some_and(|there| there.is_some() && there != *id))
            .map(|(name, _)| name.clone())
            .collect();
        for name in clashes {
            if self.busy.contains(&name) {
                cloud.remove(&name);
                local.remove(&name);
                continue;
            }
            let new = (2..)
                .map(|n| format!("{name} ({n})"))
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
            (None, Some(there)) => {
                // Only a delete in Pandora is followed. If the folder went missing in another
                // way, it's copied back.
                if deleted_here {
                    // Another computer may have made a new one with the same name since.
                    if there.is_none_or(|id| id == state.id) {
                        self.delete_from_cloud(name, state)?;
                        cloud.remove(name);
                    }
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

    /// Syncs where content came from both ways, for all instances at once. Returns whether
    /// anything changed on this computer.
    fn sync_sources(&self, mod_metadata_manager: &ModMetadataManager) -> io::Result<bool> {
        let path = self.cloud.join(SOURCES_FILE);
        // Not an instance, which would be a .json file.
        let state_path = state_dir(self.directories).join("content_sources");

        let there: Option<SyncedSources> = match fs::read(&path) {
            // Every computer adds what it knows again, so a broken file can be replaced.
            Ok(data) => serde_json::from_slice(&data)
                .inspect_err(|err| log::error!("Replacing the content sources in the sync folder: {err}"))
                .ok(),
            Err(err) if err.kind() == io::ErrorKind::NotFound && self.cloud.is_dir() => None,
            Err(err) => return Err(err),
        };
        let before: Option<SyncedSources> = read_json(&state_path);

        let (merged, changed) = mod_metadata_manager.sync_content_sources(
            there.as_ref().unwrap_or(&Default::default()),
            before.as_ref().unwrap_or(&Default::default()),
        );
        if there.as_ref() != Some(&merged) {
            write_json(&path, &merged)?;
        }
        if before.as_ref() != Some(&merged) {
            write_json(&state_path, &merged)?;
        }
        Ok(changed)
    }

    /// Syncs the files, settings and stats of one instance both ways.
    fn sync_instance(&self, name: &str, followed: &mut Followed) -> io::Result<()> {
        if is_quick_play(name) {
            return Ok(());
        }
        let local = self.local_path(name);
        let cloud = self.cloud_path(name);
        let state: Option<InstanceSyncState> = read_json(&self.state_path(name));
        let in_cloud = cloud.join(INFO_FILE).is_file();

        if !local.exists() {
            // It can be deleted or renamed here while a sync of all instances is going on.
            if !in_cloud || self.deleted.contains(name) {
                return Ok(());
            }
            // Copied to a temporary folder first, so the launcher only sees it once it's complete.
            let temp = self.directories.temp_dir.join("instance_sync").join(name);
            _ = fs::remove_dir_all(&temp);
            let (state, summary, _) = self.sync_contents(name, &temp, &cloud, None)?;
            if let Some(error) = summary.error() {
                return Err(io::Error::other(error));
            }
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

        if let (Some(here), Some(there)) = (read_id(&local), read_id(&cloud))
            && here != there
        {
            log::info!("Not syncing instance {name:?} yet, the sync folder has another one with that name");
            return Ok(());
        }

        fs::create_dir_all(&cloud)?;
        let (state, summary, turned_off) = self.sync_contents(name, &local, &cloud, state)?;
        write_json(&self.state_path(name), &state)?;
        followed.conflicts.extend(
            summary
                .conflict_messages()
                .chain(summary.waiting_message())
                .chain(turned_off)
                .map(|message| format!("Instance '{name}': {message}")),
        );
        summary.error().map_or(Ok(()), |error| Err(io::Error::other(error)))
    }

    fn sync_contents(
        &self,
        name: &str,
        local: &Path,
        cloud: &Path,
        before: Option<InstanceSyncState>,
    ) -> io::Result<(InstanceSyncState, SyncSummary, Vec<String>)> {
        let (settings_here, settings_there) = (read_settings(local), read_settings(cloud).map(shared_settings));
        let trash = FileBatch::new(self.directories, local, format!("{name} (files replaced by sync)"));
        let stats_before = before.as_ref().map(|before| before.stats.clone());

        let mut state = match before {
            Some(before) => before,
            // The first sync of an instance that is on both sides. The two are combined, except
            // for the mods. That would bring back old versions of updated mods, so the mods of the
            // side that was used last are copied as they are. That's done by treating the mods of
            // the other side as what both had before.
            None if settings_here.is_some() && settings_there.is_some() => {
                let (here, there) = (scan_instance(local)?, scan_instance(cloud)?);
                let newest = |files: &BTreeMap<String, crate::cloud_sync::FileStamp>| {
                    files
                        .iter()
                        .filter(|(path, _)| !is_synced_separately(path))
                        .map(|(_, stamp)| stamp.modified)
                        .max()
                };
                let here_is_newer = newest(&here.files) >= newest(&there.files);
                let there_path = |path: &str| there.path(cloud, path);
                let (mut older, newer) = if here_is_newer {
                    (there.files.clone(), &here.files)
                } else {
                    (here.files, &there.files)
                };
                older.retain(|path, _| path.starts_with(".minecraft/mods/"));
                if here_is_newer {
                    // Only this computer still knows about them once they are gone from the cloud.
                    for path in older
                        .iter()
                        .filter(|(path, stamp)| !newer.get(*path).is_some_and(|newer| newer.same_as(stamp)))
                        .map(|(path, _)| path)
                    {
                        trash.copy_in(&there_path(path), path)?;
                    }
                }
                InstanceSyncState {
                    files: SyncState::new(older),
                    settings: if here_is_newer {
                        settings_there.clone()
                    } else {
                        settings_here.clone().map(shared_settings)
                    }
                    .unwrap_or_default(),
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

        state.switches.read(local);
        let summary = two_way_sync_instance(local, cloud, &mut state.files, &is_synced_separately, &trash)?;
        let turned_off = state.switches.keep(local);
        if summary != Default::default() {
            log::info!("Synced instance {name:?}: {summary:?}");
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
        // Copying the files can take minutes, and the user may have changed a setting meanwhile.
        let (settings_here, settings_there) = (read_settings(local), read_settings(cloud).map(shared_settings));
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
        Ok((state, summary, turned_off))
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
    mod_metadata_manager: Arc<ModMetadataManager>,
    backend: BackendHandle,
    send: FrontendHandle,
}

impl InstanceSyncContext {
    pub fn new(backend: &BackendState) -> Self {
        Self {
            directories: backend.directories.clone(),
            config: backend.config.clone(),
            instance_state: backend.instance_state.clone(),
            file_watching: backend.file_watching.clone(),
            mod_metadata_manager: backend.mod_metadata_manager.clone(),
            backend: backend.self_handle.clone(),
            send: backend.send.clone(),
        }
    }

    /// Sets the sync folder chosen in the settings, and syncs with it.
    pub async fn set_folder(self, folder: PathBuf) {
        if are_nested(&folder, &self.directories.instances_dir) {
            self.send
                .send_warning("The instance sync folder and the instances folder can't be inside each other");
            return;
        }
        *FOLDER.write() = Some(folder);
        self.sync_all(true).await;
    }

    /// Syncs every few minutes while no game is running.
    pub async fn run_timer(self) {
        loop {
            tokio::time::sleep(TIMER).await;
            if self.names(|instance| instance.uses_files() || is_launching(instance)).is_empty() {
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
        self.instance_state
            .read()
            .instances
            .iter()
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
        let _pending = PendingSync::new();
        let _guard = SYNC_LOCK.lock().await;
        let Some(folder) = FOLDER.read().clone() else {
            return Ok(None);
        };
        let context = self.clone();
        tokio::task::spawn_blocking(move || {
            forget_other_folder(&context.directories, &folder)?;
            let deleted = context.config.lock().get().deleted_instances.clone();
            sync(&InstanceSync {
                directories: &context.directories,
                cloud: &folder,
                busy: &context
                    .names(|instance| instance.uses_files() || (!include_launching && is_launching(instance))),
                deleted: &deleted,
                rename_local: &|old, new| context.rename_local(old, new),
            })
            .map(Some)
        })
        .await
        .map_err(io::Error::other)?
    }

    async fn sync_sources(&self) -> io::Result<()> {
        let mod_metadata_manager = self.mod_metadata_manager.clone();
        if self.run(true, move |sync| sync.sync_sources(&mod_metadata_manager)).await? == Some(true) {
            // The sources are already set, but this also loads the content of all instances again.
            self.backend.send(MessageToBackend::LinkContent { links: Vec::new() });
        }
        Ok(())
    }

    fn rename_local(&self, old: &str, new: &str) -> io::Result<()> {
        #[cfg(windows)]
        if let Some(id) = self
            .instance_state
            .read()
            .instances
            .iter()
            .find(|instance| instance.name == old)
            .map(|instance| instance.id)
        {
            self.file_watching.write().unwatch_subdirectories_of_instance(id);
        }
        fs::rename(self.directories.instances_dir.join(old), self.directories.instances_dir.join(new))
    }

    /// Syncs all instances that aren't running, and returns whether that worked. With
    /// `show_errors`, tells the user when it didn't.
    pub async fn sync_all(self, show_errors: bool) -> bool {
        let _pending = PendingSync::new();
        let mut errors = Vec::new();
        let mut followed = Followed::default();

        match self
            .run(false, |sync| {
                let mut followed = Followed::default();
                let result = sync.follow_renames_and_deletes(&mut followed)?;
                Ok((result, followed))
            })
            .await
        {
            Ok(Some(((names, dealt_with), renames_and_deletes))) => {
                followed = renames_and_deletes;
                errors.append(&mut followed.errors);
                if !dealt_with.is_empty() {
                    self.config
                        .lock()
                        .modify(|config| config.deleted_instances.retain(|name| !dealt_with.contains(name)));
                }
                if let Err(err) = self.sync_sources().await {
                    errors.push(format!("Unable to sync where mods were installed from: {err}"));
                }
                // One at a time, so that a launch never waits for more than one instance.
                for name in names {
                    let error_name = name.clone();
                    let result = self
                        .run(false, move |sync| {
                            let mut followed = Followed::default();
                            let result = if sync.busy.contains(&name) {
                                Ok(())
                            } else {
                                sync.sync_instance(&name, &mut followed)
                            };
                            Ok((followed, result))
                        })
                        .await;
                    self.mark_changed(&error_name);
                    let result = match result {
                        Ok(Some((synced, result))) => {
                            followed.added += synced.added;
                            followed.conflicts.extend(synced.conflicts);
                            result
                        },
                        Ok(None) => Ok(()),
                        Err(err) => Err(err),
                    };
                    match result {
                        Ok(()) => {},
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
        for conflict in followed.conflicts {
            self.send.send_warning(conflict);
        }
        let changes: Vec<String> = [
            (followed.added, "added"),
            (followed.renamed, "renamed"),
            (followed.deleted, "moved to Recently Deleted"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
        if !changes.is_empty() {
            self.send
                .send_info(format!("Instances synced from your other computers: {}", changes.join(", ")));
        }
        worked
    }

    /// Syncs one instance, before it launches or after its game closed.
    pub async fn sync_one(self, instance_dir: Arc<Path>) {
        let Some(name) = instance_dir.file_name().map(|name| name.to_string_lossy().into_owned()) else {
            return;
        };
        if let Err(err) = self.sync_sources().await {
            log::error!("Unable to sync where mods were installed from: {err}");
        }
        let result = self
            .run(true, {
                let name = name.clone();
                move |sync| {
                    let mut followed = Followed::default();
                    let result = if sync.busy.contains(&name) {
                        Ok(())
                    } else {
                        sync.sync_instance(&name, &mut followed)
                    };
                    Ok((followed.conflicts, result))
                }
            })
            .await;
        let (conflicts, result) = match result {
            Ok(synced) => synced.unwrap_or((Vec::new(), Ok(()))),
            Err(err) => (Vec::new(), Err(err)),
        };
        for conflict in conflicts {
            self.send.send_warning(conflict);
        }
        if let Err(err) = result {
            self.send.send_error(format!("Unable to sync instance '{name}': {err}"));
        }
        self.mark_changed(&name);
    }

    /// Reads the settings and playtime of an instance again. The file watcher only notices later,
    /// and a setting changed before that, or a launch, would use the old ones.
    fn mark_changed(&self, name: &str) {
        let folder = self.directories.instances_dir.join(name);
        if let Some(instance) = self
            .instance_state
            .write()
            .instances
            .iter_mut()
            .find(|instance| *instance.root_path == *folder)
        {
            instance.configuration.mark_changed(&folder.join(INFO_FILE));
            instance.stats.mark_changed(&folder.join(STATS_FILE));
        }
    }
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
            Computer {
                directories,
                cloud: self.cloud(),
                deleted: BTreeSet::new(),
                busy: HashSet::new(),
            }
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
            forget_other_folder(&self.directories, &self.cloud)?;
            let sync = InstanceSync {
                directories: &self.directories,
                cloud: &self.cloud,
                busy: &self.busy,
                deleted: &self.deleted,
                rename_local: &|old, new| fs::rename(self.instance(old), self.instance(new)),
            };
            let (names, dealt_with) = sync.follow_renames_and_deletes(&mut followed)?;
            let deleted: BTreeSet<String> =
                self.deleted.iter().filter(|name| !dealt_with.contains(name)).cloned().collect();
            for name in names {
                InstanceSync {
                    deleted: &deleted,
                    ..sync
                }
                .sync_instance(&name, &mut followed)?;
            }
            self.deleted = deleted;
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
            let mut names: Vec<String> = fs::read_dir(recently_deleted::folder(&self.directories))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| {
                    bridge::recently_deleted::split_entry_name(entry.file_name().to_str().unwrap())
                        .unwrap()
                        .1
                        .to_string()
                })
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
        assert_eq!(
            b.sync(),
            Followed {
                added: 2,
                ..Default::default()
            }
        );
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
    fn quick_play_is_not_synced() {
        let computers = Computers::new("quick-play");
        let (mut a, mut b) = synced_pair(&computers);
        let name = schema::quickplay::INSTANCE_NAME;
        a.create(name);
        assert_eq!(a.sync(), Followed::default());
        assert!(!computers.cloud().join(name).exists());

        // An earlier version did sync it.
        write(computers.cloud().join(name).join(INFO_FILE), "{}", 1000);
        assert_eq!(b.sync(), Followed::default());
        assert!(!b.instance(name).exists() && a.instance(name).exists());
    }

    #[test]
    fn renames_are_followed() {
        let computers = Computers::new("renames");
        let (mut a, mut b) = synced_pair(&computers);
        a.rename("One", "Uno");
        assert_eq!(a.sync(), Followed::default());
        assert!(a.deleted.is_empty());
        assert_eq!(
            list_instances(&computers.cloud()).unwrap().into_keys().collect::<Vec<_>>(),
            names(&["Two", "Uno"])
        );

        // Still followed as a rename after it was played on the other computer.
        write(b.instance("One").join(".minecraft/played.txt"), "b", 5);
        assert_eq!(
            b.sync(),
            Followed {
                renamed: 1,
                ..Default::default()
            }
        );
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
        assert_eq!(
            b.sync(),
            Followed {
                deleted: 1,
                ..Default::default()
            }
        );
        assert_eq!(b.instances(), names(&["Two"]));
        assert_eq!(b.recently_deleted(), names(&["One"]));

        // Restoring it on one computer brings it back on both.
        let entry = fs::read_dir(recently_deleted::folder(&b.directories))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name();
        recently_deleted::restore(&b.directories, entry.to_str().unwrap()).unwrap();
        b.sync();
        assert_eq!(
            a.sync(),
            Followed {
                added: 1,
                ..Default::default()
            }
        );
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
        assert_eq!(
            a.sync(),
            Followed {
                added: 1,
                ..Default::default()
            }
        );
    }

    #[test]
    fn missing_folders_never_delete_anything() {
        let computers = Computers::new("missing");
        let (mut a, mut b) = synced_pair(&computers);

        // Not deleted in Pandora, so the folder comes back.
        fs::remove_dir_all(a.instance("One")).unwrap();
        assert_eq!(
            a.sync(),
            Followed {
                added: 1,
                ..Default::default()
            }
        );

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
        assert_eq!(
            b.sync(),
            Followed {
                deleted: 1,
                ..Default::default()
            }
        );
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
        assert_eq!(
            b.sync(),
            Followed {
                added: 1,
                ..Default::default()
            }
        );

        // Deleted, and made again with the same name.
        a.delete("One");
        a.create("One");
        write(a.instance("One").join(".minecraft/mods/a.jar"), "remade", 5);
        a.sync();
        assert_eq!(
            b.sync(),
            Followed {
                added: 1,
                deleted: 1,
                ..Default::default()
            }
        );
        assert_eq!(read(b.instance("One").join(".minecraft/mods/a.jar")).as_deref(), Some("remade"));
        assert_eq!(b.recently_deleted(), names(&["One"]));
    }

    #[test]
    fn settings_and_playtime_are_merged() {
        let computers = Computers::new("settings");
        let (mut a, mut b) = synced_pair(&computers);
        let stats = |secs, played| {
            format!(r#"{{"total_playtime_secs":{secs},"session_count":1,"last_played_unix_ms":{played}}}"#)
        };
        write(a.instance("One").join(STATS_FILE), &stats(100, 1), 50);
        a.sync();
        b.sync();

        // Both computers change something before either syncs.
        write(
            a.instance("One").join(INFO_FILE),
            r#"{"minecraft_version":"1.21","group":"Friends","jvm_binary":{"enabled":true,"path":"/mac/java"}}"#,
            5,
        );
        write(a.instance("One").join(STATS_FILE), &stats(130, 10), 5);
        write(
            b.instance("One").join(INFO_FILE),
            r#"{"minecraft_version":"26.1","jvm_binary":{"enabled":true,"path":"C:/java"}}"#,
            5,
        );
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

    #[test]
    fn first_sync_keeps_the_worlds_of_both_sides() {
        let computers = Computers::new("first-worlds");
        let (mut a, mut b) = (computers.computer("a"), computers.computer("b"));
        for (computer, name, time) in [(&a, "a", 500), (&b, "b", 100)] {
            computer.create("Pack");
            write(computer.instance("Pack").join(format!(".minecraft/mods/voxy-{name}.jar")), name, time);
            write(
                computer.instance("Pack").join(format!(".minecraft/saves/Only {name}/level.dat")),
                name,
                time,
            );
            write(computer.instance("Pack").join(".minecraft/saves/Same/level.dat"), name, time);
            write(
                computer.instance("Pack").join(format!(".minecraft/saves/Same/region/{name}.mca")),
                name,
                time,
            );
        }
        a.sync();
        assert_eq!(b.sync().conflicts.len(), 1);
        a.sync();
        for computer in [&a, &b] {
            let saves = computer.instance("Pack").join(".minecraft/saves");
            let level = |world: &str| read(saves.join(world).join("level.dat"));
            assert_eq!(
                ["Only a", "Only b", "Same", "Same (2)"].map(level),
                ["a", "b", "b", "a"].map(|text| Some(text.to_string()))
            );
            assert!(!saves.join("Same/region/a.mca").exists() && !saves.join("Same (2)/region/b.mca").exists());
            assert!(!computer.instance("Pack").join(".minecraft/mods/voxy-a.jar").exists());
        }
        // The computer that the older mods came from may be gone.
        let kept = recently_deleted::folder(&b.directories)
            .read_dir()
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(read(kept.join(".minecraft/mods/voxy-a.jar")).as_deref(), Some("a"));
    }

    #[test]
    fn an_instance_deleted_or_renamed_during_a_sync_stays_so() {
        let computers = Computers::new("during");
        let (mut a, _) = synced_pair(&computers);
        a.delete("One");
        let no_rename = |_: &str, _: &str| Ok(());
        let sync = InstanceSync {
            directories: &a.directories,
            cloud: &a.cloud,
            busy: &a.busy,
            deleted: &a.deleted,
            rename_local: &no_rename,
        };
        // The list of instances was made before the delete.
        sync.sync_instance("One", &mut Followed::default()).unwrap();
        assert_eq!(a.instances(), names(&["Two"]));
    }

    #[test]
    fn another_instance_with_the_same_name_is_not_mixed_in() {
        let computers = Computers::new("other-instance");
        let (mut a, mut b) = synced_pair(&computers);
        a.delete("One");
        a.create("One");
        write(a.instance("One").join(".minecraft/mods/a.jar"), "remade", 5);
        a.sync();

        // Before a launch, only that instance is synced.
        let no_rename = |_: &str, _: &str| Ok(());
        let sync = InstanceSync {
            directories: &b.directories,
            cloud: &b.cloud,
            busy: &b.busy,
            deleted: &b.deleted,
            rename_local: &no_rename,
        };
        sync.sync_instance("One", &mut Followed::default()).unwrap();
        assert_eq!(read(b.instance("One").join(".minecraft/mods/a.jar")).as_deref(), Some("One"));

        // Deleting the old one here leaves the new one alone.
        b.delete("One");
        b.sync();
        assert_eq!(read(b.instance("One").join(".minecraft/mods/a.jar")).as_deref(), Some("remade"));
        assert_eq!(a.sync(), Followed::default());
        assert_eq!(a.recently_deleted(), names(&["One"]));
    }

    #[test]
    fn a_sync_folder_that_is_still_downloading_deletes_nothing() {
        let computers = Computers::new("downloading");
        let (mut a, mut b) = synced_pair(&computers);
        a.rename("One", "Uno");
        a.sync();
        fs::rename(computers.cloud().join("Uno/.minecraft"), computers.0.join("later")).unwrap();
        assert!(b.try_sync().is_err());
        assert!(b.instance("Uno").join(".minecraft/mods/a.jar").exists());
        fs::rename(computers.0.join("later"), computers.cloud().join("Uno/.minecraft")).unwrap();
        b.sync();
        assert!(b.recently_deleted().is_empty());
    }

    #[test]
    fn another_sync_folder_starts_from_scratch() {
        let computers = Computers::new("other-folder");
        let (mut a, _) = synced_pair(&computers);
        a.cloud = computers.0.join("new cloud");
        fs::create_dir_all(a.cloud.join("One")).unwrap();
        fs::copy(a.instance("One").join(INFO_FILE), a.cloud.join("One").join(INFO_FILE)).unwrap();
        a.sync();
        assert!(a.instance("One").join(".minecraft/mods/a.jar").exists());
        assert!(a.cloud.join("One/.minecraft/mods/a.jar").exists());
    }

    #[test]
    fn deletes_are_followed_after_voxy_removed_its_own_files() {
        let computers = Computers::new("voxy-delete");
        let (mut a, mut b) = (computers.computer("a"), computers.computer("b"));
        a.create("One");
        a.create("Two");
        for file in ["CURRENT", "1.sst"] {
            write(a.instance("One").join(".minecraft/.voxy/db").join(file), "x", 100);
        }
        a.sync();
        b.sync();
        fs::remove_file(b.instance("One").join(".minecraft/.voxy/db/1.sst")).unwrap();
        b.sync();
        a.delete("One");
        a.sync();
        assert_eq!(
            b.sync(),
            Followed {
                deleted: 1,
                ..Default::default()
            }
        );
    }

    /// Writes a Fabric mod as a real `.jar` file.
    fn write_mod(path: PathBuf, id: &str, version: &str, seconds_ago: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut jar = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        jar.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default()).unwrap();
        io::Write::write_all(&mut jar, format!(r#"{{"id":"{id}","version":"{version}"}}"#).as_bytes()).unwrap();
        jar.finish().unwrap();
        let time = SystemTime::now() - Duration::from_secs(seconds_ago);
        fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    }

    impl Computer {
        fn mods(&self) -> PathBuf {
            self.instance("One").join(".minecraft/mods")
        }

        fn add_mod(&self, file: &str, version: &str, seconds_ago: u64) {
            let id = file.split('-').next().unwrap();
            write_mod(self.mods().join(file), id, version, seconds_ago);
        }

        fn turn(&self, file: &str, on: bool) {
            let (path_on, path_off) = (self.mods().join(file), self.mods().join(format!("{file}.disabled")));
            if on {
                fs::rename(path_off, path_on).unwrap();
            } else {
                fs::rename(path_on, path_off).unwrap();
            }
        }

        fn remove(&self, file: &str) {
            fs::remove_file(self.mods().join(file)).unwrap();
        }

        /// The mods except for the one that every test instance has.
        fn mod_files(&self) -> Vec<String> {
            files_in(&self.mods())
        }
    }

    fn files_in(folder: &Path) -> Vec<String> {
        let mut files: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|file| file != "a.jar")
            .collect();
        files.sort();
        files
    }

    #[test]
    fn every_computer_has_its_own_mods_on() {
        let computers = Computers::new("switches");
        let (mut a, mut b) = synced_pair(&computers);
        a.add_mod("iris-1.jar", "1", 100);
        a.sync();
        b.sync();
        // A new mod is on, like where it's from.
        assert_eq!(b.mod_files(), ["iris-1.jar"]);

        a.turn("iris-1.jar", false);
        for _ in 0..2 {
            assert_eq!(a.sync(), Followed::default());
            assert_eq!(b.sync(), Followed::default());
            assert_eq!(a.mod_files(), ["iris-1.jar.disabled"]);
            assert_eq!(b.mod_files(), ["iris-1.jar"]);
        }
        // Nothing is replaced or thrown away for that.
        assert!(a.recently_deleted().is_empty() && b.recently_deleted().is_empty());

        // An update keeps the switches as they are, on the computer where it's on and where it's off.
        b.remove("iris-1.jar");
        b.add_mod("iris-2.jar", "2", 50);
        b.sync();
        a.sync();
        assert_eq!(a.mod_files(), ["iris-2.jar.disabled"]);
        a.remove("iris-2.jar.disabled");
        a.add_mod("iris-3.jar.disabled", "3", 20);
        a.sync();
        b.sync();
        assert_eq!(b.mod_files(), ["iris-3.jar"]);

        // Also when the file itself changed, under the same name.
        b.add_mod("iris-3.jar", "3.1", 10);
        b.sync();
        a.sync();
        assert_eq!(a.mod_files(), ["iris-3.jar.disabled"]);
        assert_eq!(
            fs::read(a.mods().join("iris-3.jar.disabled")).unwrap(),
            fs::read(b.mods().join("iris-3.jar")).unwrap()
        );

        // Removing it reaches the other computer, on or off.
        a.remove("iris-3.jar.disabled");
        a.sync();
        b.sync();
        assert_eq!(b.mod_files(), Vec::<String>::new());
    }

    #[test]
    fn every_computer_uses_its_own_version_of_a_mod() {
        let computers = Computers::new("versions");
        let (mut a, mut b) = synced_pair(&computers);
        a.add_mod("voxy-20.jar", "20", 100);
        a.sync();
        b.sync();

        // Another version for this computer. The other one gets the file, but keeps using its own.
        a.turn("voxy-20.jar", false);
        a.add_mod("voxy-21.jar", "21", 50);
        for _ in 0..2 {
            a.sync();
            assert_eq!(b.sync(), Followed::default());
            assert_eq!(a.mod_files(), ["voxy-20.jar.disabled", "voxy-21.jar"]);
            assert_eq!(b.mod_files(), ["voxy-20.jar", "voxy-21.jar.disabled"]);
        }

        // A third computer gets both files, and only one is on.
        let mut c = computers.computer("c");
        c.sync();
        assert_eq!(c.mod_files(), ["voxy-20.jar.disabled", "voxy-21.jar"]);

        // An update of one of them replaces it where it's used, and nowhere else.
        a.remove("voxy-21.jar");
        a.add_mod("voxy-22.jar", "22", 20);
        a.sync();
        b.sync();
        c.sync();
        assert_eq!(b.mod_files(), ["voxy-20.jar", "voxy-22.jar.disabled"]);
        assert_eq!(c.mod_files(), ["voxy-20.jar.disabled", "voxy-22.jar"]);

        // The one that is used on another computer is removed.
        a.remove("voxy-20.jar.disabled");
        a.sync();
        let followed = b.sync();
        assert_eq!(b.mod_files(), ["voxy-22.jar.disabled"]);
        assert_eq!(followed.conflicts.len(), 1, "{followed:?}");
        assert!(followed.conflicts[0].contains("voxy-20.jar was removed"));
        assert_eq!(b.sync(), Followed::default());
    }

    #[test]
    fn a_mod_that_was_off_stays_off_when_it_comes_back() {
        let computers = Computers::new("switch-back");
        let (mut a, mut b) = synced_pair(&computers);
        a.add_mod("iris-1.jar", "1", 100);
        a.sync();
        b.sync();
        b.turn("iris-1.jar", false);
        b.sync();
        // Like an update of which the new file can't be downloaded yet.
        a.remove("iris-1.jar");
        a.sync();
        b.sync();
        b.sync();
        assert_eq!(b.mod_files(), Vec::<String>::new());
        a.add_mod("iris-2.jar", "2", 50);
        a.sync();
        b.sync();
        assert_eq!(b.mod_files(), ["iris-2.jar.disabled"]);
        assert_eq!(a.mod_files(), ["iris-2.jar"]);
    }

    #[test]
    fn switches_of_earlier_versions_of_pandora_are_kept() {
        let computers = Computers::new("old-switches");
        let (mut a, mut b) = synced_pair(&computers);
        a.add_mod("iris-1.jar.disabled", "1", 100);
        a.add_mod("sodium-1.jar", "1", 100);
        a.sync();
        b.sync();
        // Those had the mods that are off under their own name.
        for computer in [&a, &b] {
            let path = state_dir(&computer.directories).join("One.json");
            let mut state: serde_json::Value = read_json(&path).unwrap();
            state.as_object_mut().unwrap().remove("switches");
            let files = state["files"].as_object_mut().unwrap();
            let stamp = files.remove(".minecraft/mods/iris-1.jar").unwrap();
            files.insert(".minecraft/mods/iris-1.jar.disabled".into(), stamp);
            write_json(&path, &state).unwrap();
        }
        b.turn("iris-1.jar", true);
        for _ in 0..2 {
            assert_eq!(b.sync(), Followed::default());
            assert_eq!(a.sync(), Followed::default());
        }
        assert_eq!(a.mod_files(), ["iris-1.jar.disabled", "sodium-1.jar"]);
        assert_eq!(b.mod_files(), ["iris-1.jar", "sodium-1.jar"]);
        assert_eq!(
            files_in(&computers.cloud().join("One/.minecraft/mods")),
            ["iris-1.jar.disabled", "sodium-1.jar"]
        );

        // One of those that still runs somewhere renames the file in the cloud.
        let mods = computers.cloud().join("One/.minecraft/mods");
        fs::rename(mods.join("sodium-1.jar"), mods.join("sodium-1.jar.disabled")).unwrap();
        a.sync();
        b.sync();
        assert_eq!(a.mod_files(), ["iris-1.jar.disabled", "sodium-1.jar"]);
        assert!(a.recently_deleted().is_empty() && b.recently_deleted().is_empty());
    }

    #[test]
    fn a_deleted_instance_is_deleted_everywhere_although_mods_were_switched() {
        let computers = Computers::new("switch-delete");
        let (mut a, mut b) = synced_pair(&computers);
        a.add_mod("iris-1.jar", "1", 100);
        a.sync();
        b.sync();
        b.turn("iris-1.jar", false);
        b.sync();
        b.turn("iris-1.jar", true);
        a.delete("One");
        a.sync();
        assert_eq!(b.sync().deleted, 1);
    }

    #[test]
    fn the_chosen_versions_stay_on_this_computer() {
        let computers = Computers::new("chosen");
        let (mut a, mut b) = synced_pair(&computers);
        let info = r#"{"minecraft_version":"1.21","mod_versions":{"voxy":"voxy-21.jar"}}"#;
        write(a.instance("One").join(INFO_FILE), info, 5);
        a.sync();
        b.sync();
        assert!(read_settings(&a.instance("One")).unwrap().contains_key("mod_versions"));
        assert!(!read_settings(&b.instance("One")).unwrap().contains_key("mod_versions"));
    }
}
