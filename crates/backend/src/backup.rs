use std::{collections::{BTreeSet, HashSet}, ffi::OsString, fs, io, path::{Path, PathBuf}, sync::{Arc, RwLock}};

use bridge::handle::FrontendHandle;

use crate::BackendState;

/// The backup folder chosen in the settings, used to back up instances automatically after they close
static BACKUP_FOLDER: RwLock<Option<PathBuf>> = RwLock::new(None);

pub async fn set_backup_folder(backend: Arc<BackendState>, folder: PathBuf) {
    *BACKUP_FOLDER.write().unwrap() = Some(folder.clone());
    remove_instances_deleted_elsewhere(&backend, &folder).await;
    restore_instances(backend.clone(), folder.clone(), false).await;
    record_synced_instances(&backend, &folder).await;
}

/// Renames an instance's copy in the backup folder along with the instance, so the old name doesn't stay behind
pub fn rename_backup(send: &FrontendHandle, old_instance_dir: &Path, new_instance_dir: &Path) {
    let Some(folder) = BACKUP_FOLDER.read().unwrap().clone() else {
        return;
    };
    let (Some(old_name), Some(new_name)) = (old_instance_dir.file_name(), new_instance_dir.file_name()) else {
        return;
    };
    let from = folder.join(old_name);
    let to = folder.join(new_name);
    let send = send.clone();
    tokio::task::spawn_blocking(move || {
        if !is_instance_backup(&from) || to.exists() {
            return;
        }
        if let Err(err) = fs::rename(&from, &to) {
            send.send_error(format!("Unable to rename the instance in the backup folder: {err}"));
        }
    });
}

/// Deletes an instance's copy in the backup folder along with the instance, so other computers remove it too
pub fn delete_backup(send: &FrontendHandle, instance_dir: &Path) {
    let Some(folder) = BACKUP_FOLDER.read().unwrap().clone() else {
        return;
    };
    let Some(name) = instance_dir.file_name() else {
        return;
    };
    let backup = folder.join(name);
    let send = send.clone();
    tokio::task::spawn_blocking(move || {
        if !is_instance_backup(&backup) {
            return;
        }
        if let Err(err) = fs::remove_dir_all(&backup) {
            send.send_error(format!("Unable to delete the instance from the backup folder: {err}"));
        }
    });
}

fn is_instance_backup(path: &Path) -> bool {
    path.join("info_v1.json").is_file()
}

fn instance_names_in(folder: &Path) -> io::Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && is_instance_backup(&entry.path()) {
            names.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(names)
}

/// Removes instances that this computer saw in the backup folder before, but that another computer has since deleted or renamed
async fn remove_instances_deleted_elsewhere(backend: &Arc<BackendState>, folder: &Path) {
    let folder_key = folder.to_string_lossy().into_owned();
    let (synced, synced_folder) = {
        let mut config = backend.config.lock();
        let config = config.get();
        (config.synced_instances.clone(), config.synced_instances_folder.clone())
    };
    if synced_folder.as_deref() != Some(folder_key.as_str()) || synced.is_empty() {
        return;
    }

    let running: HashSet<String> = backend.instance_state.read().instances.iter()
        .filter(|instance| !instance.processes.is_empty() || !instance.closing_processes.is_empty())
        .filter_map(|instance| instance.root_path.file_name().map(|name| name.to_string_lossy().into_owned()))
        .collect();

    let instances_dir = backend.directories.instances_dir.clone();
    let folder = folder.to_path_buf();
    let result = tokio::task::spawn_blocking(move || -> io::Result<usize> {
        let in_backup = instance_names_in(&folder)?;
        let mut removed = 0;
        for name in instances_deleted_elsewhere(&synced, &in_backup, &running) {
            let instance_dir = instances_dir.join(name);
            if instance_dir.join("info_v1.json").is_file() {
                fs::remove_dir_all(&instance_dir)?;
                removed += 1;
            }
        }
        Ok(removed)
    }).await;

    match result {
        Ok(Ok(0)) => {},
        Ok(Ok(removed)) => backend.send.send_success(format!("Removed {removed} instances that were deleted on another computer")),
        Ok(Err(err)) => backend.send.send_error(format!("Unable to remove instances deleted on another computer: {err}")),
        Err(err) => backend.send.send_error(format!("Unable to remove instances deleted on another computer: {err}")),
    }
}

fn instances_deleted_elsewhere<'a>(synced: &'a BTreeSet<String>, in_backup: &BTreeSet<String>, running: &HashSet<String>) -> Vec<&'a String> {
    if in_backup.is_empty() {
        return Vec::new();
    }
    synced.iter().filter(|name| !in_backup.contains(*name) && !running.contains(*name)).collect()
}

/// Remembers which instances are both here and in the backup folder, for `remove_instances_deleted_elsewhere` on the next start
async fn record_synced_instances(backend: &Arc<BackendState>, folder: &Path) {
    let instances_dir = backend.directories.instances_dir.clone();
    let folder_path = folder.to_path_buf();
    let result = tokio::task::spawn_blocking(move || -> io::Result<BTreeSet<String>> {
        let in_backup = instance_names_in(&folder_path)?;
        let here = instance_names_in(&instances_dir)?;
        Ok(in_backup.intersection(&here).cloned().collect())
    }).await;

    if let Ok(Ok(synced)) = result {
        let folder_key = folder.to_string_lossy().into_owned();
        backend.config.lock().modify(|config| {
            config.synced_instances = synced;
            config.synced_instances_folder = Some(folder_key);
        });
    }
}

/// Remembers that the instance folder `instance_dir` was deleted or renamed on this computer, so it isn't restored from the backup folder on the next start
pub fn mark_deleted(backend: &BackendState, instance_dir: &Path) {
    if let Some(name) = instance_dir.file_name() {
        let name = name.to_string_lossy().into_owned();
        backend.config.lock().modify(|config| _ = config.deleted_instances.insert(name));
    }
}

/// Backs up a single instance once its game has closed, if a backup folder is set
pub fn backup_after_close(send: &FrontendHandle, instance_dir: &Path) {
    let Some(folder) = BACKUP_FOLDER.read().unwrap().clone() else {
        return;
    };
    let Some(name) = instance_dir.file_name() else {
        return;
    };
    let dest = folder.join(name);
    let instance_dir = instance_dir.to_path_buf();
    let send = send.clone();
    tokio::task::spawn_blocking(move || {
        if dest.exists() && !dest.join("info_v1.json").is_file() {
            send.send_error(format!("Unable to back up instance, {dest:?} already exists and isn't an instance"));
        } else if let Err(err) = mirror_dir(&instance_dir, &dest) {
            send.send_error(format!("Unable to back up instance: {err}"));
        }
    });
}

/// Copies every instance that isn't running into `folder`, mirroring it so that removed files are removed from the backup too
pub async fn backup_instances(backend: Arc<BackendState>, folder: PathBuf) {
    let instances_dir = backend.directories.instances_dir.clone();
    let canonical_instances_dir = fs::canonicalize(&instances_dir).unwrap_or_else(|_| instances_dir.to_path_buf());
    if fs::canonicalize(&folder).is_ok_and(|folder| folder.starts_with(&canonical_instances_dir)) {
        backend.send.send_warning("The backup folder can't be inside the instances folder");
        return;
    }

    let running: HashSet<OsString> = backend.instance_state.read().instances.iter()
        .filter(|instance| !instance.processes.is_empty())
        .filter_map(|instance| instance.root_path.file_name().map(OsString::from))
        .collect();

    let result = tokio::task::spawn_blocking(move || -> io::Result<(usize, usize)> {
        let (mut backed_up, mut skipped) = (0, 0);
        for entry in fs::read_dir(&instances_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if running.contains(&entry.file_name()) {
                skipped += 1;
                continue;
            }
            let dest = folder.join(entry.file_name());
            if dest.exists() && !dest.join("info_v1.json").is_file() {
                // Never overwrite a folder that isn't an instance backup
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{dest:?} already exists and isn't an instance")));
            }
            mirror_dir(&entry.path(), &dest)?;
            backed_up += 1;
        }
        Ok((backed_up, skipped))
    }).await;

    match result {
        Ok(Ok((backed_up, 0))) => backend.send.send_success(format!("Backed up {backed_up} instances")),
        Ok(Ok((backed_up, skipped))) => backend.send.send_warning(format!("Backed up {backed_up} instances, skipped {skipped} running instances")),
        Ok(Err(err)) => backend.send.send_error(format!("Unable to back up instances: {err}")),
        Err(err) => backend.send.send_error(format!("Unable to back up instances: {err}")),
    }
}

/// Copies instances from `folder` that don't exist in the instances folder yet. Existing instances are never overwritten.
/// Instances deleted on this computer are only brought back when `include_deleted` is set (the restore button)
pub async fn restore_instances(backend: Arc<BackendState>, folder: PathBuf, include_deleted: bool) {
    let instances_dir = backend.directories.instances_dir.clone();
    let temp_dir = backend.directories.temp_dir.clone();
    let deleted = backend.config.lock().get().deleted_instances.clone();

    let result = tokio::task::spawn_blocking(move || -> io::Result<(usize, Vec<String>)> {
        let mut restored = 0;
        let mut no_longer_deleted = Vec::new();
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let dest = instances_dir.join(entry.file_name());
            if deleted.contains(&name) && dest.exists() {
                // An instance with this name was made again, so it's no longer deleted
                no_longer_deleted.push(name);
                continue;
            }
            if !entry.file_type()?.is_dir() || !entry.path().join("info_v1.json").is_file() || dest.exists() || (deleted.contains(&name) && !include_deleted) {
                continue;
            }
            // Copy to a temporary folder first so the launcher only sees the instance once it's complete
            let temp = temp_dir.join("restore").join(entry.file_name());
            _ = fs::remove_dir_all(&temp);
            mirror_dir(&entry.path(), &temp)?;
            fs::rename(&temp, &dest)?;
            restored += 1;
            if deleted.contains(&name) {
                no_longer_deleted.push(name);
            }
        }
        Ok((restored, no_longer_deleted))
    }).await;

    if let Ok(Ok((_, no_longer_deleted))) = &result && !no_longer_deleted.is_empty() {
        backend.config.lock().modify(|config| {
            for name in no_longer_deleted {
                config.deleted_instances.remove(name);
            }
        });
    }

    match result {
        Ok(Ok((0, _))) => {},
        Ok(Ok((restored, _))) => backend.send.send_success(format!("Restored {restored} instances")),
        Ok(Err(err)) => backend.send.send_error(format!("Unable to restore instances: {err}")),
        Err(err) => backend.send.send_error(format!("Unable to restore instances: {err}")),
    }
}

/// Makes `to` a plain copy of `from`. Unchanged files are skipped, and symlinks and junctions (e.g. synced folders) are left out
fn mirror_dir(from: &Path, to: &Path) -> io::Result<()> {
    if to.is_file() {
        fs::remove_file(to)?;
    }
    fs::create_dir_all(to)?;

    let mut copied = HashSet::new();
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dest = to.join(entry.file_name());

        if file_type.is_symlink() {
            continue;
        } else if file_type.is_dir() {
            mirror_dir(&entry.path(), &dest)?;
        } else if file_type.is_file() {
            let metadata = entry.metadata()?;
            let unchanged = fs::metadata(&dest).is_ok_and(|existing| {
                existing.is_file() && existing.len() == metadata.len() && existing.modified().ok() == metadata.modified().ok()
            });
            if !unchanged {
                if dest.is_dir() {
                    fs::remove_dir_all(&dest)?;
                }
                fs::copy(entry.path(), &dest)?;
                if let Ok(modified) = metadata.modified() {
                    _ = fs::File::options().write(true).open(&dest).and_then(|file| file.set_modified(modified));
                }
            }
        } else {
            continue;
        }
        copied.insert(entry.file_name());
    }

    for entry in fs::read_dir(to)? {
        let entry = entry?;
        if copied.contains(&entry.file_name()) {
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path()).or_else(|_| fs::remove_dir(entry.path()))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn removes_synced_instances_missing_from_backup() {
        let synced = names(&["Kept", "Deleted elsewhere", "Old name"]);
        let in_backup = names(&["Kept", "New name"]);
        let removed = instances_deleted_elsewhere(&synced, &in_backup, &HashSet::new());
        assert_eq!(removed, vec!["Deleted elsewhere", "Old name"]);
    }

    #[test]
    fn never_removes_running_instances() {
        let synced = names(&["Running", "Kept"]);
        let in_backup = names(&["Kept"]);
        let running = HashSet::from(["Running".to_string()]);
        assert!(instances_deleted_elsewhere(&synced, &in_backup, &running).is_empty());
    }

    #[test]
    fn removes_nothing_when_backup_folder_is_empty() {
        let synced = names(&["A", "B"]);
        assert!(instances_deleted_elsewhere(&synced, &BTreeSet::new(), &HashSet::new()).is_empty());
    }

    #[test]
    fn lists_only_folders_that_are_instances() {
        let root = std::env::temp_dir().join(format!("pandora-backup-test-{}", std::process::id()));
        _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("Instance")).unwrap();
        fs::write(root.join("Instance").join("info_v1.json"), "{}").unwrap();
        fs::create_dir_all(root.join("Not an instance")).unwrap();
        fs::write(root.join("file.txt"), "").unwrap();

        let found = instance_names_in(&root).unwrap();
        _ = fs::remove_dir_all(&root);
        assert_eq!(found, names(&["Instance"]));
    }
}
