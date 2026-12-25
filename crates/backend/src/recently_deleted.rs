//! Recently deleted: instances that are deleted move here first, and are removed for good
//! after [`KEEP_DAYS`] days. Restoring moves an instance back into the instances folder,
//! where the folder watcher picks it up like any new instance.

use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    instance::InstanceID,
    recently_deleted::{DATE_FORMAT, FOLDER, KEEP_DAYS, split_entry_name},
};
use chrono::{Local, NaiveDateTime, TimeDelta};

use crate::{
    BackendState, cloud_sync::SYNC_LOCK, directories::LauncherDirectories, instance_sync::InstanceSyncContext,
    mod_search::is_in_use,
};

pub fn folder(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join(FOLDER)
}

/// Moves `path` (an instance folder, or any file or folder) into Recently deleted.
/// Returns where it went.
pub fn move_in(directories: &LauncherDirectories, path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| io::Error::other("Nothing to delete"))?;
    move_in_as(directories, path, &name.to_string_lossy())
}

/// Like [`move_in`], but shown in Recently deleted as `name`.
pub fn move_in_as(directories: &LauncherDirectories, path: &Path, name: &str) -> io::Result<PathBuf> {
    let dest = new_entry(directories, name)?;
    crate::fs::rename_with_fallback_across_devices(path, &dest)?;
    Ok(dest)
}

/// Deletes an instance for the frontend.
pub async fn delete_instance(backend: Arc<BackendState>, id: InstanceID) {
    // A sync would make the folder again.
    let _guard = SYNC_LOCK.lock().await;
    let mut instance_state = backend.instance_state.write();
    let Some(instance) = instance_state.instances.get_mut(id) else {
        return;
    };
    if is_in_use(instance) {
        backend.send.send_error("Close the game before you delete the instance");
        return;
    }
    match move_in(&backend.directories, &instance.root_path) {
        Ok(_) => InstanceSyncContext::new(&backend).deleted_or_renamed(&instance.root_path),
        Err(err) => backend.send.send_error(format!("Unable to delete instance folder: {err}")),
    }
}

/// Copies a file into Recently deleted, before it's changed.
pub fn copy_in(directories: &LauncherDirectories, file: &Path) -> io::Result<()> {
    let name = file.file_name().ok_or_else(|| io::Error::other("Nothing to copy"))?;
    std::fs::copy(file, new_entry(directories, &name.to_string_lossy())?).map(|_| ())
}

/// A free path in Recently deleted for something called `name`, deleted now.
fn new_entry(directories: &LauncherDirectories, name: &str) -> io::Result<PathBuf> {
    let folder = folder(directories);
    std::fs::create_dir_all(&folder)?;

    let date = Local::now().format(DATE_FORMAT).to_string();
    let mut dest = folder.join(format!("{date} {name}"));
    let mut n = 2;
    while dest.exists() {
        dest = folder.join(format!("{date} {name} ({n})"));
        n += 1;
    }
    Ok(dest)
}

/// Collects the files one sync replaces or removes into a single Recently deleted entry,
/// keeping their folders. The entry is only made once there is a file to put in it.
pub struct FileBatch<'a> {
    directories: &'a LauncherDirectories,
    root: &'a Path,
    name: String,
    entry: std::cell::OnceCell<PathBuf>,
}

impl<'a> FileBatch<'a> {
    /// `root` is the folder the files are in, `name` is what the entry is called.
    pub fn new(directories: &'a LauncherDirectories, root: &'a Path, name: String) -> Self {
        Self {
            directories,
            root,
            name,
            entry: Default::default(),
        }
    }

    pub fn move_in(&self, path: &Path) -> io::Result<()> {
        if !path.exists() {
            return Ok(());
        }
        let dest = self.dest(path.strip_prefix(self.root).map_err(io::Error::other)?)?;
        crate::fs::rename_with_fallback_across_devices(path, &dest)
    }

    /// Undoes [`Self::move_in`], if `path` was moved.
    pub fn put_back(&self, path: &Path) -> io::Result<()> {
        let Some(entry) = self.entry.get() else {
            return Ok(());
        };
        let from = entry.join(path.strip_prefix(self.root).map_err(io::Error::other)?);
        if from.exists() {
            crate::fs::rename_with_fallback_across_devices(&from, path)
        } else {
            Ok(())
        }
    }

    /// Keeps a copy of `file`, which isn't in the folder but belongs at `relative` in it.
    pub fn copy_in(&self, file: &Path, relative: &str) -> io::Result<()> {
        std::fs::copy(file, self.dest(Path::new(relative))?).map(|_| ())
    }

    fn dest(&self, relative: &Path) -> io::Result<PathBuf> {
        let entry = match self.entry.get() {
            Some(entry) => entry,
            None => {
                let entry = new_entry(self.directories, &self.name)?;
                self.entry.get_or_init(|| entry)
            },
        };
        let dest = entry.join(relative);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Ok(dest)
    }
}

/// Moves the entry `entry_name` back into the instances folder, under its original name,
/// or with " (restored)" added when that name is taken. Returns the new instance folder.
pub fn restore(directories: &LauncherDirectories, entry_name: &str) -> io::Result<PathBuf> {
    let Some((_, name)) = split_entry_name(entry_name) else {
        return Err(io::Error::other("Not a Recently deleted entry"));
    };
    if name.contains(['/', '\\']) || entry_name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err(io::Error::other("Not a Recently deleted entry"));
    }

    let from = folder(directories).join(entry_name);
    let mut to = directories.instances_dir.join(name);
    let mut n = 1;
    while to.exists() {
        let suffix = if n == 1 {
            " (restored)".to_string()
        } else {
            format!(" (restored {n})")
        };
        to = directories.instances_dir.join(format!("{name}{suffix}"));
        n += 1;
    }

    crate::fs::rename_with_fallback_across_devices(&from, &to)?;
    Ok(to)
}

/// Restores `entry_name` for the frontend, and tells it how that went.
pub fn restore_instance(backend: &crate::BackendState, entry_name: &str) {
    match restore(&backend.directories, entry_name) {
        Ok(path) => {
            // Allow the backup folder to restore it again, as it is no longer deleted.
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                let name = name.to_string();
                backend.config.lock().modify(|config| _ = config.deleted_instances.remove(&name));
            }
        },
        Err(err) => backend.send.send_error(format!("Unable to restore instance: {err}")),
    }
}

/// Removes entries deleted more than [`KEEP_DAYS`] days ago. Entries whose name doesn't start
/// with a date (added by hand) are left alone.
pub fn remove_expired(directories: &LauncherDirectories) {
    let Ok(entries) = std::fs::read_dir(folder(directories)) else {
        return;
    };
    let cutoff = Local::now().naive_local() - TimeDelta::days(KEEP_DAYS);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((date, _)) = name.to_str().and_then(split_entry_name) else {
            continue;
        };
        let Ok(date) = NaiveDateTime::parse_from_str(date, DATE_FORMAT) else {
            continue;
        };
        if date < cutoff {
            let path = entry.path();
            let is_dir = path.symlink_metadata().is_ok_and(|m| m.is_dir());
            let result = if is_dir {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(err) = result {
                log::warn!("Unable to remove expired entry {path:?} from Recently deleted: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directories(root: &Path) -> LauncherDirectories {
        LauncherDirectories::new(root.into())
    }

    /// A fresh empty folder for one test, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pandora-recently-deleted-{test}-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn move_in_and_restore() {
        let root = TempDir::new("restore");
        let dirs = directories(root.path());
        let instance = dirs.instances_dir.join("Survival");
        std::fs::create_dir_all(instance.join(".minecraft")).unwrap();
        std::fs::write(instance.join("info_v1.json"), "{}").unwrap();

        let moved = move_in(&dirs, &instance).unwrap();
        assert!(!instance.exists());
        assert!(moved.join("info_v1.json").is_file());

        // A new instance took the name meanwhile, so the restored one gets a new name.
        std::fs::create_dir_all(&instance).unwrap();
        let entry = moved.file_name().unwrap().to_str().unwrap().to_string();
        let restored = restore(&dirs, &entry).unwrap();
        assert_eq!(restored, dirs.instances_dir.join("Survival (restored)"));
        assert!(restored.join("info_v1.json").is_file());
        assert!(!moved.exists());
    }

    #[test]
    fn expired_entries_are_removed() {
        let root = TempDir::new("expired");
        let dirs = directories(root.path());
        let folder = folder(&dirs);
        std::fs::create_dir_all(folder.join("2000-01-01 00.00.00 Old")).unwrap();
        let recent = format!("{} New", Local::now().format(DATE_FORMAT));
        std::fs::create_dir_all(folder.join(&recent)).unwrap();
        std::fs::create_dir_all(folder.join("added by hand")).unwrap();

        remove_expired(&dirs);
        assert!(!folder.join("2000-01-01 00.00.00 Old").exists());
        assert!(folder.join(&recent).exists());
        assert!(folder.join("added by hand").exists());
    }

    #[test]
    fn restore_refuses_paths() {
        let root = TempDir::new("paths");
        let dirs = directories(root.path());
        assert!(restore(&dirs, "2026-12-21 16.05.12 ../escape").is_err());
        assert!(restore(&dirs, "../2026-12-21 16.05.12 x").is_err());
    }
}
