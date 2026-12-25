//! Keeps the mod groups of an instance in `mod_groups.json` in the instance folder.

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{instance::InstanceID, message::MessageToFrontend};
use schema::mod_groups::{ModGroup, mod_key, move_mods};

use crate::BackendState;

const FILE: &str = "mod_groups.json";

fn file(backend: &BackendState, id: InstanceID) -> Option<PathBuf> {
    Some(backend.instance_state.write().instances.get_mut(id)?.root_path.join(FILE))
}

fn load(file: &Path) -> Vec<ModGroup> {
    crate::fs::read_json(file).unwrap_or_default()
}

/// Tells the frontend which groups there are.
pub fn send(backend: &BackendState, id: InstanceID) {
    if let Some(file) = file(backend, id) {
        backend.send.send(MessageToFrontend::ModGroupsChanged {
            id,
            groups: load(&file),
        });
    }
}

pub fn set(backend: &BackendState, id: InstanceID, groups: &[ModGroup]) {
    let Some(file) = file(backend, id) else {
        return;
    };
    let result = serde_json::to_vec(groups)
        .map_err(io::Error::other)
        .and_then(|json| crate::fs::write_safe(&file, &json));
    if let Err(err) = result {
        backend.send.send_error(format!("Unable to save the mod groups: {err}"));
    }
}

/// Puts the mods that came out of a modpack in a group with the name of the modpack.
pub fn add_unzipped(backend: &Arc<BackendState>, id: InstanceID, modpack: &str, mods: Vec<PathBuf>) {
    let mods: BTreeSet<String> = mods
        .into_iter()
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let summary = backend.mod_metadata_manager.get_path(&path);
            Some(mod_key(summary.id.as_deref(), path.file_name()?.to_str()?))
        })
        .collect();
    if let Some(file) = file(backend, id)
        && !mods.is_empty()
    {
        let mut groups = load(&file);
        move_mods(&mut groups, mods, Some(modpack));
        set(backend, id, &groups);
        send(backend, id);
    }
}
