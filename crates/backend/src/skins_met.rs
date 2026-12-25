//! The skins of the players you met. The game keeps every skin it shows in `assets/skins`, one
//! folder for all instances, so after a game what's new there is written down with the name of
//! the instance. `skin_names` finds out whose skin it is. All of it is also kept in the synced
//! folder, for the user's other computers.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::DirEntry,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use bridge::skins_met::SkinMet;
use image::GenericImageView;
use parking_lot::Mutex;
use schema::unique_bytes::UniqueBytes;
use serde::{Serialize, de::DeserializeOwned};

use crate::{directories::LauncherDirectories, skin_manager::SkinManager, skin_names::Names};

/// File name of a skin to the instance that downloaded it.
type Instances = BTreeMap<String, Arc<str>>;

pub static WRITING: Mutex<()> = Mutex::new(());

/// The name of the synced folder with the skins, and of the files with the instances and players.
pub const SYNCED: &str = "skins_met";
pub const INSTANCES: &str = "skins_met.json";
pub const NAMES: &str = "skin_names.json";

/// Every skin and cape that this computer or another one downloaded.
pub fn files(directories: &LauncherDirectories) -> impl Iterator<Item = (String, DirEntry, SystemTime)> {
    let mut seen = BTreeSet::new();
    files_in(&directories.assets_root_dir.join("skins"))
        .chain(files_in(&directories.own_synced_dir.join(SYNCED)))
        .filter(move |(name, ..)| seen.insert(name.clone()))
}

/// The files in `folder`, which are in folders named after the start of their name.
fn files_in(folder: &Path) -> impl Iterator<Item = (String, DirEntry, SystemTime)> + use<> {
    let folders = std::fs::read_dir(folder).into_iter().flatten().flatten();
    folders
        .flat_map(|folder| std::fs::read_dir(folder.path()).into_iter().flatten().flatten())
        .filter_map(|file| {
            let metadata = file.metadata().ok().filter(|metadata| metadata.is_file())?;
            Some((file.file_name().into_string().ok()?, file, metadata.modified().ok()?))
        })
}

pub fn load<T: Default + DeserializeOwned>(path: &Path) -> T {
    if !path.exists() {
        return T::default();
    }
    crate::fs::read_json(path)
        .inspect_err(|err| log::error!("Can't read {}: {err:?}", path.display()))
        .unwrap_or_default()
}

pub fn save(path: &Path, value: &impl Serialize) {
    let result = serde_json::to_vec(value)
        .map_err(std::io::Error::other)
        .and_then(|bytes| crate::fs::write_safe(path, &bytes));
    if let Err(err) = result {
        log::error!("Can't write {}: {err}", path.display());
    }
}

/// Remembers that the skins downloaded in the last `played` are from this instance.
pub fn collect(directories: &LauncherDirectories, instance: &str, played: Duration) {
    // Some file systems only keep whole seconds, and so does the play time.
    let Some(started) = SystemTime::now().checked_sub(played + Duration::from_secs(2)) else {
        return;
    };
    let _guard = WRITING.lock();
    let path = directories.root_launcher_dir.join(INSTANCES);
    let mut instances: Instances = load(&path);
    let before = instances.len();
    for (name, _, seen) in files_in(&directories.assets_root_dir.join("skins")) {
        if seen >= started {
            instances.entry(name).or_insert_with(|| instance.into());
        }
    }
    if instances.len() == before {
        return;
    }
    log::info!("{instance} met {} new skins and capes", instances.len() - before);
    save(&path, &instances);
}

/// Every skin that is still there, newest first.
pub fn list(directories: &LauncherDirectories) -> Vec<SkinMet> {
    let [own, synced] = [&directories.root_launcher_dir, &directories.own_synced_dir];
    let instances = merge_instances([load(&own.join(INSTANCES)), load(&synced.join(INSTANCES))]);
    let names = merge_names([load(&own.join(NAMES)), load(&synced.join(NAMES))]);
    let mut skins: Vec<_> = files(directories)
        .filter_map(|(name, file, seen)| {
            let bytes = std::fs::read(file.path()).ok()?;
            is_skin(&bytes).then(|| SkinMet {
                skin: UniqueBytes::new(&bytes),
                path: file.path().into(),
                seen,
                instance: instances.get(&name).cloned(),
                players: names.get(&name).into_iter().flatten().cloned().collect(),
            })
        })
        .collect();
    skins.sort_by(|a, b| b.seen.cmp(&a.seen).then_with(|| a.path.cmp(&b.path)));
    skins
}

/// How many skins the synced folder doesn't have yet.
pub fn not_shared(directories: &LauncherDirectories) -> usize {
    let assets = directories.assets_root_dir.join("skins");
    files_in(&assets)
        .filter(|(_, file, _)| {
            let path = file.path();
            path.strip_prefix(&assets)
                .is_ok_and(|relative| !directories.own_synced_dir.join(SYNCED).join(relative).exists())
                && std::fs::read(&path).is_ok_and(|bytes| is_skin(&bytes))
        })
        .count()
}

/// Every computer has to get the same result, or they would keep changing each other's.
fn merge_instances(all: impl IntoIterator<Item = Instances>) -> Instances {
    let mut merged = Instances::new();
    for (skin, instance) in all.into_iter().flatten() {
        let first = merged.entry(skin).or_insert_with(|| instance.clone());
        if instance < *first {
            *first = instance;
        }
    }
    merged
}

fn merge_names(all: impl IntoIterator<Item = Names>) -> Names {
    let mut merged = Names::new();
    for (skin, players) in all.into_iter().flatten() {
        merged.entry(skin).or_default().extend(players);
    }
    merged
}

/// Puts what's new in the synced folder, right before that is synced. `cloud` is the folder of the
/// other computers that belongs to `LauncherDirectories::own_synced_dir`.
pub fn share(directories: &LauncherDirectories, cloud: &Path) {
    let _guard = WRITING.lock();
    let synced = &directories.own_synced_dir;
    for (_, file, seen) in files_in(&directories.assets_root_dir.join("skins")) {
        let path = file.path();
        let Some(relative) = path
            .strip_prefix(&directories.assets_root_dir)
            .ok()
            .and_then(|path| path.strip_prefix("skins").ok())
        else {
            continue;
        };
        let copy = synced.join(SYNCED).join(relative);
        if copy.exists() {
            continue;
        }
        let Some(bytes) = std::fs::read(&path).ok().filter(|bytes| is_skin(bytes)) else {
            continue;
        };
        // The same skin from another computer is no other version of it.
        let seen = std::fs::metadata(cloud.join(SYNCED).join(relative))
            .and_then(|metadata| metadata.modified())
            .unwrap_or(seen);
        let written = copy
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| crate::fs::write_safe(&copy, &bytes))
            .and_then(|()| std::fs::File::options().write(true).open(&copy)?.set_modified(seen));
        if let Err(err) = written {
            log::error!("Can't put a skin in the synced folder: {err}");
            return;
        }
    }
    share_list(INSTANCES, directories, cloud, merge_instances);
    share_list(NAMES, directories, cloud, merge_names);
}

fn share_list<T: Default + PartialEq + Serialize + DeserializeOwned>(
    name: &str,
    directories: &LauncherDirectories,
    cloud: &Path,
    merge: fn([T; 3]) -> T,
) {
    let [own, synced, cloud] =
        [&directories.root_launcher_dir, &directories.own_synced_dir, cloud].map(|folder| folder.join(name));
    let merged = merge([load(&own), load(&synced), load(&cloud)]);
    // If the cloud has it already, the sync brings it.
    if merged != load(&synced) && merged != load(&cloud) {
        save(&synced, &merged);
    }
    if merged != load(&own) {
        save(&own, &merged);
    }
}

/// Capes are in the same folder. They are as big as an old skin, but have nothing where the
/// leg of a skin is.
fn is_skin(bytes: &[u8]) -> bool {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png).is_ok_and(|image| {
        SkinManager::is_valid_size(&image) && (image.height() == 64 || image.get_pixel(5, 25)[3] > 0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_scan::tests::TempDir;

    fn picture(height: u32, legs: bool, shade: u8) -> Vec<u8> {
        let mut picture = image::RgbaImage::from_pixel(64, height, image::Rgba([shade, 0, 0, 255]));
        if !legs {
            image::imageops::replace(&mut picture, &image::RgbaImage::new(64, 15), 0, 17);
        }
        let mut bytes = Vec::new();
        picture.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        bytes
    }

    #[test]
    fn new_skins_get_the_instance() {
        let dir = TempDir::new(line!());
        let directories = LauncherDirectories::new(dir.path().into());
        let write = |name: &str, bytes: &[u8], age: u64| {
            let folder = directories.assets_root_dir.join("skins").join(&name[..2]);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join(name);
            std::fs::write(&path, bytes).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
        };
        let found = || {
            list(&directories)
                .into_iter()
                .map(|met| {
                    (
                        met.path.file_name().unwrap().to_str().unwrap().to_owned(),
                        met.instance.as_deref().map(str::to_owned),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert!(found().is_empty());

        write("aaold", &picture(64, true, 1), 5000);
        write("aanew", &picture(64, true, 2), 50);
        write("bbclassic", &picture(32, true, 3), 60);
        write("bbcape", &picture(32, false, 4), 40);
        write("cctext", b"not a picture", 30);
        collect(&directories, "Survival", Duration::from_secs(100));
        // A later game doesn't take them over.
        write("ddlater", &picture(64, true, 5), 5);
        collect(&directories, "Creative", Duration::from_secs(100));

        let expected = [
            ("ddlater", Some("Creative")),
            ("aanew", Some("Survival")),
            ("bbclassic", Some("Survival")),
            ("aaold", None),
        ];
        assert_eq!(found(), expected.map(|(name, instance)| (name.to_owned(), instance.map(str::to_owned))));
    }
}
