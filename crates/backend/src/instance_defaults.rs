//! The instance that new ones take their settings from, and turning one sync off for one instance.

use std::{io, path::Path, sync::Arc};

use bridge::{instance::InstanceID, safe_path::SafePath};
use schema::{backend_config::SyncTargets, instance::InstanceConfiguration};

use crate::{BackendState, BackendStateInstances, mod_search::is_in_use, syncing};

/// Makes `id` the instance that new ones take their settings from, or no instance.
pub fn set_default(backend: &BackendState, id: InstanceID, value: bool) {
    for instance in backend.instance_state.write().instances.iter_mut() {
        let value = value && instance.id == id;
        if instance.configuration.get().default_for_new != value {
            instance.configuration.modify(|configuration| configuration.default_for_new = value);
            backend.send.send(instance.create_modify_message());
        }
    }
}

/// Gives a new instance the settings and the game options of the default one.
pub fn start_from_default(instances: &mut BackendStateInstances, new: &mut InstanceConfiguration, folder: &Path) {
    let Some(default) = instances
        .instances
        .iter_mut()
        .find_map(|instance| instance.configuration.get().default_for_new.then_some(instance))
    else {
        return;
    };
    copy_settings(default.configuration.get(), new);

    let options = folder.join(".minecraft").join("options.txt");
    if !options.exists() {
        _ = syncing::copy_options(&default.dot_minecraft_path.join("options.txt"), &options);
    }
}

/// Everything except what makes the default instance itself: version, loader, icon and group.
fn copy_settings(from: &InstanceConfiguration, to: &mut InstanceConfiguration) {
    let from = from.clone();
    to.update_channel = from.update_channel;
    to.preferred_account = from.preferred_account;
    to.memory = from.memory;
    to.wrapper_command = from.wrapper_command;
    to.jvm_flags = from.jvm_flags;
    to.jvm_binary = from.jvm_binary;
    to.linux_wrapper = from.linux_wrapper;
    to.system_libraries = from.system_libraries;
    to.disable_file_syncing = from.disable_file_syncing;
    to.sync_off = from.sync_off;
    to.hide_starter_tips = from.hide_starter_tips;
    to.sandbox = from.sandbox;
}

/// A copy of the default instance isn't a second default.
pub fn clear_in_copy(folder: &Path) {
    let path = folder.join("info_v1.json");
    if let Ok(mut configuration) = crate::fs::read_json::<InstanceConfiguration>(&path)
        && configuration.default_for_new
    {
        configuration.default_for_new = false;
        if let Ok(bytes) = serde_json::to_vec(&configuration) {
            _ = crate::fs::write_safe(&path, &bytes);
        }
    }
}

/// `targets` without the ones that are off for this instance.
pub fn without(targets: &SyncTargets, configuration: &InstanceConfiguration) -> SyncTargets {
    let mut targets = targets.clone();
    targets.files.retain(|target| configuration.syncs(target));
    targets.folders.retain(|target| configuration.syncs(target));
    targets
}

/// Turns the sync of one file or folder on or off for one instance.
pub fn set_sync(backend: &BackendState, id: InstanceID, target: Arc<str>, on: bool) {
    let is_folder = backend.config.lock().get().sync_targets.folders.contains(&target);
    {
        let mut instance_state = backend.instance_state.write();
        let Some(instance) = instance_state.instances.get_mut(id) else {
            return;
        };
        if is_in_use(instance) {
            backend.send.send_error("Close the game before you change what this instance syncs");
            return;
        }
        // A link can only take the place of an empty folder.
        if on && is_folder && has_own_files(&instance.dot_minecraft_path, &target).unwrap_or(true) {
            backend.send.send_error(format!(
                "This instance has its own files in \"{target}\". Move them away first, then turn the sync on"
            ));
            return;
        }
        instance.configuration.modify(|configuration| {
            if on {
                configuration.sync_off.remove(&target);
            } else {
                configuration.sync_off.insert(target);
            }
        });
        backend.send.send(instance.create_modify_message());
    }
    backend.apply_syncing_to_instance(id);
}

fn has_own_files(dot_minecraft: &Path, target: &str) -> io::Result<bool> {
    let Some(target) = SafePath::new(target) else {
        return Ok(true);
    };
    match target.to_path(dot_minecraft).read_dir() {
        Ok(mut files) => Ok(files.next().is_some()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use schema::{
        backend_config::SyncTargets,
        instance::{InstanceConfiguration, InstanceMemoryConfiguration},
        loader::Loader,
    };

    use super::{clear_in_copy, copy_settings, has_own_files, without};

    fn configuration(version: &str) -> InstanceConfiguration {
        InstanceConfiguration::new(version.into(), Loader::Fabric)
    }

    #[test]
    fn a_new_instance_gets_the_settings_but_stays_itself() {
        let mut default = configuration("1.20.1");
        default.default_for_new = true;
        default.memory = Some(InstanceMemoryConfiguration {
            enabled: true,
            min: 512,
            max: 6000,
        });
        default.sync_off.insert("saves".into());
        default.group = Some("Friends".into());

        let mut new = configuration("1.21.11");
        copy_settings(&default, &mut new);
        assert_eq!(new.memory.unwrap().max, 6000);
        assert!(!new.syncs("saves") && new.syncs("config"));
        assert_eq!(new.minecraft_version, "1.21.11");
        assert!(!new.default_for_new && new.group.is_none());
    }

    #[test]
    fn one_sync_is_off_for_one_instance() {
        let targets = SyncTargets {
            files: ["options.txt".into()].into(),
            folders: ["saves".into(), "config".into()].into(),
        };
        let mut instance = configuration("1.21.11");
        instance.sync_off.insert("saves".into());
        let left = without(&targets, &instance);
        assert_eq!((left.files.len(), left.folders.len()), (1, 1));
        assert!(!left.folders.contains("saves"));

        instance.disable_file_syncing = true;
        assert!(without(&targets, &instance).folders.is_empty());

        // An older Pandora wrote neither of the new settings.
        let old: InstanceConfiguration =
            serde_json::from_str(r#"{"minecraft_version":"1.21.11","loader":"fabric"}"#).unwrap();
        assert!(old.syncs("saves") && !old.default_for_new);
    }

    #[test]
    fn looks_at_the_files_on_disk() {
        let dir = std::env::temp_dir().join(format!("pandora-defaults-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("saves/World")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        assert!(has_own_files(&dir, "saves").unwrap());
        assert!(!has_own_files(&dir, "config").unwrap());
        assert!(!has_own_files(&dir, "xaero").unwrap());

        let mut copy = configuration("1.21.11");
        copy.default_for_new = true;
        std::fs::write(dir.join("info_v1.json"), serde_json::to_vec(&copy).unwrap()).unwrap();
        clear_in_copy(&dir);
        let copy: InstanceConfiguration = crate::fs::read_json(&dir.join("info_v1.json")).unwrap();
        assert!(!copy.default_for_new);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
