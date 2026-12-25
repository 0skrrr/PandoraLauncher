//! Remembers which mods were only added because another mod needs them, and finds the ones that
//! aren't needed any more when a mod is deleted.
//!
//! The ids are kept in `dependencies.json` in the instance folder. Mods that were added before
//! this file existed, or by hand, count as wanted and are never offered for removal.

use std::{
    collections::{BTreeSet, HashSet},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    dependencies::UnusedMod,
    instance::{ContentFolder, InstanceID},
    message::MessageToFrontend,
    safe_path::SafePath,
};
use schema::content::ContentInstallReason;

use crate::{
    BackendState,
    fs::FolderChanges,
    instance::{Instance, InstanceContentDirectories},
    mod_search::{ModFile, read_mod_file},
    recently_deleted::FileBatch,
};

const FILE: &str = "dependencies.json";

fn load(instance_folder: &Path) -> BTreeSet<String> {
    crate::fs::read_json(&instance_folder.join(FILE)).unwrap_or_default()
}

/// Every mod file with what it says about itself, also the ones that are off.
fn read_mods(mods_folder: &Path) -> Vec<(String, ModFile)> {
    let entries = std::fs::read_dir(mods_folder).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            file.to_lowercase().trim_end_matches(".disabled").ends_with(".jar").then_some(())?;
            Some((file, read_mod(&entry.path())?))
        })
        .collect()
}

fn read_mod(path: &Path) -> Option<ModFile> {
    let mut mod_file = ModFile::default();
    read_mod_file(io::BufReader::new(std::fs::File::open(path).ok()?), false, &mut mod_file);
    Some(mod_file)
}

/// The mods in `dependencies` that no other mod needs, except mods that aren't needed themselves.
fn unused<'a>(mods: &[&'a (String, ModFile)], dependencies: &BTreeSet<String>) -> HashSet<&'a str> {
    let mut unused: HashSet<&str> = mods
        .iter()
        .filter(|(_, mod_file)| mod_file.id.as_ref().is_some_and(|id| dependencies.contains(id)))
        .map(|(file, _)| file.as_str())
        .collect();
    loop {
        let needed: Vec<&str> = mods
            .iter()
            .filter(|(file, mod_file)| {
                unused.contains(file.as_str())
                    && mods.iter().any(|(other, other_file)| {
                        other != file
                            && !unused.contains(other.as_str())
                            && !other_file.needs.is_disjoint(&mod_file.provides)
                    })
            })
            .map(|(file, _)| file.as_str())
            .collect();
        if needed.is_empty() {
            return unused;
        }
        needed.iter().for_each(|file| _ = unused.remove(file));
    }
}

/// The dependencies that aren't used any more now that the mods in `deleted` are gone.
fn newly_unused(
    mods: &[(String, ModFile)],
    deleted: &[(String, ModFile)],
    dependencies: &BTreeSet<String>,
) -> Vec<UnusedMod> {
    let before = unused(&mods.iter().chain(deleted).collect::<Vec<_>>(), dependencies);
    let now = unused(&mods.iter().collect::<Vec<_>>(), dependencies);
    let mut found: Vec<UnusedMod> = mods
        .iter()
        .filter(|(file, _)| now.contains(file.as_str()) && !before.contains(file.as_str()))
        .map(|(file, mod_file)| UnusedMod {
            file: file.as_str().into(),
            name: mod_file.name.as_deref().unwrap_or(file).into(),
        })
        .collect();
    found.sort_by_cached_key(|unused| unused.name.to_lowercase());
    found
}

/// Remembers why mods were added. `added` has the id of each mod.
pub fn remember(instance: &Instance, added: &[(Option<Arc<str>>, ContentInstallReason)]) {
    let mut dependencies = load(&instance.root_path);
    let before = dependencies.clone();
    let mut installed = None;
    for (id, reason) in added {
        let Some(id) = id else {
            continue;
        };
        match reason {
            ContentInstallReason::Standalone => _ = dependencies.remove(&**id),
            ContentInstallReason::Dependency if !dependencies.contains(&**id) => {
                // A mod that is already there was added by hand, so it's wanted.
                let installed: &HashSet<String> = installed.get_or_insert_with(|| {
                    let mods_folder = &instance.get_active_content_directories().content_folders[ContentFolder::Mods];
                    read_mods(mods_folder).into_iter().filter_map(|(_, mod_file)| mod_file.id).collect()
                });
                if !installed.contains(&**id) {
                    dependencies.insert(id.to_string());
                }
            },
            _ => {},
        }
    }
    if dependencies != before {
        let result = serde_json::to_vec(&dependencies)
            .map_err(io::Error::other)
            .and_then(|json| crate::fs::write_safe(&instance.root_path.join(FILE), &json));
        if let Err(err) = result {
            log::warn!("Unable to remember the dependencies of {}: {err}", instance.name);
        }
    }
}

/// Follows the deletion of mods. Does nothing in an instance without dependencies.
pub struct Deletion {
    dependencies: BTreeSet<String>,
    mods_folder: Arc<Path>,
    deleted: Vec<(String, ModFile)>,
}

impl Deletion {
    pub fn new(instance: &Instance, directories: &InstanceContentDirectories) -> Self {
        Self {
            dependencies: load(&instance.root_path),
            mods_folder: directories.content_folders[ContentFolder::Mods].clone(),
            deleted: Vec::new(),
        }
    }

    /// Call this before the file is deleted.
    pub fn before_delete(&mut self, path: &Path) {
        if !self.dependencies.is_empty()
            && path.starts_with(&self.mods_folder)
            && let Some(mod_file) = read_mod(path)
            && let Some(file) = path.file_name()
        {
            self.deleted.push((file.to_string_lossy().into_owned(), mod_file));
        }
    }

    /// Asks the user about mods that aren't needed any more.
    pub fn finish(self, backend: &BackendState, id: InstanceID) {
        if self.deleted.is_empty() {
            return;
        }
        let send = backend.send.clone();
        tokio::task::spawn_blocking(move || {
            let mods = newly_unused(&read_mods(&self.mods_folder), &self.deleted, &self.dependencies);
            if !mods.is_empty() {
                send.send(MessageToFrontend::UnusedModsFound { id, mods });
            }
        });
    }
}

/// Moves mods that aren't needed any more to Recently deleted.
pub fn remove_unused(backend: &Arc<BackendState>, id: InstanceID, files: &[Arc<str>]) {
    let mut instance_state = backend.instance_state.write();
    let Some(instance) = instance_state.instances.get_mut(id) else {
        return;
    };
    let mods_folder = instance.get_active_content_directories().content_folders[ContentFolder::Mods].clone();
    let root_path: PathBuf = instance.root_path.to_path_buf();
    let trash = FileBatch::new(&backend.directories, &root_path, format!("{} (unused mods)", instance.name));
    let mut changes = FolderChanges::no_changes();
    for path in files.iter().filter_map(|file| SafePath::new(file)) {
        if let Err(err) = trash.move_in(&path.to_path(&mods_folder)) {
            backend.send.send_error(format!("Unable to remove {}: {err}", path.as_str()));
        }
        changes.dirty_path(path);
    }
    if instance.frozen_mods_folder {
        // The folder with the original mods isn't watched.
        instance.mark_content_dirty(backend, ContentFolder::Mods, changes, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mod_file(id: &str, inside: &[&str], needs: &[&str]) -> (String, ModFile) {
        (
            format!("{id}.jar"),
            ModFile {
                id: Some(id.into()),
                name: None,
                provides: inside.iter().chain([&id]).map(|id| id.to_string()).collect(),
                needs: needs.iter().map(|id| id.to_string()).collect(),
            },
        )
    }

    fn newly_unused_files(mods: &[(String, ModFile)], delete: &[&str], dependencies: &[&str]) -> Vec<String> {
        let is_deleted = |file: &str| delete.iter().any(|id| file == format!("{id}.jar"));
        let (mut kept, mut deleted) = (Vec::new(), Vec::new());
        for (file, mod_file) in mods {
            let mod_file = ModFile {
                id: mod_file.id.clone(),
                name: None,
                provides: mod_file.provides.clone(),
                needs: mod_file.needs.clone(),
            };
            if is_deleted(file) { &mut deleted } else { &mut kept }.push((file.clone(), mod_file));
        }
        newly_unused(&kept, &deleted, &dependencies.iter().map(|id| id.to_string()).collect())
            .into_iter()
            .map(|unused| unused.file.trim_end_matches(".jar").to_string())
            .collect()
    }

    #[test]
    fn finds_dependencies_that_nothing_needs_any_more() {
        let mods = [
            mod_file("fabric-api", &["fabric-rendering-v1"], &[]),
            mod_file("cloth-config", &[], &["fabric-api"]),
            mod_file("rei", &[], &["cloth-config", "architectury"]),
            mod_file("architectury", &[], &["fabric-api"]),
            mod_file("sodium", &[], &["fabric-rendering-v1"]),
        ];
        let dependencies = ["fabric-api", "cloth-config", "architectury"];
        // Sodium still needs something inside Fabric API.
        assert_eq!(newly_unused_files(&mods, &["rei"], &dependencies), ["architectury", "cloth-config"]);
        assert_eq!(
            newly_unused_files(&mods, &["rei", "sodium"], &dependencies),
            ["architectury", "cloth-config", "fabric-api"]
        );
        assert!(newly_unused_files(&mods, &["sodium"], &dependencies).is_empty());
        // Mods that were added by hand stay.
        assert_eq!(newly_unused_files(&mods, &["rei", "sodium"], &["architectury"]), ["architectury"]);
    }

    #[test]
    fn only_asks_about_what_this_deletion_changed() {
        // Nothing says that it needs "lib", so deleting something else isn't the reason to remove it.
        let mods = [
            mod_file("lib", &[], &[]),
            mod_file("a", &[], &[]),
            mod_file("b", &[], &["api"]),
            mod_file("api", &[], &[]),
        ];
        assert!(newly_unused_files(&mods, &["a"], &["lib", "api"]).is_empty());
        assert_eq!(newly_unused_files(&mods, &["b"], &["lib", "api"]), ["api"]);
    }

    #[test]
    fn dependencies_that_need_each_other_are_unused_together() {
        let mods = [
            mod_file("x", &[], &["y"]),
            mod_file("y", &[], &["x"]),
            mod_file("a", &[], &["x"]),
        ];
        assert_eq!(newly_unused_files(&mods, &["a"], &["x", "y"]), ["x", "y"]);
    }
}
