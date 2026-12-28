use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use bridge::{
    message::{SyncState, SyncTargetState},
    safe_path::SafePath,
};
use once_cell::sync::Lazy;
use relative_path::PathExt;
use rustc_hash::FxHashMap;
use schema::backend_config::SyncTargets;

use crate::{BackendStateInstances, directories::LauncherDirectories};

/// Returns the sizes that the instance has now, if a sizing preset set them.
pub fn apply_to_instance(
    sync_targets: &SyncTargets,
    sizing_preset: u8,
    directories: &LauncherDirectories,
    dot_minecraft: Arc<Path>,
    instances: &mut BackendStateInstances,
) -> Option<AppliedSizing> {
    let mut applied_sizing = None;
    _ = std::fs::create_dir_all(&dot_minecraft);

    let mut dir_iterator = walkdir::WalkDir::new(&dot_minecraft).into_iter();
    while let Some(Ok(entry)) = dir_iterator.next() {
        if entry.file_type().is_dir() {
            let Ok(relative) = entry.path().relative_to(&dot_minecraft) else {
                dir_iterator.skip_current_dir();
                continue;
            };
            if sync_targets.folders.contains(relative.as_str()) {
                dir_iterator.skip_current_dir();
                continue;
            }
            let Some(safe_relative) = SafePath::from_relative_path(&relative) else {
                dir_iterator.skip_current_dir();
                continue;
            };
            let target_dir = safe_relative.to_path(&directories.synced_dir);
            if !target_dir.is_dir() {
                dir_iterator.skip_current_dir();
                continue;
            }
        }

        // Junctions count as symlinks too, not as directories.
        if entry.file_type().is_symlink() {
            let Ok(relative) = entry.path().relative_to(&dot_minecraft) else {
                continue;
            };
            if sync_targets.folders.contains(relative.as_str()) {
                continue;
            }

            #[cfg(unix)]
            if std::fs::read_link(entry.path()).is_ok_and(|target| target.starts_with(&directories.synced_dir)) {
                _ = std::fs::remove_file(entry.path());
            }
            #[cfg(windows)]
            if junction::get_target(entry.path()).is_ok_and(|target| target.starts_with(&directories.synced_dir)) {
                _ = junction::delete(entry.path());
            }
        }
    }

    for file_target in sync_targets.files.iter() {
        if &**file_target == "options.txt" {
            let fallback = &directories.synced_dir.join("fallback_options.txt");
            let target = dot_minecraft.join("options.txt");
            let mut values = create_combined_options_txt(fallback, &target, instances);
            if sizing_preset != 0 {
                applied_sizing = Some(apply_sizing_preset(sizing_preset, directories, &mut values));
            }
            let combined = create_options_txt(values);
            _ = crate::fs::write_safe(&fallback, combined.as_bytes());
            _ = crate::fs::write_safe(&target, combined.as_bytes());
        } else if let Some(path) = SafePath::new(file_target) {
            if let Some(latest) = find_latest(&path, instances) {
                let target = path.to_path(&dot_minecraft);
                if latest != target {
                    if let Some(parent) = target.parent() {
                        _ = std::fs::create_dir_all(parent);
                    }
                    _ = crate::fs::fastcopy(&latest, &target, true, false);
                }
            }
        } else {
            log::warn!("Skipping file sync target because it is not a safe path: {}", file_target);
        }
    }

    for folder_target in sync_targets.folders.iter() {
        let Some(path) = SafePath::new(folder_target) else {
            log::warn!("Skipping folder sync target because it is not a safe path: {}", folder_target);
            continue;
        };

        let target_dir = path.to_path(&directories.synced_dir);
        let path = path.to_path(&dot_minecraft);

        if !path.exists() || std::fs::remove_dir(&path).is_ok() {
            _ = std::fs::create_dir_all(&target_dir);
            if let Some(parent) = path.parent() {
                _ = std::fs::create_dir_all(parent);
            }
            _ = linking::link_dir(&target_dir, &path);
        }
    }

    applied_sizing
}

/// When what's in a file last changed. When it was created says nothing: a copy that instance sync
/// or a duplicated instance just made can have an old server list in it, and mustn't replace the
/// newer ones of the other instances.
fn changed_at(metadata: &std::fs::Metadata) -> SystemTime {
    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH)
}

fn find_latest(filename: &SafePath, instances: &mut BackendStateInstances) -> Option<PathBuf> {
    let mut latest_time = SystemTime::UNIX_EPOCH;
    let mut latest_path = None;

    for instance in instances.instances.iter_mut() {
        if !instance.configuration.get().syncs(filename.as_str()) {
            continue;
        }

        let path = filename.to_path(&instance.dot_minecraft_path);

        if let Ok(metadata) = std::fs::metadata(&path) {
            let time = changed_at(&metadata);
            if latest_path.is_none() || time > latest_time {
                latest_time = time;
                latest_path = Some(path);
            }
        }
    }

    latest_path
}

fn create_combined_options_txt(
    fallback: &Path,
    current: &Path,
    instances: &mut BackendStateInstances,
) -> FxHashMap<String, String> {
    let mut values = read_options_txt(fallback);

    let mut paths = Vec::new();

    for instance in instances.instances.iter_mut() {
        if !instance.configuration.get().syncs("options.txt") {
            continue;
        }

        let mut path = instance.dot_minecraft_path.to_path_buf();
        path.push("options.txt");

        let time = std::fs::metadata(&path).map_or(SystemTime::UNIX_EPOCH, |metadata| changed_at(&metadata));
        paths.push((time, path));
    }

    paths.sort_by_key(|(time, _)| *time);

    for (_, path) in paths {
        let mut new_values = read_options_txt(&path);

        if path != current {
            new_values.remove("resourcePacks");
            new_values.remove("incompatibleResourcePacks");
        }

        for (key, value) in new_values {
            values.insert(key, value);
        }
    }

    values
}

const SIZING_KEYS: &[&str] = &[
    "guiScale",
    "chatScale",
    "chatWidth",
    "chatHeightFocused",
    "chatHeightUnfocused",
    "chatLineSpacing",
    "forceUnicodeFont",
];

/// The sizes that a preset gave an instance.
#[derive(Debug)]
pub struct AppliedSizing {
    preset: u8,
    values: FxHashMap<String, String>,
}

/// Sets the sizing keys in `values` from the chosen preset. Presets live in the synced
/// folder (keys like `2.guiScale`), so all computers share them, while each computer picks
/// its own preset. Sizes that the preset doesn't have yet are taken from `values`.
///
/// `values` can come from another computer, because sync brings its options.txt. So sizes that
/// differ from the preset say nothing about this computer, see [`save_sizing_changes`] for those.
fn apply_sizing_preset(
    preset: u8,
    directories: &LauncherDirectories,
    values: &mut FxHashMap<String, String>,
) -> AppliedSizing {
    let mut applied = FxHashMap::default();

    change_sizing_presets(directories, |presets| {
        for key in SIZING_KEYS {
            let preset_key = format!("{preset}.{key}");
            if !presets.contains_key(&preset_key)
                && let Some(current) = values.get(*key)
            {
                presets.insert(preset_key.clone(), current.clone());
            }
            if let Some(value) = presets.get(&preset_key) {
                values.insert(key.to_string(), value.clone());
                applied.insert(key.to_string(), value.clone());
            }
        }
    });

    AppliedSizing {
        preset,
        values: applied,
    }
}

/// Saves the sizes that were changed in game to the preset that the game started with. Call this
/// when the game closed, before a sync can replace its options.txt.
pub fn save_sizing_changes(applied: &AppliedSizing, directories: &LauncherDirectories, dot_minecraft: &Path) {
    let options = read_options_txt(&dot_minecraft.join("options.txt"));

    change_sizing_presets(directories, |presets| {
        for key in SIZING_KEYS {
            if let Some(value) = options.get(*key)
                && applied.values.get(*key) != Some(value)
            {
                presets.insert(format!("{}.{key}", applied.preset), value.clone());
            }
        }
    });
}

/// Only writes the presets if they changed. Otherwise every launch would look like a change to sync,
/// and could replace what another computer did change.
fn change_sizing_presets(directories: &LauncherDirectories, change: impl FnOnce(&mut FxHashMap<String, String>)) {
    let path = directories.synced_dir.join("sizing_presets.txt");
    let before = read_options_txt(&path);
    let mut presets = before.clone();
    change(&mut presets);
    if presets != before {
        _ = crate::fs::write_safe(&path, create_options_txt(presets).as_bytes());
    }
}

/// Turns off Minecraft's tutorial toasts ("Move with WASD", "Open your inventory", ...) for one instance
pub fn hide_starter_tips(dot_minecraft: &Path) {
    let target = dot_minecraft.join("options.txt");
    let mut values = read_options_txt(&target);
    if values.get("tutorialStep").map(String::as_str) == Some("none") {
        return;
    }
    values.insert("tutorialStep".to_string(), "none".to_string());
    _ = crate::fs::write_safe(&target, create_options_txt(values).as_bytes());
}

/// The options of an instance for another one, which doesn't have the same resource packs.
pub fn copy_options(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut values = read_options_txt(from);
    values.remove("resourcePacks");
    values.remove("incompatibleResourcePacks");
    if values.is_empty() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::fs::write_safe(to, create_options_txt(values).as_bytes())
}

fn create_options_txt(values: FxHashMap<String, String>) -> String {
    let mut options = String::new();

    for (key, value) in values {
        options.push_str(&key);
        options.push(':');
        options.push_str(&value);
        options.push('\n');
    }

    options
}

fn read_options_txt(path: &Path) -> FxHashMap<String, String> {
    let Ok(content) = std::fs::read_to_string(path) else {
        return FxHashMap::default();
    };

    let mut values = FxHashMap::default();
    for line in content.split('\n') {
        let line = line.trim_ascii();
        if let Some((key, value)) = line.split_once(':') {
            values.insert(key.to_string(), value.to_string());
        }
    }
    values
}

pub fn get_sync_state(
    sync_targets: &SyncTargets,
    instances: &mut BackendStateInstances,
    directories: &LauncherDirectories,
) -> std::io::Result<SyncState> {
    let mut all_instances = Vec::new();

    for instance in instances.instances.iter_mut() {
        let configuration = instance.configuration.get();
        if !configuration.disable_file_syncing {
            all_instances.push((
                Arc::<str>::from(instance.name.as_str()),
                instance.dot_minecraft_path.clone(),
                configuration.sync_off.clone(),
            ));
        }
    }

    let total = all_instances.len();
    let syncable = |target: &Arc<str>| -> Vec<(Arc<str>, Arc<Path>)> {
        all_instances
            .iter()
            .filter(|(_, _, off)| !off.contains(target))
            .map(|(name, path, _)| (name.clone(), path.clone()))
            .collect()
    };
    let mut entries = BTreeMap::default();

    // Those that are off here, but are or were on, maybe on another computer.
    let (custom_files, custom_folders): (Vec<_>, Vec<_>) = known_custom(directories)
        .into_iter()
        .filter(|(name, _)| !sync_targets.files.contains(name) && !sync_targets.folders.contains(name))
        .partition(|(_, is_file)| *is_file);

    let enabled_iter = sync_targets.files.iter().map(|f| (f, true));
    let disabled_iter = custom_files.iter().map(|(f, _)| (f, false));

    for (file_target, enabled) in enabled_iter.chain(disabled_iter) {
        let syncable_instances = syncable(file_target);
        if let Some(safe_file_target) = SafePath::new(file_target) {
            let mut cannot_sync_instances = Vec::new();

            for (instance_name, dot_minecraft) in &syncable_instances {
                let target = safe_file_target.to_path(dot_minecraft);
                if target.is_dir() {
                    cannot_sync_instances.push(instance_name.clone());
                }
            }
            cannot_sync_instances.sort_by_key(|name| name.to_ascii_lowercase());
            let cannot_sync_count = cannot_sync_instances.len();

            entries.insert(
                file_target.clone(),
                SyncTargetState {
                    enabled,
                    is_file: true,
                    sync_count: syncable_instances.len().saturating_sub(cannot_sync_count),
                    cannot_sync_count,
                    cannot_sync_instances,
                },
            );
        } else {
            entries.insert(
                file_target.clone(),
                SyncTargetState {
                    enabled,
                    is_file: true,
                    sync_count: 0,
                    cannot_sync_count: total,
                    cannot_sync_instances: syncable_instances.iter().map(|(name, _)| name.clone()).collect(),
                },
            );
        }
    }

    let mut disabled: Vec<_> = custom_folders.into_iter().map(|(name, _)| name).collect();
    for default_folder in DEFAULT_FOLDERS.iter() {
        if !sync_targets.folders.contains(default_folder) {
            disabled.push(default_folder.clone());
        }
    }

    let enabled_iter = sync_targets.folders.iter().map(|f| (f, true));
    let disabled_iter = disabled.iter().map(|f| (f, false));

    for (folder_target, enabled) in enabled_iter.chain(disabled_iter) {
        let syncable_instances = syncable(folder_target);
        let Some(safe_path) = SafePath::new(folder_target) else {
            entries.insert(
                folder_target.clone(),
                SyncTargetState {
                    enabled,
                    is_file: false,
                    sync_count: 0,
                    cannot_sync_count: total,
                    cannot_sync_instances: syncable_instances.iter().map(|(name, _)| name.clone()).collect(),
                },
            );
            continue;
        };

        let target_dir = safe_path.to_path(&directories.synced_dir);

        let mut sync_count = 0;
        let mut cannot_sync_instances = Vec::new();

        for (instance_name, dot_minecraft) in &syncable_instances {
            let path = safe_path.to_path(dot_minecraft);

            if linking::is_targeting(&target_dir, &path) {
                sync_count += 1;
            } else if path.exists() && !is_empty_dir(&path) {
                cannot_sync_instances.push(instance_name.clone());
            }
        }
        cannot_sync_instances.sort_by_key(|name| name.to_ascii_lowercase());
        let cannot_sync_count = cannot_sync_instances.len();

        entries.insert(
            folder_target.clone(),
            SyncTargetState {
                enabled,
                is_file: false,
                sync_count,
                cannot_sync_count,
                cannot_sync_instances,
            },
        );
    }

    Ok(SyncState {
        sync_folder: directories.synced_dir.clone(),
        targets: entries,
        total_count: total,
        sizing_preset: 0,
        skins: Default::default(),
        skins_met: Default::default(),
        has_cloud_folder: false,
        last_sync: None,
    })
}

fn is_empty_dir(path: &Path) -> bool {
    // Check that this is a real directory
    if !path.symlink_metadata().map(|m| m.is_dir()).unwrap_or(false) {
        return false;
    }

    let Ok(mut read_dir) = path.read_dir() else {
        return false;
    };
    read_dir.next().is_none()
}

const DEFAULT_FILES: &[&str] = &["options.txt", "servers.dat", "command_history.txt", "hotbar.nbt"];

static DEFAULT_FOLDERS: Lazy<Vec<Arc<str>>> = Lazy::new(|| {
    [
        "saves",
        "config",
        "screenshots",
        "resourcepacks",
        "downloads",
        "shaderpacks",
        "flashback",
        "Distant_Horizons_server_data",
        ".voxy",
        "xaero",
        "journeymap",
        ".bobby",
        "schematics",
    ]
    .into_iter()
    .map(Arc::from)
    .collect()
});

/// The user typed in the name of a custom file or folder. Each has its own small file in the synced
/// folder, so the other computers of the user show it too. Whether it's on is up to each computer.
pub fn is_custom(name: &str, is_file: bool) -> bool {
    if is_file {
        !DEFAULT_FILES.contains(&name)
    } else {
        !DEFAULT_FOLDERS.iter().any(|folder| &**folder == name)
    }
}

const FILE: &str = ".file";
const FOLDER: &str = ".folder";

fn custom_path(name: &str, is_file: bool, directories: &LauncherDirectories) -> PathBuf {
    let kind = if is_file { FILE } else { FOLDER };
    directories
        .own_synced_dir
        .join("custom")
        .join(format!("{}{kind}", urlencoding::encode(name)))
}

/// Every custom file and folder, and whether it's a file.
fn known_custom(directories: &LauncherDirectories) -> Vec<(Arc<str>, bool)> {
    let entries = std::fs::read_dir(directories.own_synced_dir.join("custom"))
        .into_iter()
        .flatten()
        .flatten();
    entries
        .filter_map(|entry| {
            let entry = entry.file_name().into_string().ok()?;
            let (name, is_file) = entry
                .strip_suffix(FILE)
                .map(|name| (name, true))
                .or_else(|| Some((entry.strip_suffix(FOLDER)?, false)))?;
            let name = urlencoding::decode(name).ok()?;
            (SafePath::new(&name).is_some() && is_custom(&name, is_file)).then(|| (Arc::from(&*name), is_file))
        })
        .collect()
}

/// Makes sure that the custom ones that are on here are known.
pub fn remember_custom(sync_targets: &SyncTargets, directories: &LauncherDirectories) {
    let files = sync_targets.files.iter().map(|name| (name, true));
    for (name, is_file) in files.chain(sync_targets.folders.iter().map(|name| (name, false))) {
        let path = custom_path(name, is_file, directories);
        if !is_custom(name, is_file) || path.exists() {
            continue;
        }
        // Always the same time, so it's the same file on every computer.
        let written = std::fs::create_dir_all(directories.own_synced_dir.join("custom"))
            .and_then(|()| std::fs::write(&path, "on"))
            .and_then(|()| {
                std::fs::File::options()
                    .write(true)
                    .open(&path)?
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            });
        if let Err(err) = written {
            log::error!("Can't remember the custom sync {name:?}: {err}");
        }
    }
}

pub fn forget_custom(name: &str, is_file: bool, directories: &LauncherDirectories) {
    if let Err(err) = std::fs::remove_file(custom_path(name, is_file, directories))
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::error!("Can't forget the custom sync {name:?}: {err}");
    }
}

pub fn enable_all(
    name: &str,
    is_file: bool,
    instances: &mut BackendStateInstances,
    directories: &LauncherDirectories,
) -> std::io::Result<bool> {
    if is_file {
        return Ok(true);
    }

    let Some(safe_path) = SafePath::new(name) else {
        log::warn!("Skipping folder sync because it is not a safe path: {}", name);
        return Ok(false);
    };

    let mut paths = Vec::new();
    for instance in instances.instances.iter_mut() {
        if instance.configuration.get().syncs(name) {
            paths.push(safe_path.to_path(&instance.dot_minecraft_path));
        }
    }

    let target_dir = safe_path.to_path(&directories.synced_dir);

    // Exclude links that already point to target_dir
    paths.retain(|path| !linking::is_targeting(&target_dir, &path));

    for path in &paths {
        if path.exists() && std::fs::remove_dir(&path).is_err() {
            return Ok(false);
        }
    }

    std::fs::create_dir_all(&target_dir)?;
    for path in &paths {
        if let Some(parent) = path.parent() {
            _ = std::fs::create_dir_all(parent);
        }
        linking::link_dir(&target_dir, path)?;
    }

    Ok(true)
}

pub fn disable_all(name: &str, is_file: bool, directories: &LauncherDirectories) -> std::io::Result<()> {
    if is_file {
        return Ok(());
    }

    let Some(safe_path) = SafePath::new(name) else {
        log::warn!("Skipping folder sync because it is not a safe path: {}", name);
        return Ok(());
    };

    let mut paths = Vec::new();
    let read_dir = std::fs::read_dir(&directories.instances_dir)?;
    for entry in read_dir {
        paths.push(safe_path.to_path(&entry?.path().join(".minecraft")));
    }

    let target_dir = safe_path.to_path(&directories.synced_dir);

    for path in &paths {
        linking::unlink_dir_if_targeting(&target_dir, path)?;
    }

    Ok(())
}

#[cfg(unix)]
mod linking {
    use std::path::Path;

    pub fn link_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(original, link)
    }

    pub fn is_targeting(original: &Path, link: &Path) -> bool {
        let Ok(target) = std::fs::read_link(link) else {
            return false;
        };

        target == original
    }

    pub fn unlink_dir_if_targeting(original: &Path, link: &Path) -> std::io::Result<()> {
        let Ok(target) = std::fs::read_link(link) else {
            return Ok(());
        };

        if target == original {
            std::fs::remove_file(link)?;
        }

        Ok(())
    }
}

#[cfg(windows)]
mod linking {
    use std::path::Path;

    pub fn link_dir(original: &Path, link: &Path) -> std::io::Result<()> {
        junction::create(original, link)
    }

    pub fn is_targeting(original: &Path, link: &Path) -> bool {
        let Ok(target) = junction::get_target(link) else {
            return false;
        };

        target == original
    }

    pub fn unlink_dir_if_targeting(original: &Path, link: &Path) -> std::io::Result<()> {
        let Ok(target) = junction::get_target(link) else {
            return Ok(());
        };

        if target == original {
            junction::delete(link)?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_copy_of_an_old_file_is_old() {
        let file = std::env::temp_dir().join(format!("pandora-changed-at-{}", std::process::id()));
        std::fs::write(&file, "servers").unwrap();
        let last_year = SystemTime::now() - Duration::from_secs(365 * 24 * 60 * 60);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(last_year).unwrap();
        assert_eq!(changed_at(&std::fs::metadata(&file).unwrap()), last_year);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn each_computer_keeps_its_own_sizing_preset() {
        let root = std::env::temp_dir().join(format!("pandora-sizing-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&root);
        let directories = LauncherDirectories::new(root.clone().into());
        let dot_minecraft = directories.instances_dir.join("One/.minecraft");
        std::fs::create_dir_all(&dot_minecraft).unwrap();
        std::fs::create_dir_all(&directories.synced_dir).unwrap();
        let (options, presets) = (dot_minecraft.join("options.txt"), directories.synced_dir.join("sizing_presets.txt"));
        std::fs::write(&presets, "1.guiScale:4\n2.guiScale:2\n").unwrap();

        let mut instances = BackendStateInstances {
            instances: Default::default(),
            instances_generation: 0,
        };
        let targets = SyncTargets {
            files: [Arc::from("options.txt")].into(),
            folders: Default::default(),
        };
        let mut launch = |preset| {
            // There are no instances loaded here, so the options come from the fallback.
            std::fs::copy(&options, directories.synced_dir.join("fallback_options.txt")).unwrap();
            let applied =
                apply_to_instance(&targets, preset, &directories, dot_minecraft.clone().into(), &mut instances);
            (applied.unwrap(), read_options_txt(&options)["guiScale"].clone())
        };
        let preset = |key: &str| read_options_txt(&presets)[key].clone();

        // The options.txt from the PC arrives on the Mac again and again.
        for _ in 0..2 {
            std::fs::write(&options, "guiScale:4\nfov:0.5\n").unwrap();
            let (applied, scale) = launch(2);
            assert_eq!(scale, "2");
            save_sizing_changes(&applied, &directories, &dot_minecraft);
            assert_eq!((preset("1.guiScale"), preset("2.guiScale")), ("4".into(), "2".into()));
        }

        // A change in game goes to the preset that the game started with, and only to that one.
        let (applied, _) = launch(2);
        std::fs::write(&options, "guiScale:3\nfov:0.5\n").unwrap();
        save_sizing_changes(&applied, &directories, &dot_minecraft);
        assert_eq!((preset("1.guiScale"), preset("2.guiScale")), ("4".into(), "3".into()));
        assert_eq!(launch(1).1, "4");
        assert_eq!(launch(2).1, "3");

        // Without a change, the file isn't written again.
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::File::options().write(true).open(&presets).unwrap().set_modified(old).unwrap();
        let (applied, _) = launch(2);
        save_sizing_changes(&applied, &directories, &dot_minecraft);
        assert_eq!(changed_at(&std::fs::metadata(&presets).unwrap()), old);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn turning_a_sync_off_removes_the_link_and_keeps_the_files() {
        let root = std::env::temp_dir().join(format!("pandora-sync-off-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&root);
        let directories = LauncherDirectories::new(root.clone().into());
        let dot_minecraft = directories.instances_dir.join("One/.minecraft");
        let mut instances = BackendStateInstances {
            instances: Default::default(),
            instances_generation: 0,
        };
        let mut apply = |folders: &[&str]| {
            let targets = SyncTargets {
                files: Default::default(),
                folders: folders.iter().map(|folder| Arc::from(*folder)).collect(),
            };
            _ = apply_to_instance(&targets, 0, &directories, dot_minecraft.clone().into(), &mut instances);
        };
        apply(&["saves", "config"]);
        std::fs::create_dir_all(dot_minecraft.join("saves/World")).unwrap();
        std::fs::write(dot_minecraft.join("saves/World/level.dat"), "world").unwrap();

        apply(&["config"]);
        assert!(!dot_minecraft.join("saves").exists());
        assert!(dot_minecraft.join("config").is_symlink());
        assert_eq!(
            std::fs::read_to_string(directories.synced_dir.join("saves/World/level.dat")).unwrap(),
            "world"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
