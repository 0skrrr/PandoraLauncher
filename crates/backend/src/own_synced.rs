//! What Pandora itself keeps in the synced folder, so that it's the same on every computer of the
//! user: the skin library, skin parts (see `skin_parts`), the skins they met (see `skins_met`), and
//! the names of custom syncs (see `syncing`).

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use bridge::message::SkinSyncState;
use schema::backend_config::BackendConfig;

use crate::{
    cloud_sync::{self, SyncState},
    directories::LauncherDirectories,
    fs::unique_name,
    skin_parts, skins_met,
};

pub const FOLDER: &str = ".pandora";
/// The skin library in it.
const SKINS: &str = "skins";

/// Whether this path in the synced folder is one of these files.
pub fn is_own(relative: &str) -> bool {
    relative.strip_prefix(FOLDER).is_some_and(|rest| rest.starts_with('/'))
}

/// Whether the user turned the sync of this path off. If it's turned on again, both sides are put
/// together as if they were never synced.
pub fn is_off(relative: &str, config: &BackendConfig) -> bool {
    let Some(own) = relative.strip_prefix(FOLDER).and_then(|rest| rest.strip_prefix('/')) else {
        return false;
    };
    match own.split('/').next() {
        Some(SKINS | skin_parts::FOLDER) => config.skins_sync_off,
        Some(skins_met::SYNCED | skins_met::INSTANCES | skins_met::NAMES) => config.skins_met_sync_off,
        _ => false,
    }
}

/// Adds how it's going with the skins.
pub fn add_skins(state: &mut bridge::message::SyncState, config: &BackendConfig, directories: &LauncherDirectories) {
    let last = if config.cloud_folder.is_some() {
        cloud_sync::load_state(directories)
    } else {
        SyncState::default()
    };
    let count = |folder: &str, off: bool| {
        let files = cloud_sync::scan(&directories.own_synced_dir.join(folder))
            .map(|scan| scan.files)
            .unwrap_or_default();
        let synced = files
            .iter()
            .filter(|(path, stamp)| {
                last.files
                    .get(&format!("{FOLDER}/{folder}/{path}"))
                    .is_some_and(|last| last.same_as(stamp))
            })
            .count();
        SkinSyncState {
            enabled: !off,
            synced,
            total: files.len(),
        }
    };
    state.skins = count(SKINS, config.skins_sync_off);
    state.skins_met = count(skins_met::SYNCED, config.skins_met_sync_off);
    state.skins_met.total += skins_met::not_shared(directories);
    state.has_cloud_folder = config.cloud_folder.is_some();
    state.last_sync = state.has_cloud_folder.then(|| cloud_sync::last_sync(directories)).flatten();
}

/// The skin library used to be in the launcher folder.
pub fn move_skin_library(directories: &LauncherDirectories) {
    let old = directories.root_launcher_dir.join("skins");
    let new = &directories.skin_library_dir;
    let moved = || {
        std::fs::create_dir_all(new)?;
        if !old.is_dir() {
            return Ok(());
        }
        for file in std::fs::read_dir(&old)? {
            let file = file?;
            if let Some(name) = file.file_name().to_str()
                && file.file_type()?.is_file()
            {
                crate::fs::rename_with_fallback_across_devices(
                    &file.path(),
                    &new.join(&*unique_name(new, name, false)),
                )?;
            }
        }
        // Something else can be in it.
        _ = std::fs::remove_dir(&old);
        io::Result::Ok(())
    };
    if let Err(err) = moved() {
        log::error!("Can't move the skin library to {new:?}: {err}");
    }
}

/// Runs right before the synced folder is synced with `cloud`. `state` is from the last sync.
pub fn prepare(directories: &LauncherDirectories, cloud: &Path, state: &SyncState, config: &BackendConfig) {
    let cloud = cloud.join(FOLDER);
    crate::syncing::remember_custom(&config.sync_targets, directories);
    if !config.skins_met_sync_off {
        skins_met::share(directories, &cloud);
    }
    for folder in [SKINS, skin_parts::FOLDER] {
        if !config.skins_sync_off
            && let Err(err) = keep_both_skins(directories, folder, &cloud, state)
        {
            log::error!("Can't compare {folder} with the one in the cloud folder: {err}");
        }
    }
}

struct Skin {
    /// The name as every computer sees it.
    key: String,
    name: String,
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

fn skins_in(folder: &Path) -> io::Result<Vec<Skin>> {
    let normalizer = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
    let mut skins = Vec::new();
    for file in std::fs::read_dir(folder)? {
        let file = file?;
        let metadata = file.metadata()?;
        if let Ok(name) = file.file_name().into_string()
            && metadata.is_file()
        {
            let key = normalizer.normalize(&name).to_lowercase();
            skins.push(Skin {
                key,
                name,
                path: file.path(),
                size: metadata.len(),
                modified: metadata.modified()?,
            });
        }
    }
    Ok(skins)
}

/// Skins that were added on two computers can have the same name. The sync would keep only the
/// newer one, so the one from here gets another name. If they are the same skin, it becomes the
/// same file.
fn keep_both_skins(directories: &LauncherDirectories, folder: &str, cloud: &Path, state: &SyncState) -> io::Result<()> {
    let (here, cloud) = (&directories.own_synced_dir.join(folder), &cloud.join(folder));
    if !cloud.is_dir() || !here.is_dir() {
        return Ok(());
    }
    let synced: BTreeSet<String> = state
        .files
        .keys()
        .filter_map(|path| {
            Some(
                path.strip_prefix(FOLDER)?
                    .strip_prefix('/')?
                    .strip_prefix(folder)?
                    .strip_prefix('/')?
                    .to_lowercase(),
            )
        })
        .collect();
    let cloud_skins = skins_in(cloud)?;
    let skins = skins_in(here)?;
    let mut taken: BTreeSet<String> = skins.iter().chain(&cloud_skins).map(|skin| skin.key.clone()).collect();
    let mut here_keys: BTreeSet<String> = skins.iter().map(|skin| skin.key.clone()).collect();

    for skin in skins.iter().filter(|skin| !synced.contains(&skin.key)) {
        let bytes = std::fs::read(&skin.path)?;
        let is_same =
            |other: &&Skin| other.size == skin.size && std::fs::read(&other.path).is_ok_and(|other| other == bytes);
        // The one with the same name first.
        let same = cloud_skins
            .iter()
            .filter(|other| other.key == skin.key)
            .find(is_same)
            .or_else(|| cloud_skins.iter().filter(|other| !here_keys.contains(&other.key)).find(is_same));
        if let Some(same) = same {
            let path = here.join(&same.name);
            if same.key != skin.key {
                std::fs::rename(&skin.path, &path)?;
                here_keys.insert(same.key.clone());
            }
            let path = if same.key == skin.key { &skin.path } else { &path };
            std::fs::File::options().write(true).open(path)?.set_modified(same.modified)?;
        } else if cloud_skins.iter().any(|other| other.key == skin.key) {
            let (stem, extension) = skin.name.rsplit_once('.').unwrap_or((&skin.name, "png"));
            let free = (2..)
                .map(|number| format!("{stem} ({number}).{extension}"))
                .find(|name| taken.insert(name.to_lowercase()));
            std::fs::rename(&skin.path, here.join(free.unwrap_or_default()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use super::*;
    use crate::{
        cloud_sync::{SyncSummary, two_way_sync},
        recently_deleted::FileBatch,
        world_scan::tests::TempDir,
    };

    struct Computer {
        directories: LauncherDirectories,
        cloud: PathBuf,
        state: SyncState,
        config: BackendConfig,
    }

    impl Computer {
        fn try_sync(&mut self) -> io::Result<SyncSummary> {
            prepare(&self.directories, &self.cloud, &self.state, &self.config);
            let synced = self.directories.synced_dir.clone();
            two_way_sync(
                &synced,
                &self.cloud,
                &mut self.state,
                &|path| is_off(path, &self.config),
                &FileBatch::new(&self.directories, &synced, "Synced files".into()),
            )
        }

        fn sync(&mut self) {
            let summary = self.try_sync().unwrap();
            assert!(summary.failed.is_empty(), "{summary:?}");
        }

        fn add_skin(&self, name: &str, text: &str) {
            write(&self.directories.skin_library_dir.join(name), text.as_bytes());
        }

        fn skins(&self) -> BTreeMap<String, String> {
            std::fs::read_dir(&self.directories.skin_library_dir)
                .unwrap()
                .flatten()
                .map(|file| (file.file_name().into_string().unwrap(), std::fs::read_to_string(file.path()).unwrap()))
                .collect()
        }

        fn meet(&self, name: &str, shade: u8) {
            let mut bytes = Vec::new();
            image::RgbaImage::from_pixel(64, 64, image::Rgba([shade, 0, 0, 255]))
                .write_to(&mut io::Cursor::new(&mut bytes), image::ImageFormat::Png)
                .unwrap();
            write(&self.directories.assets_root_dir.join("skins").join(&name[..2]).join(name), &bytes);
        }

        fn write_list(&self, name: &str, list: serde_json::Value) {
            write(&self.directories.root_launcher_dir.join(name), list.to_string().as_bytes());
        }

        /// The skins that were met, with the instance and players.
        fn met(&self) -> Vec<String> {
            let mut met: Vec<_> = crate::skins_met::list(&self.directories)
                .into_iter()
                .map(|met| {
                    format!(
                        "{} {} {}",
                        met.path.file_name().unwrap().to_str().unwrap(),
                        met.instance.as_deref().unwrap_or("-"),
                        met.players.join("+")
                    )
                })
                .collect();
            met.sort();
            met
        }

        fn custom(&self) -> Vec<(String, bool)> {
            let mut instances = crate::BackendStateInstances {
                instances: Default::default(),
                instances_generation: 0,
            };
            let state =
                crate::syncing::get_sync_state(&self.config.sync_targets, &mut instances, &self.directories).unwrap();
            state
                .targets
                .into_iter()
                .filter(|(name, target)| crate::syncing::is_custom(name, target.is_file))
                .map(|(name, target)| (name.to_string(), target.enabled))
                .collect()
        }

        fn trash_is_empty(&self) -> bool {
            !crate::recently_deleted::folder(&self.directories).exists()
        }
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn age(path: &Path, seconds: u64) {
        let time = SystemTime::now() - std::time::Duration::from_secs(seconds);
        std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }

    fn computers(temp: &TempDir) -> [Computer; 2] {
        let cloud = temp.path().join("cloud");
        std::fs::create_dir(&cloud).unwrap();
        ["mac", "pc"].map(|name| {
            let directories = LauncherDirectories::new(temp.path().join(name).into());
            move_skin_library(&directories);
            Computer {
                directories,
                cloud: cloud.clone(),
                state: SyncState::default(),
                config: BackendConfig::default(),
            }
        })
    }

    fn map(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        files.iter().map(|(name, text)| (name.to_string(), text.to_string())).collect()
    }

    #[test]
    fn the_old_skin_library_is_moved() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().into());
        write(&temp.path().join("skins/me.png"), b"old");
        write(&directories.skin_library_dir.join("me.png"), b"new");
        move_skin_library(&directories);
        move_skin_library(&directories);
        assert!(!temp.path().join("skins").exists());
        assert_eq!(std::fs::read(directories.skin_library_dir.join("me.png")).unwrap(), b"new");
        assert_eq!(std::fs::read(directories.skin_library_dir.join("me (1).png")).unwrap(), b"old");
    }

    #[test]
    fn no_skin_is_lost_when_two_libraries_meet() {
        let temp = TempDir::new(line!());
        let [mut mac, mut pc] = computers(&temp);
        for (name, text) in [("Me.png", "mac"), ("both.png", "same"), ("a.png", "twin")] {
            mac.add_skin(name, text);
            age(&mac.directories.skin_library_dir.join(name), 500);
        }
        pc.add_skin("me.png", "pc!");
        pc.add_skin("both.png", "same");
        pc.add_skin("b.png", "twin");
        mac.sync();
        pc.sync();
        mac.sync();
        let all = map(&[
            ("Me.png", "mac"),
            ("me (2).png", "pc!"),
            ("both.png", "same"),
            ("a.png", "twin"),
        ]);
        assert_eq!((mac.skins(), pc.skins()), (all.clone(), all));
        assert!(mac.trash_is_empty() && pc.trash_is_empty());

        // Later changes are normal ones.
        std::fs::remove_file(mac.directories.skin_library_dir.join("a.png")).unwrap();
        mac.add_skin("both.png", "edited");
        mac.sync();
        pc.sync();
        assert_eq!(pc.skins(), map(&[("Me.png", "mac"), ("me (2).png", "pc!"), ("both.png", "edited")]));
        assert_eq!(pc.try_sync().unwrap(), SyncSummary::default());
    }

    #[test]
    fn skin_parts_are_kept_like_skins() {
        let temp = TempDir::new(line!());
        let [mut mac, mut pc] = computers(&temp);
        let folder = |computer: &Computer| computer.directories.own_synced_dir.join(skin_parts::FOLDER);
        write(&folder(&mac).join("Hat.png"), b"mac");
        write(&folder(&pc).join("Hat.png"), b"pc!");
        mac.sync();
        pc.config.skins_sync_off = true;
        pc.sync();
        assert_eq!(std::fs::read_dir(folder(&pc)).unwrap().count(), 1);
        pc.config.skins_sync_off = false;
        pc.sync();
        mac.sync();
        for computer in [&mac, &pc] {
            assert_eq!(std::fs::read(folder(computer).join("Hat.png")).unwrap(), b"mac");
            assert_eq!(std::fs::read(folder(computer).join("Hat (2).png")).unwrap(), b"pc!");
        }
    }

    #[test]
    fn skins_you_met_are_everywhere() {
        let temp = TempDir::new(line!());
        let [mut mac, mut pc] = computers(&temp);
        mac.meet("aa1", 1);
        mac.meet("bb1", 2);
        write(&mac.directories.assets_root_dir.join("skins/cc/cape"), b"no skin");
        mac.write_list("skins_met.json", serde_json::json!({ "aa1": "Survival", "bb1": "Survival" }));
        mac.write_list("skin_names.json", serde_json::json!({ "aa1": ["Steve"] }));
        pc.meet("aa1", 1);
        pc.meet("dd1", 3);
        pc.write_list("skins_met.json", serde_json::json!({ "aa1": "Arena" }));
        pc.write_list("skin_names.json", serde_json::json!({ "aa1": ["Alex"] }));
        for _ in 0..2 {
            mac.sync();
            pc.sync();
        }
        let all = ["aa1 Arena Alex+Steve", "bb1 Survival ", "dd1 - "];
        assert_eq!(mac.met(), all);
        assert_eq!(pc.met(), all);
        assert!(!mac.cloud.join(".pandora/skins_met/cc").exists());
        assert_eq!(mac.try_sync().unwrap(), SyncSummary::default());
        assert_eq!(pc.try_sync().unwrap(), SyncSummary::default());
    }

    #[test]
    fn custom_syncs_show_up_everywhere() {
        let temp = TempDir::new(line!());
        let [mut mac, mut pc] = computers(&temp);
        let on = |names: &[&str]| names.iter().map(|name| Arc::from(*name)).collect();
        mac.config.sync_targets.folders = on(&["replay_recordings", "config/some mod", "saves"]);
        pc.config.sync_targets.folders = on(&["replay_recordings", "saves"]);
        pc.config.sync_targets.files = on(&["options.txt", "notes.txt"]);
        mac.sync();
        pc.sync();
        mac.sync();
        let list =
            |entries: &[(&str, bool)]| entries.iter().map(|(name, on)| (name.to_string(), *on)).collect::<Vec<_>>();
        assert_eq!(
            mac.custom(),
            list(&[
                ("config/some mod", true),
                ("notes.txt", false),
                ("replay_recordings", true)
            ])
        );
        assert_eq!(
            pc.custom(),
            list(&[
                ("config/some mod", false),
                ("notes.txt", true),
                ("replay_recordings", true)
            ])
        );
        assert!(mac.trash_is_empty() && pc.trash_is_empty());

        // It stays in the list when it's turned off, until it's removed.
        pc.config.sync_targets.files = on(&["options.txt"]);
        assert!(pc.custom().contains(&("notes.txt".into(), false)));
        crate::syncing::forget_custom("notes.txt", true, &pc.directories);
        pc.sync();
        mac.sync();
        assert_eq!(mac.custom(), list(&[("config/some mod", true), ("replay_recordings", true)]));
    }

    #[test]
    fn own_files_dont_hide_that_the_rest_is_gone() {
        let temp = TempDir::new(line!());
        let [mut mac, _] = computers(&temp);
        mac.add_skin("me.png", "me");
        write(&mac.directories.synced_dir.join("config/a.toml"), b"a");
        mac.sync();
        std::fs::remove_dir_all(&mac.directories.synced_dir).unwrap();
        mac.config.sync_targets.folders.insert("replay_recordings".into());
        mac.add_skin("new.png", "new");
        assert!(mac.try_sync().is_err());
        assert!(mac.cloud.join("config/a.toml").exists());
    }

    #[test]
    fn skins_stay_here_while_their_sync_is_off() {
        let temp = TempDir::new(line!());
        let [mut mac, mut pc] = computers(&temp);
        mac.add_skin("one.png", "1");
        mac.meet("aa1", 1);
        mac.sync();
        pc.sync();
        pc.config.skins_sync_off = true;
        pc.config.skins_met_sync_off = true;
        std::fs::remove_file(pc.directories.skin_library_dir.join("one.png")).unwrap();
        pc.add_skin("two.png", "2");
        pc.meet("bb1", 2);
        mac.add_skin("three.png", "3");
        mac.sync();
        pc.sync();
        mac.sync();
        assert_eq!(pc.skins(), map(&[("two.png", "2")]));
        assert_eq!(mac.skins(), map(&[("one.png", "1"), ("three.png", "3")]));
        assert_eq!((mac.met().len(), pc.met().len()), (1, 2));

        // Nothing is deleted when it's turned on again.
        pc.config = BackendConfig::default();
        pc.sync();
        mac.sync();
        let all = map(&[("one.png", "1"), ("two.png", "2"), ("three.png", "3")]);
        assert_eq!((mac.skins(), pc.skins()), (all.clone(), all));
        assert_eq!((mac.met().len(), pc.met().len()), (2, 2));
    }
}
