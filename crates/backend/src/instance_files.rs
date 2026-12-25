//! Changing files of an instance from its Files view.

use std::{io, path::PathBuf, sync::Arc};

use bridge::{instance::InstanceID, safe_path::SafePath};

use crate::{
    BackendState, cloud_sync::SYNC_LOCK, directories::LauncherDirectories, mod_search::is_in_use, recently_deleted,
};

/// Replaces the text of a file, unless it's no longer `old`. With `keep_old` the old file is
/// copied to Recently deleted first.
pub async fn save(
    backend: Arc<BackendState>,
    id: InstanceID,
    path: SafePath,
    old: &str,
    new: &str,
    keep_old: bool,
) -> io::Result<()> {
    let _guard = SYNC_LOCK.lock().await;
    let file = file_of(&backend, id, &path, false)?;
    replace(&backend.directories, file, old, new, keep_old)
}

/// Moves a file to Recently deleted.
pub async fn delete(backend: Arc<BackendState>, id: InstanceID, path: SafePath) -> io::Result<()> {
    let _guard = SYNC_LOCK.lock().await;
    let file = file_of(&backend, id, &path, true)?;
    recently_deleted::move_in(&backend.directories, &file).map(|_| ())
}

fn file_of(backend: &BackendState, id: InstanceID, path: &SafePath, must_be_closed: bool) -> io::Result<PathBuf> {
    let instance_state = backend.instance_state.read();
    let instance = instance_state.instances.get(id).ok_or_else(|| io::Error::other("The instance is gone"))?;
    if must_be_closed && is_in_use(instance) {
        return Err(io::Error::other("Close the game first"));
    }
    let file = path.to_path(&instance.dot_minecraft_path);
    if file.is_file() {
        Ok(file)
    } else {
        Err(io::Error::other("The file is gone"))
    }
}

fn replace(directories: &LauncherDirectories, file: PathBuf, old: &str, new: &str, keep_old: bool) -> io::Result<()> {
    // A link stays a link, and the file it points to changes.
    let file = file.canonicalize()?;
    if std::fs::read(&file)? != old.as_bytes() {
        return Err(io::Error::other(
            "Something else changed this file after you opened it. Copy what you need, then press Discard changes to see the new file.",
        ));
    }
    if keep_old {
        recently_deleted::copy_in(directories, &file)?;
    }
    crate::fs::write_safe(&file, new.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_scan::tests::TempDir;

    #[test]
    fn keeps_the_old_file_and_changes_from_others() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().into());
        let file = temp.path().join("mod.toml");
        let kept = || {
            std::fs::read_dir(recently_deleted::folder(&directories))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
                .collect::<Vec<_>>()
        };
        std::fs::write(&file, "a = 1").unwrap();

        assert!(replace(&directories, file.clone(), "a = 0", "a = 2", true).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a = 1");
        assert!(kept().is_empty());

        replace(&directories, file.clone(), "a = 1", "a = 2", true).unwrap();
        replace(&directories, file.clone(), "a = 2", "a = 3", false).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "a = 3");
        assert_eq!(kept(), ["a = 1"]);
    }
}
