//! Keeps more than one version of a mod in an instance, of which this computer uses one.
//!
//! All versions are files in the mods folder, and the ones that aren't used are turned off. That's
//! enough to know the version in use, except for a mod that is off: then it's in the instance's
//! settings (`mod_versions`). Neither goes to other computers, see [`crate::instance_sync`].

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    instance::{ContentFolder, ContentSummary, InstanceContentID, InstanceContentSummary},
    safe_path::SafePath,
};

use crate::{BackendState, fs::FolderChanges, instance::Instance};

type Chosen = BTreeMap<Arc<str>, Arc<str>>;

/// Finds the mods that are there in more than one version, and which version of them is used.
pub fn find_versions(mods: &mut [InstanceContentSummary], chosen: &Chosen) {
    for summary in mods.iter_mut() {
        summary.version_count = 1;
        summary.other_version = false;
    }
    for index in 0..mods.len() {
        let versions: Vec<usize> = (index..mods.len())
            .filter(|other| *other == index || mods[index].is_same_mod(&mods[*other]))
            .collect();
        // Those of an earlier mod are done already.
        if versions.len() < 2 || mods[index].version_count > 1 {
            continue;
        }
        let used = used_version(versions.iter().map(|index| &mods[*index]), chosen).map(|used| used.filename.clone());
        for index in &versions {
            mods[*index].version_count = versions.len();
            mods[*index].other_version = used.as_ref() != Some(&mods[*index].filename);
        }
    }
}

/// The version that is on, or else the one that was chosen, or else the newest.
fn used_version<'a>(
    versions: impl Iterator<Item = &'a InstanceContentSummary>,
    chosen: &Chosen,
) -> Option<&'a InstanceContentSummary> {
    versions.max_by(|a, b| {
        let is_chosen = |summary: &InstanceContentSummary| {
            summary.content_summary.id.as_ref().and_then(|id| chosen.get(id)).map(|file| &**file)
                == Some(summary.filename_when_on())
        };
        (a.enabled.cmp(&b.enabled))
            .then_with(|| is_chosen(a).cmp(&is_chosen(b)))
            .then_with(|| compare_versions(a, b))
    })
}

fn compare_versions(a: &InstanceContentSummary, b: &InstanceContentSummary) -> std::cmp::Ordering {
    lexical_sort::natural_lexical_cmp(&a.content_summary.version_str, &b.content_summary.version_str)
        .then_with(|| a.modified_unix_ms.cmp(&b.modified_unix_ms))
        .then_with(|| a.filename.cmp(&b.filename))
}

fn choose(instance: &mut Instance, summary: &InstanceContentSummary) {
    choose_file(instance, &summary.content_summary, summary.filename_when_on());
}

fn choose_file(instance: &mut Instance, summary: &ContentSummary, file: &str) {
    let Some(id) = summary.id.clone() else {
        return;
    };
    let file: Arc<str> = file.into();
    if instance.configuration.get().mod_versions.get(&id) != Some(&file) {
        instance.configuration.modify(|config| _ = config.mod_versions.insert(id, file));
    }
}

/// Turns files on or off, and keeps all other versions of those that are mods off.
pub fn set_enabled(backend: &Arc<BackendState>, instance: &mut Instance, ids: &[InstanceContentID], enabled: bool) {
    let mut switches = Vec::new();
    for id in ids {
        // A mod is turned on in the version that is used, also when all of its versions are given.
        let Some(summary) = instance.try_get_content(*id).map(|(summary, _)| summary.clone()) else {
            continue;
        };
        if summary.other_version {
            continue;
        }
        if summary.version_count > 1 {
            choose(instance, &summary);
            switches.extend(other_versions(instance, &summary).map(|other| (other, false)));
        }
        switches.push((summary, enabled));
    }
    switch(backend, instance, switches);
}

/// Uses this version of a mod from now on. If the mod is off, it stays off.
pub fn use_version(backend: &Arc<BackendState>, instance: &mut Instance, id: InstanceContentID) {
    let Some(summary) = instance.try_get_content(id).map(|(summary, _)| summary.clone()) else {
        return;
    };
    if !summary.other_version {
        return;
    }
    let mut switches: Vec<_> = other_versions(instance, &summary).map(|other| (other, false)).collect();
    let is_on = switches.iter().any(|(other, _)| other.enabled);
    choose(instance, &summary);
    switches.push((summary, is_on));
    switch(backend, instance, switches);
    if !is_on {
        // No file changed.
        instance.mark_content_dirty(backend, ContentFolder::Mods, FolderChanges::all_dirty(), true);
    }
}

fn other_versions(
    instance: &Instance,
    summary: &InstanceContentSummary,
) -> impl Iterator<Item = InstanceContentSummary> + use<> {
    let mods = instance.content_state[ContentFolder::Mods].summaries.clone();
    let others: Vec<_> = mods
        .iter()
        .flat_map(|mods| mods.iter())
        .filter(|other| other.id != summary.id && other.is_same_mod(summary))
        .cloned()
        .collect();
    others.into_iter()
}

/// Renames files so that they are on or off. What is turned off goes first, so there are never two
/// versions of a mod on.
fn switch(backend: &Arc<BackendState>, instance: &mut Instance, mut switches: Vec<(InstanceContentSummary, bool)>) {
    switches.sort_by_key(|(_, enabled)| *enabled);
    let directories = instance.get_active_content_directories();
    let mut changes = FolderChanges::no_changes();
    for (summary, enabled) in switches {
        if summary.enabled == enabled {
            continue;
        }
        let new_path = summary.relative_path.with_toggled_extension("disabled");
        let folder = &directories.content_folders[summary.content_folder];
        let (from, to) = (summary.relative_path.to_path(folder), new_path.to_path(folder));
        // It would be replaced.
        if to.exists() && !is_same_file(&from, &to) {
            backend.send.send_error(format!(
                "Unable to turn {} {}, because there already is a file called {}",
                summary.filename_when_on(),
                if enabled { "on" } else { "off" },
                new_path.as_str(),
            ));
            continue;
        }
        if let Err(err) = std::fs::rename(&from, &to) {
            log::error!("Unable to rename {from:?} to {to:?}: {err}");
            continue;
        }
        if summary.content_folder == ContentFolder::Mods {
            changes.dirty_path(summary.relative_path);
            changes.dirty_path(new_path);
        }
    }
    if instance.frozen_mods_folder {
        // The folder with the original mods isn't watched.
        instance.mark_content_dirty(backend, ContentFolder::Mods, changes, false);
    }
}

fn is_same_file(a: &Path, b: &Path) -> bool {
    match (crate::fs::get_sha1_hash(a), crate::fs::get_sha1_hash(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Where to install a mod that doesn't replace another file. Some mods have the same file name in all
/// versions, and then the version that is there already would be lost.
pub fn free_path(path: &SafePath, folder: &Path, hash: [u8; 20]) -> SafePath {
    let is_off = path.extension() == Some("disabled");
    let on = if is_off {
        path.with_stripped_extension("disabled").unwrap_or_else(|| path.clone())
    } else {
        path.clone()
    };
    let is_free = |on: &SafePath| {
        [on.clone(), on.with_added_extension("disabled")]
            .into_iter()
            .map(|path| path.to_path(folder))
            .all(|path| !path.exists() || crate::fs::check_sha1_hash(&path, hash).unwrap_or(false))
    };
    let name = on.file_name().unwrap_or_default();
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, "jar"));
    let free = std::iter::once(Some(on.clone()))
        .chain((1..100).map(|number| on.with_file_name(&format!("{stem} ({number}).{extension}"))))
        .flatten()
        .find(is_free)
        .unwrap_or(on);
    if is_off {
        free.with_added_extension("disabled")
    } else {
        free
    }
}

/// Call this after a mod was installed as `path`, with the `mods` from before. If it's on, all other
/// versions of it are turned off. If it's off, the version that was used until now still is, unless
/// this one `replaced` it.
pub fn installed(
    instance: &mut Instance,
    mods: &[InstanceContentSummary],
    summary: &ContentSummary,
    folder: &Path,
    path: &SafePath,
    replaced: Option<&SafePath>,
) {
    let is_off = path.extension() == Some("disabled");
    let twin = path.with_toggled_extension("disabled").to_path(folder);
    if twin.exists() && is_same_file(&twin, &path.to_path(folder)) {
        _ = std::fs::remove_file(twin);
    }
    let versions: Vec<_> = mods
        .iter()
        .filter(|other| other.content_summary.is_same_mod(summary) && other.relative_path != *path)
        .collect();
    let Some(used) = versions.iter().find(|other| !other.other_version) else {
        return;
    };
    if is_off {
        if replaced != Some(&used.relative_path) {
            choose(instance, used);
        } else if let Some(file) = path.file_name() {
            choose_file(instance, summary, file.trim_end_matches(".disabled"));
        }
        return;
    }
    for other in versions.iter().filter(|other| other.enabled) {
        let on: PathBuf = other.relative_path.to_path(folder);
        let off = other.relative_path.with_added_extension("disabled").to_path(folder);
        // The replaced version of an update is gone already.
        if on.exists()
            && !off.exists()
            && let Err(err) = std::fs::rename(&on, &off)
        {
            log::error!("Unable to turn off {on:?}: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge::instance::{ContentType, ContentUpdateContext, ContentUpdateStatus, UNKNOWN_CONTENT_SUMMARY};
    use schema::{content::ContentSource, loader::Loader};
    use sha1::{Digest, Sha1};

    use super::*;

    fn summary(id: &str, version: &str, filename: &str) -> InstanceContentSummary {
        InstanceContentSummary {
            content_summary: Arc::new(ContentSummary {
                id: Some(id.into()),
                version_str: version.into(),
                extra: ContentType::Fabric,
                ..(**UNKNOWN_CONTENT_SUMMARY).clone()
            }),
            id: InstanceContentID::dangling(),
            filename: filename.into(),
            lowercase_search_keys: Arc::new([]),
            filename_hash: 0,
            modified_unix_ms: 0,
            content_folder: ContentFolder::Mods,
            relative_path: SafePath::new(filename).unwrap(),
            can_toggle: true,
            enabled: !filename.ends_with(".disabled"),
            content_source: ContentSource::Manual,
            linked: false,
            update: ContentUpdateContext::new(ContentUpdateStatus::Unknown, Loader::Fabric, ""),
            disabled_children: Default::default(),
            version_count: 0,
            other_version: false,
        }
    }

    fn used(mods: &mut [InstanceContentSummary], chosen: &Chosen) -> Vec<String> {
        find_versions(mods, chosen);
        mods.iter()
            .filter(|summary| !summary.other_version)
            .map(|summary| summary.filename_when_on().to_string())
            .collect()
    }

    #[test]
    fn one_version_of_every_mod_is_used() {
        let mut mods = [
            summary("voxy", "0.2.9", "voxy-9.jar.disabled"),
            summary("sodium", "0.9.4", "sodium.jar"),
            summary("voxy", "0.2.21", "voxy-21.jar.disabled"),
            summary("voxy", "0.2.20", "voxy-20.jar.disabled"),
        ];
        // The newest, if none was chosen yet or the chosen one is gone.
        assert_eq!(used(&mut mods, &Chosen::new()), ["sodium.jar", "voxy-21.jar"]);
        let gone = Chosen::from([("voxy".into(), "voxy-1.jar".into())]);
        assert_eq!(used(&mut mods, &gone), ["sodium.jar", "voxy-21.jar"]);
        assert_eq!(mods.each_ref().map(|summary| summary.version_count), [3, 1, 3, 3]);

        let chosen = Chosen::from([("voxy".into(), "voxy-20.jar".into())]);
        assert_eq!(used(&mut mods, &chosen), ["sodium.jar", "voxy-20.jar"]);

        // The one that is on is what the game loads, whatever was chosen before.
        mods[0] = summary("voxy", "0.2.9", "voxy-9.jar");
        assert_eq!(used(&mut mods, &chosen), ["voxy-9.jar", "sodium.jar"]);
    }

    #[test]
    fn a_version_with_the_same_file_name_gets_another_one() {
        let folder = std::env::temp_dir().join(format!("pandora-mod-versions-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("mod.jar.disabled"), "old").unwrap();
        let free = |path: &str, content: &str| {
            free_path(&SafePath::new(path).unwrap(), &folder, Sha1::digest(content).into())
                .as_str()
                .to_string()
        };
        assert_eq!(free("mod.jar", "new"), "mod (1).jar");
        assert_eq!(free("mod.jar.disabled", "new"), "mod (1).jar.disabled");
        // The same file again.
        assert_eq!(free("mod.jar", "old"), "mod.jar");
        assert_eq!(free("other.jar", "new"), "other.jar");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
