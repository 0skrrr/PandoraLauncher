//! Which mods of an instance are on, on this computer.
//!
//! Instance sync brings the same mod files to all computers, but every computer turns them on and
//! off for itself, and picks the version it uses if there are more. A new file comes in as it is on
//! the computer it's from, and this then decides whether it's on here:
//!
//! - A new version that replaced the one in use here is on.
//! - Another version of a mod that this computer has, or had turned off, is off.
//! - A mod that is new here stays as it came, but only one version of it is on.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::{Deserialize, Serialize};

use crate::cloud_sync::{FileStamp, MODS, path_when_on};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Switch {
    /// Without one it's not a mod, or one that can't be read.
    id: Option<String>,
    stamp: FileStamp,
    on: bool,
    /// Whether the file is there, or is only remembered.
    #[serde(skip)]
    is_here: bool,
}

/// The files in the mods folder, by the name they have while they're on. Those that are gone since
/// are still here if the mod was off, in case it comes back.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Switches(BTreeMap<String, Switch>);

fn read_folder(folder: &Path, known: &BTreeMap<String, Switch>) -> BTreeMap<String, Switch> {
    let mut mods = BTreeMap::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let (Ok(file), Ok(metadata)) = (entry.file_name().into_string(), entry.metadata()) else {
            continue;
        };
        let path = format!("{MODS}{file}");
        let name = path_when_on(&path).map_or(&*file, |path| &path[MODS.len()..]);
        if !metadata.is_file() || !name.ends_with(".jar") {
            continue;
        }
        let stamp = FileStamp::of(&metadata);
        let on = name == file;
        // If it's there twice, it's on.
        if !on && mods.contains_key(name) {
            continue;
        }
        let id = match known.get(name) {
            Some(known) if known.stamp.same_as(&stamp) => known.id.clone(),
            _ => crate::mod_search::read_mod_id(&entry.path()),
        };
        mods.insert(
            name.to_string(),
            Switch {
                id,
                stamp,
                on,
                is_here: true,
            },
        );
    }
    mods
}

fn set_on(folder: &Path, name: &str, switch: &mut Switch, on: bool) {
    if switch.on == on {
        return;
    }
    let (path_on, path_off) = (folder.join(name), folder.join(format!("{name}.disabled")));
    let (from, to) = if on { (path_off, path_on) } else { (path_on, path_off) };
    if to.exists() {
        return;
    }
    match std::fs::rename(&from, &to) {
        Ok(()) => switch.on = on,
        Err(err) => log::error!("Unable to rename {from:?} to {to:?}: {err}"),
    }
}

impl Switches {
    /// Call this before a sync of the instance in `folder`.
    pub fn read(&mut self, folder: &Path) {
        let mods = read_folder(&folder.join(MODS), &self.0);
        let ids: BTreeSet<_> = mods.values().filter_map(|switch| switch.id.clone()).collect();
        self.0
            .retain(|_, switch| !switch.on && switch.id.as_ref().is_some_and(|id| !ids.contains(id)));
        self.0.extend(mods);
    }

    /// Call this after the sync, to turn the files that arrived on or off. Returns what to tell the
    /// user about mods that are off now, because the version in use was removed on another computer.
    pub fn keep(&mut self, folder: &Path) -> Vec<String> {
        let folder = folder.join(MODS);
        let before = std::mem::take(&mut self.0);
        let mut now = read_folder(&folder, &before);

        let mut arrived: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, switch) in &now {
            if let Some(id) = &switch.id
                && !before.get(name).is_some_and(|before| before.is_here)
            {
                arrived.entry(id.clone()).or_default().push(name.clone());
            }
        }
        for (id, names) in arrived {
            let had: Vec<_> = before.iter().filter(|(_, switch)| switch.id.as_ref() == Some(&id)).collect();
            let used = had.iter().find(|(_, switch)| switch.on).map(|(name, _)| *name);
            let newest = |names: &[&String]| {
                names
                    .iter()
                    .max_by_key(|name| now.get(**name).map(|switch| switch.stamp.modified))
                    .map(|name| (*name).clone())
            };
            let use_new = match used {
                _ if had.is_empty() => newest(&names.iter().filter(|name| now[*name].on).collect::<Vec<_>>()),
                Some(used) if !now.contains_key(used) => {
                    let on: Vec<_> = names.iter().filter(|name| now[*name].on).collect();
                    newest(&on).or_else(|| newest(&names.iter().collect::<Vec<_>>()))
                },
                _ => None,
            };
            for name in names {
                let on = use_new.as_ref() == Some(&name);
                if let Some(switch) = now.get_mut(&name) {
                    set_on(&folder, &name, switch, on);
                }
            }
        }

        let has = |id: &Option<String>, on: bool| now.values().any(|switch| switch.id == *id && switch.on == on);
        let turned_off = before
            .iter()
            .filter(|(name, switch)| {
                switch.on
                    && switch.id.is_some()
                    && !now.contains_key(*name)
                    && has(&switch.id, false)
                    && !has(&switch.id, true)
            })
            .map(|(name, _)| {
                format!("{name} was removed on another computer. Turn that mod on again to use another version")
            })
            .collect();

        let ids: BTreeSet<_> = now.values().filter_map(|switch| switch.id.clone()).collect();
        self.0 = before;
        self.0.retain(|name, switch| {
            !switch.on && !now.contains_key(name) && switch.id.as_ref().is_some_and(|id| !ids.contains(id))
        });
        self.0.extend(now);
        turned_off
    }
}
