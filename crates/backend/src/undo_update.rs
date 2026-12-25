//! Undo for updates of mods, resource packs and shaders.
//!
//! Before an update, the old files are kept in `update_undo/<date>` in the instance folder, with
//! `update.json` next to them. Undoing puts them back and moves the new files to Recently deleted.
//! Files that were removed or replaced since the update are left alone.

use std::{
    io,
    path::{Path, PathBuf},
};

use bridge::{
    install::{ContentDownload, ContentInstall, ContentInstallPath, InstallTarget},
    instance::{ContentFolder, InstanceID, InstancePath},
    message::MessageToFrontend,
    modal_action::ModalAction,
    recently_deleted::DATE_FORMAT,
    safe_path::SafePath,
    undo_update::LastUpdate,
};
use chrono::{Local, NaiveDateTime, TimeDelta};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::{
    BackendState,
    instance::{Instance, InstanceContentDirectories},
    recently_deleted::FileBatch,
};

const FOLDER: &str = "update_undo";
const FILE: &str = "update.json";
const KEEP_DAYS: i64 = 7;
const DISABLED: &str = ".disabled";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Change {
    /// `mods`, `resourcepacks` or `shaderpacks`.
    folder: String,
    /// Paths inside that folder.
    old: String,
    new: String,
    new_sha1: String,
}

impl Change {
    fn resolve(&self, directories: &InstanceContentDirectories, path: &str) -> Option<PathBuf> {
        Some(SafePath::new(path)?.to_path(&directories.content_folders[ContentFolder::from_folder_name(&self.folder)?]))
    }

    /// Where the updated file is now, if it's still there, and where the old one goes. An update
    /// that was turned on or off since then stays that way.
    fn find(&self, directories: &InstanceContentDirectories) -> Option<(PathBuf, PathBuf)> {
        let base = |path: &str| path.strip_suffix(DISABLED).unwrap_or(path).to_string();
        ["", DISABLED].into_iter().find_map(|suffix| {
            let new = self.resolve(directories, &(base(&self.new) + suffix))?;
            let sha1 = hex::encode(Sha1::digest(std::fs::read(&new).ok()?));
            (sha1 == self.new_sha1).then_some((new, self.resolve(directories, &(base(&self.old) + suffix))?))
        })
    }
}

/// Whether `path`, inside an instance folder, belongs to this. It isn't synced to other computers.
pub fn is_undo_file(path: &str) -> bool {
    path.strip_prefix(FOLDER).is_some_and(|rest| rest.starts_with('/'))
}

fn save(entry: &Path, changes: &[Change]) -> io::Result<()> {
    crate::fs::write_safe(&entry.join(FILE), &serde_json::to_vec(changes).map_err(io::Error::other)?)
}

/// Keeps the files that `installs` replaces. Returns the folder they are in.
fn keep_files(
    instance_folder: &Path,
    directories: &InstanceContentDirectories,
    installs: &[ContentInstall],
) -> io::Result<PathBuf> {
    let date = Local::now().format(DATE_FORMAT).to_string();
    let folder = instance_folder.join(FOLDER);
    let entry = folder.join(&*crate::fs::unique_name(&folder, &date, true));

    let mut changes = Vec::new();
    for file in installs.iter().flat_map(|install| install.files.iter()) {
        let Some(replaced @ InstancePath::InContentFolder { folder, path: old }) = &file.replace_old else {
            continue;
        };
        let ContentInstallPath::InContentFolder { path: Some(new), .. } = &file.path else {
            continue;
        };
        let new_sha1 = match &file.download {
            ContentDownload::Url { sha1, .. } => hex::encode(sha1),
            ContentDownload::File { path } => hex::encode(Sha1::digest(std::fs::read(path)?)),
            _ => continue,
        };
        let kept = old.to_path(&entry.join(folder.folder_name()));
        if let Some(parent) = kept.parent() {
            std::fs::create_dir_all(parent)?;
        }
        crate::fs::fastcopy(&directories.resolve(replaced.clone()), &kept, true, true)?;
        changes.push(Change {
            folder: folder.folder_name().into(),
            old: old.as_str().into(),
            new: new.as_str().into(),
            new_sha1,
        });
    }
    std::fs::create_dir_all(&entry)?;
    save(&entry, &changes)?;
    Ok(entry)
}

/// Forgets the files that weren't updated after all, for example because a download failed.
fn forget_failed(entry: &Path, directories: &InstanceContentDirectories) -> io::Result<()> {
    let mut changes: Vec<Change> = crate::fs::read_json(&entry.join(FILE)).map_err(io::Error::other)?;
    changes.retain(|change| change.find(directories).is_some());
    if changes.is_empty() {
        std::fs::remove_dir_all(entry)
    } else {
        save(entry, &changes)
    }
}

/// The last update that can be undone. Removes the ones that are too old.
fn last_update(instance_folder: &Path) -> Option<(PathBuf, NaiveDateTime, Vec<Change>)> {
    let cutoff = Local::now().naive_local() - TimeDelta::days(KEEP_DAYS);
    let mut last: Option<(PathBuf, NaiveDateTime, Vec<Change>)> = None;
    for entry in std::fs::read_dir(instance_folder.join(FOLDER)).ok()?.flatten() {
        let (name, path) = (entry.file_name(), entry.path());
        let Some(date) = name
            .to_str()
            .and_then(|name| NaiveDateTime::parse_and_remainder(name, DATE_FORMAT).ok())
            .map(|(date, _)| date)
        else {
            continue;
        };
        if date < cutoff {
            if let Err(err) = std::fs::remove_dir_all(&path) {
                log::warn!("Unable to remove {path:?}: {err}");
            }
        } else if last.as_ref().is_none_or(|(last_path, ..)| *last_path < path)
            && let Ok(changes) = crate::fs::read_json(&path.join(FILE))
        {
            last = Some((path, date, changes));
        }
    }
    last
}

/// Puts the old files back. `replaced` is called with the old file, the updated file and where the
/// old file goes, before anything is changed. Returns how many files were put back.
fn put_back(
    entry: &Path,
    changes: &[Change],
    directories: &InstanceContentDirectories,
    trash: &FileBatch,
    replaced: impl Fn(&Path, &Path, &Path),
) -> io::Result<usize> {
    let mut count = 0;
    for change in changes {
        let Some((new, old)) = change.find(directories) else {
            continue;
        };
        if new != old && old.exists() {
            continue;
        }
        let kept = entry.join(&change.folder).join(&change.old);
        if !kept.is_file() {
            continue;
        }
        // Copied first, so that a full disk doesn't leave the instance without the mod.
        let copy = old.with_added_extension("undo");
        crate::fs::fastcopy(&kept, &copy, true, true).inspect_err(|_| _ = std::fs::remove_file(&copy))?;
        replaced(&kept, &new, &old);
        trash
            .move_in(&new)
            .and_then(|()| std::fs::rename(&copy, &old))
            .inspect_err(|_| _ = std::fs::remove_file(&copy))?;
        count += 1;
    }
    std::fs::remove_dir_all(entry)?;
    Ok(count)
}

/// Backs up the instance's worlds before its mods are updated, if that's turned on in the settings.
/// The update must not go on after an error.
pub async fn back_up_worlds(
    backend: &BackendState,
    installs: &[ContentInstall],
    modal_action: &ModalAction,
) -> Result<(), String> {
    let mod_updates = |install: &ContentInstall| {
        install.files.iter().any(|file| {
            matches!(
                file.replace_old,
                Some(InstancePath::InContentFolder {
                    folder: ContentFolder::Mods,
                    ..
                })
            )
        })
    };
    let Some(InstallTarget::Instance(id)) =
        installs.iter().find(|install| mod_updates(install)).map(|install| install.target.clone())
    else {
        return Ok(());
    };
    if !backend.config.lock().get().back_up_worlds {
        return Ok(());
    }
    // The game can't launch and nothing is synced while this is held.
    let _guard = crate::cloud_sync::SYNC_LOCK.lock().await;
    let worlds = {
        let instance_state = backend.instance_state.read();
        let instance = instance_state.instances.get(id).ok_or("The instance is gone")?;
        let worlds = crate::worlds::all(instance);
        if !worlds.is_empty() && crate::mod_search::is_in_use(instance) {
            return Err("Close the game first, so that its worlds can be backed up before the update".into());
        }
        worlds
    };
    if worlds.is_empty() {
        Ok(())
    } else {
        crate::worlds::back_up_changed(worlds, modal_action).await
    }
}

/// Call this before an update. Returns what to give to [`after_update`].
pub fn before_update(backend: &BackendState, id: InstanceID, installs: &[ContentInstall]) -> Option<PathBuf> {
    if installs
        .iter()
        .flat_map(|install| install.files.iter())
        .all(|file| file.replace_old.is_none())
    {
        return None;
    }
    let mut instance_state = backend.instance_state.write();
    let instance = instance_state.instances.get_mut(id)?;
    keep_files(&instance.root_path, &instance.get_active_content_directories(), installs)
        .inspect_err(|err| backend.send.send_warning(format!("This update can't be undone: {err}")))
        .ok()
}

pub fn after_update(backend: &BackendState, id: InstanceID, entry: Option<PathBuf>) {
    let mut instance_state = backend.instance_state.write();
    if let Some(entry) = entry
        && let Some(instance) = instance_state.instances.get_mut(id)
    {
        if let Err(err) = forget_failed(&entry, &instance.get_active_content_directories()) {
            log::error!("Unable to finish {entry:?}: {err}");
        }
        send_last_update(backend, instance);
    }
}

/// Like [`before_update`], for files that the user picked.
pub fn before_install(backend: &BackendState, install: &ContentInstall) -> Option<(InstanceID, PathBuf)> {
    let InstallTarget::Instance(id) = install.target else {
        return None;
    };
    Some((id, before_update(backend, id, std::slice::from_ref(install))?))
}

pub fn after_install(backend: &BackendState, undo: Option<(InstanceID, PathBuf)>) {
    if let Some((id, entry)) = undo {
        after_update(backend, id, Some(entry));
    }
}

/// Tells the frontend whether there's an update to undo.
pub fn send_last_update(backend: &BackendState, instance: &Instance) {
    let last_update = last_update(&instance.root_path).map(|(_, date, changes)| LastUpdate {
        count: changes.len(),
        date: date.format(DATE_FORMAT).to_string().into(),
    });
    backend.send.send(MessageToFrontend::LastUpdateChanged {
        id: instance.id,
        last_update,
    });
}

pub fn undo(backend: &std::sync::Arc<BackendState>, id: InstanceID) {
    let mut instance_state = backend.instance_state.write();
    let Some(instance) = instance_state.instances.get_mut(id) else {
        return;
    };
    if crate::mod_search::is_in_use(instance) {
        backend.send.send_warning("Close the game first");
        return;
    }
    if let Some((entry, _, changes)) = last_update(&instance.root_path) {
        let directories = instance.get_active_content_directories();
        let trash = FileBatch::new(
            &backend.directories,
            &instance.dot_minecraft_path,
            format!("{} (undone update)", instance.name),
        );
        let result = put_back(&entry, &changes, &directories, &trash, |kept, new, old| {
            backend.replace_aux_path(new, &backend.mod_metadata_manager.get_path(kept), old);
            if new.starts_with(&directories.content_folders[ContentFolder::Shaders]) {
                BackendState::replace_shaderpack_settings_path(new, old);
            }
        });
        match result {
            Ok(count) if count == changes.len() => backend.send.send_success("The update is undone"),
            Ok(count) => backend.send.send_info(format!(
                "{count} of {} updates are undone. The other files were changed since then.",
                changes.len()
            )),
            Err(err) => backend.send.send_error(format!("Unable to undo the update: {err}")),
        }
    }
    send_last_update(backend, instance);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::directories::LauncherDirectories;

    /// An instance with mods in a fresh launcher folder, removed when dropped.
    struct TestInstance {
        root: PathBuf,
        folder: PathBuf,
        directories: InstanceContentDirectories,
    }

    impl TestInstance {
        fn new(test: &str) -> Self {
            let root = std::env::temp_dir().join(format!("pandora-undo-update-{test}-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&root);
            let folder = root.join("instances").join("Survival");
            let dot_minecraft: Arc<Path> = folder.join(".minecraft").into();
            let directories = InstanceContentDirectories {
                content_folders: enum_map::EnumMap::from_fn(|folder: ContentFolder| {
                    dot_minecraft.join(folder.folder_name()).into()
                }),
                dot_minecraft,
            };
            std::fs::create_dir_all(&directories.content_folders[ContentFolder::Mods]).unwrap();
            Self {
                root,
                folder,
                directories,
            }
        }

        fn mod_path(&self, name: &str) -> PathBuf {
            self.directories.content_folders[ContentFolder::Mods].join(name)
        }

        fn write(&self, name: &str, content: &str) {
            // Like a real install, which never writes into the old file.
            _ = std::fs::remove_file(self.mod_path(name));
            std::fs::write(self.mod_path(name), content).unwrap();
        }

        /// The mod files with their content, sorted.
        fn mods(&self) -> Vec<(String, String)> {
            let mut mods: Vec<_> = std::fs::read_dir(self.mod_path(""))
                .unwrap()
                .flatten()
                .map(|entry| (entry.file_name().into_string().unwrap(), std::fs::read_to_string(entry.path()).unwrap()))
                .collect();
            mods.sort();
            mods
        }

        /// Updates mods from `(old name, new name, new content)`. `fails` is the new name of one that isn't downloaded.
        fn update(&self, mods: &[(&str, &str, &str)], fails: &str) {
            let installs: Vec<ContentInstall> = mods
                .iter()
                .map(|(old, new, content)| ContentInstall {
                    target: bridge::install::InstallTarget::Instance(InstanceID::dangling()),
                    loader: schema::loader::Loader::Fabric,
                    minecraft_version: "1.21".into(),
                    files: [bridge::install::ContentInstallFile {
                        replace_old: Some(InstancePath::InContentFolder {
                            folder: ContentFolder::Mods,
                            path: SafePath::new(old).unwrap(),
                        }),
                        path: ContentInstallPath::InContentFolder {
                            folder: Some(ContentFolder::Mods),
                            path: SafePath::new(new),
                        },
                        download: ContentDownload::Url {
                            url: "".into(),
                            sha1: Sha1::digest(content).into(),
                            size: content.len(),
                        },
                        content_source: schema::content::ContentSource::Manual,
                        reason: schema::content::ContentInstallReason::Update,
                    }]
                    .into(),
                })
                .collect();
            let entry = keep_files(&self.folder, &self.directories, &installs).unwrap();
            for (old, new, content) in mods {
                if *new != fails {
                    std::fs::remove_file(self.mod_path(old)).unwrap();
                    self.write(new, content);
                }
            }
            forget_failed(&entry, &self.directories).unwrap();
        }

        fn undo(&self) -> usize {
            let (entry, _, changes) = last_update(&self.folder).unwrap();
            let launcher = LauncherDirectories::new(self.root.clone().into());
            let trash = FileBatch::new(&launcher, &self.directories.dot_minecraft, "Survival (undone update)".into());
            put_back(&entry, &changes, &self.directories, &trash, |_, _, _| {}).unwrap()
        }
    }

    impl Drop for TestInstance {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn files(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files.iter().map(|(name, content)| (name.to_string(), content.to_string())).collect()
    }

    #[test]
    fn puts_old_versions_back() {
        let test = TestInstance::new("back");
        let before = files(&[
            ("iris-1.jar", "iris 1"),
            ("lithium.jar", "lithium 1"),
            ("sodium-1.jar.disabled", "sodium 1"),
        ]);
        before.iter().for_each(|(name, content)| test.write(name, content));

        test.update(
            &[
                ("iris-1.jar", "iris-2.jar", "iris 2"),
                ("lithium.jar", "lithium.jar", "lithium 2"),
                ("sodium-1.jar.disabled", "sodium-2.jar.disabled", "sodium 2"),
            ],
            "",
        );
        assert_eq!(
            test.mods(),
            files(&[
                ("iris-2.jar", "iris 2"),
                ("lithium.jar", "lithium 2"),
                ("sodium-2.jar.disabled", "sodium 2")
            ])
        );

        assert_eq!(test.undo(), 3);
        assert_eq!(test.mods(), before);
        assert!(last_update(&test.folder).is_none());

        // The new versions are in Recently deleted.
        let trash = std::fs::read_dir(test.root.join("recently_deleted"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(std::fs::read_to_string(trash.join("mods/lithium.jar")).unwrap(), "lithium 2");
        assert!(trash.join("mods/iris-2.jar").is_file());
    }

    #[test]
    fn leaves_later_changes_alone() {
        let test = TestInstance::new("later");
        for name in ["a-1.jar", "b-1.jar", "c-1.jar", "d-1.jar"] {
            test.write(name, name);
        }
        test.update(
            &[
                ("a-1.jar", "a-2.jar", "a 2"),
                ("b-1.jar", "b-2.jar", "b 2"),
                ("c-1.jar", "c-2.jar", "c 2"),
                ("d-1.jar", "d-2.jar", "d 2"),
            ],
            "d-2.jar",
        );
        assert_eq!(last_update(&test.folder).unwrap().2.len(), 3, "the failed one isn't counted");

        // Turned off, removed and replaced since the update.
        std::fs::rename(test.mod_path("a-2.jar"), test.mod_path("a-2.jar.disabled")).unwrap();
        std::fs::remove_file(test.mod_path("b-2.jar")).unwrap();
        test.write("c-2.jar", "my own c");

        assert_eq!(test.undo(), 1);
        assert_eq!(
            test.mods(),
            files(&[
                ("a-1.jar.disabled", "a-1.jar"),
                ("c-2.jar", "my own c"),
                ("d-1.jar", "d-1.jar")
            ])
        );
    }

    #[test]
    fn undoes_updates_one_by_one_and_forgets_old_ones() {
        let test = TestInstance::new("steps");
        test.write("a-1.jar", "1");
        test.update(&[("a-1.jar", "a-2.jar", "2")], "");
        test.update(&[("a-2.jar", "a-3.jar", "3")], "");
        // An update where everything failed leaves nothing to undo.
        test.update(&[("a-3.jar", "a-4.jar", "4")], "a-4.jar");

        let too_old = test.folder.join(FOLDER).join("2020-01-01 10.00.00");
        std::fs::create_dir_all(&too_old).unwrap();
        test.undo();
        assert_eq!(test.mods(), files(&[("a-2.jar", "2")]));
        assert!(!too_old.exists());
        test.undo();
        assert_eq!(test.mods(), files(&[("a-1.jar", "1")]));
        assert!(last_update(&test.folder).is_none());
    }

    #[test]
    fn undo_files_are_recognised() {
        assert!(is_undo_file("update_undo/2026-12-22 01.50.00/update.json"));
        assert!(!is_undo_file("update_undo_notes.txt"));
        assert!(!is_undo_file(".minecraft/update_undo/x"));
    }
}
