//! Finds the mod that breaks a game, by turning off half of the mods at a time and asking
//! whether the problem is still there.
//!
//! The mods and the answers so far are kept in `mod_search.json` in the instance folder, so a
//! search continues after a restart. What to try next is worked out from the answers each time
//! with QuickXplain, which also finds mods that only break together. A mod is only ever on
//! together with the mods it needs.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::{self, Cursor, Read, Seek},
    path::{Path, PathBuf},
};

use bridge::{
    instance::{ContentFolder, InstanceID},
    message::MessageToFrontend,
    mod_search::ModSearchStatus,
};
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::{BackendState, instance::Instance};

const FILE: &str = "mod_search.json";

type Mods = BTreeSet<usize>;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SearchMod {
    file: String,
    name: String,
    /// The other mods that have to be on for this one to work, by index.
    needs: Vec<usize>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ModSearch {
    /// Mods come after the mods they need.
    mods: Vec<SearchMod>,
    /// Whether the problem was still there, for each attempt.
    answers: Vec<bool>,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Try with only these mods on.
    Try(Mods),
    Found(Mods),
    NotMods,
}

/// Goes through the answers so far in the order they were given.
struct Replay<'a> {
    search: &'a ModSearch,
    tried: Vec<(Mods, bool)>,
}

impl Replay<'_> {
    /// Whether the problem is there with only `mods` on, or `Err` with the mods to try if that
    /// isn't known yet.
    fn is_broken(&mut self, mods: &Mods) -> Result<bool, Mods> {
        let on = self.search.with_needed(mods);
        // It's broken with all mods, which is why the search was started. Without any mods it
        // should work, which is checked at the end if nothing else shows it.
        if on.is_empty() || on.len() == self.search.mods.len() {
            return Ok(!on.is_empty());
        }
        // More mods don't fix a problem, and fewer mods don't cause one.
        if let Some((_, broken)) = self.tried.iter().find(|(tried, broken)| {
            if *broken {
                tried.is_subset(&on)
            } else {
                tried.is_superset(&on)
            }
        }) {
            return Ok(*broken);
        }
        let Some(broken) = self.search.answers.get(self.tried.len()) else {
            return Err(on);
        };
        self.tried.push((on, *broken));
        Ok(*broken)
    }

    /// The fewest mods in `suspects` that break the game together with `background`.
    fn find(&mut self, background: &Mods, background_changed: bool, suspects: &[usize]) -> Result<Mods, Mods> {
        if background_changed && self.is_broken(background)? {
            return Ok(Mods::new());
        }
        if suspects.len() <= 1 {
            return Ok(suspects.iter().copied().collect());
        }
        let (first, second) = suspects.split_at(suspects.len().div_ceil(2));
        let with_first = background | &first.iter().copied().collect();
        let in_second = self.find(&with_first, true, second)?;
        // Mostly it's a single mod. Checking that right away saves checking it with every background.
        if !in_second.is_empty() && self.is_broken(&in_second)? {
            return Ok(in_second);
        }
        let in_first = self.find(&(background | &in_second), !in_second.is_empty(), first)?;
        Ok(&in_first | &in_second)
    }
}

impl ModSearch {
    fn with_needed(&self, mods: &Mods) -> Mods {
        let mut on = Mods::new();
        let mut todo: Vec<usize> = mods.iter().copied().collect();
        while let Some(index) = todo.pop() {
            if on.insert(index) {
                todo.extend(&self.mods[index].needs);
            }
        }
        on
    }

    fn next_step(&self) -> Step {
        let mut replay = Replay {
            search: self,
            tried: Vec::new(),
        };
        let suspects: Vec<usize> = (0..self.mods.len()).collect();
        match replay.find(&Mods::new(), false, &suspects) {
            Err(mods) => Step::Try(mods),
            // If it never worked, it may not be a mod at all.
            Ok(found) if replay.tried.iter().all(|(_, broken)| *broken) => match self.answers.get(replay.tried.len()) {
                None => Step::Try(Mods::new()),
                Some(true) => Step::NotMods,
                Some(false) => Step::Found(found),
            },
            Ok(found) => Step::Found(found),
        }
    }

    /// Turns the mods in `on` on, and the other mods of this search off.
    fn apply(&self, mods_folder: &Path, on: &Mods) -> io::Result<()> {
        for (index, search_mod) in self.mods.iter().enumerate() {
            let enabled = mods_folder.join(&search_mod.file);
            let disabled = mods_folder.join(format!("{}.disabled", search_mod.file));
            let (from, to) = if on.contains(&index) {
                (disabled, enabled)
            } else {
                (enabled, disabled)
            };
            // A mod that was removed or updated since the search started is left alone.
            if from.exists() && !to.exists() {
                std::fs::rename(from, to)?;
            }
        }
        Ok(())
    }

    /// Turns on the mods for the next attempt, or finishes the search.
    fn advance(&self, file: &Path, mods_folder: &Path) -> io::Result<ModSearchStatus> {
        let step = self.next_step();
        let all: Mods = (0..self.mods.len()).collect();
        let names = |mods: &Mods| mods.iter().map(|index| self.mods[*index].name.as_str().into()).collect();
        match &step {
            Step::Try(on) => {
                self.apply(mods_folder, on)?;
                crate::fs::write_safe(file, &serde_json::to_vec(self).map_err(io::Error::other)?)?;
                Ok(self.testing(on))
            },
            Step::Found(found) => {
                // One is enough. The mods that need it can't be on without it.
                let off: Mods = found
                    .last()
                    .map(|culprit| {
                        all.iter()
                            .copied()
                            .filter(|index| self.with_needed(&Mods::from([*index])).contains(culprit))
                            .collect()
                    })
                    .unwrap_or_default();
                self.apply(mods_folder, &(&all - &off))?;
                std::fs::remove_file(file)?;
                Ok(ModSearchStatus::Found {
                    mods: names(found),
                    turned_off: names(&off),
                })
            },
            Step::NotMods => {
                self.apply(mods_folder, &all)?;
                std::fs::remove_file(file)?;
                Ok(ModSearchStatus::NotMods)
            },
        }
    }

    fn testing(&self, on: &Mods) -> ModSearchStatus {
        let attempt = self.answers.len() + 1;
        // Halving, once to check that the mod breaks it alone, and once to check that it works without.
        let attempts = self.mods.len().next_power_of_two().ilog2() as usize + 2;
        ModSearchStatus::Testing {
            mods_on: on.len(),
            mods_total: self.mods.len(),
            attempt,
            attempts: attempts.max(attempt),
        }
    }
}

/// What a mod file says about itself.
#[derive(Debug, Default)]
pub struct ModFile {
    pub id: Option<String>,
    pub name: Option<String>,
    /// The ids of the mod, and of the mods inside its file.
    pub provides: HashSet<String>,
    pub needs: HashSet<String>,
}

fn read_entry<R: Read + Seek>(archive: &mut ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    archive.by_name(name).ok()?.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Reads a `fabric.mod.json`. Some mods have line breaks inside strings, which isn't valid JSON
/// but works in the game.
pub fn parse_fabric_json(mut bytes: Vec<u8>) -> Option<serde_json::Value> {
    bytes.iter_mut().filter(|byte| byte.is_ascii_control()).for_each(|byte| *byte = b' ');
    serde_json::from_slice(&bytes).ok()
}

/// The id of a mod, without looking at the mods inside its file.
pub fn read_mod_id(path: &Path) -> Option<String> {
    let mut archive = ZipArchive::new(io::BufReader::new(std::fs::File::open(path).ok()?)).ok()?;
    let fabric = read_entry(&mut archive, "fabric.mod.json").and_then(parse_fabric_json);
    if let Some(id) = fabric.as_ref().and_then(|json| json["id"].as_str()) {
        return Some(id.to_string());
    }
    ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"].iter().find_map(|file| {
        let toml: toml::Value = toml::from_slice(&read_entry(&mut archive, file)?).ok()?;
        Some(toml.get("mods")?.as_array()?.first()?.get("modId")?.as_str()?.to_string())
    })
}

pub fn read_mod_file<R: Read + Seek>(reader: R, inside_other: bool, out: &mut ModFile) {
    let Ok(mut archive) = ZipArchive::new(reader) else {
        return;
    };

    if let Some(json) = read_entry(&mut archive, "fabric.mod.json").and_then(parse_fabric_json) {
        out.provides.extend(json["id"].as_str().map(str::to_string));
        out.provides.extend(
            json["provides"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str())
                .map(str::to_string),
        );
        out.needs
            .extend(json["depends"].as_object().into_iter().flatten().map(|(id, _)| id.clone()));
        if !inside_other {
            out.id = json["id"].as_str().map(str::to_string);
            out.name = json["name"].as_str().or(json["id"].as_str()).map(str::to_string);
        }
    }

    for file in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        let Some(toml) = read_entry(&mut archive, file).and_then(|bytes| toml::from_slice::<toml::Value>(&bytes).ok())
        else {
            continue;
        };
        for entry in toml.get("mods").and_then(|mods| mods.as_array()).into_iter().flatten() {
            out.provides.extend(entry.get("modId").and_then(|id| id.as_str()).map(str::to_string));
            if !inside_other && out.name.is_none() {
                out.id = entry.get("modId").and_then(|id| id.as_str()).map(str::to_string);
                out.name = entry
                    .get("displayName")
                    .or(entry.get("modId"))
                    .and_then(|name| name.as_str())
                    .map(str::to_string);
            }
        }
        for dependency in toml
            .get("dependencies")
            .and_then(|all| all.as_table())
            .into_iter()
            .flatten()
            .filter_map(|(_, list)| list.as_array())
            .flatten()
        {
            let required = match dependency.get("type").and_then(|kind| kind.as_str()) {
                Some(kind) => kind.eq_ignore_ascii_case("required"),
                None => dependency.get("mandatory").and_then(|mandatory| mandatory.as_bool()).unwrap_or(true),
            };
            if required {
                out.needs.extend(dependency.get("modId").and_then(|id| id.as_str()).map(str::to_string));
            }
        }
    }

    let nested: Vec<String> = archive
        .file_names()
        .filter(|name| name.starts_with("META-INF/") && name.ends_with(".jar"))
        .map(str::to_string)
        .collect();
    for name in nested {
        if let Some(bytes) = read_entry(&mut archive, &name) {
            read_mod_file(Cursor::new(bytes), true, out);
        }
    }
}

/// Whether this is a modpack that is on. The mods inside it can't be turned off one by one here.
fn is_modpack(path: &Path) -> bool {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("mrpack") => true,
        Some("zip") => std::fs::File::open(path)
            .ok()
            .and_then(|file| ZipArchive::new(io::BufReader::new(file)).ok())
            .is_some_and(|archive| {
                archive.index_for_name("manifest.json").is_some()
                    || archive.index_for_name("modrinth.index.json").is_some()
            }),
        _ => false,
    }
}

/// Reads the mods that are on, in an order where each mod comes after the mods it needs.
fn read_mods(mods_folder: &Path) -> io::Result<Vec<SearchMod>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(mods_folder)? {
        let entry = entry?;
        let Ok(file) = entry.file_name().into_string() else {
            continue;
        };
        if is_modpack(&entry.path()) {
            return Err(io::Error::other(format!(
                "{file} is a modpack, and the mods inside it can't be checked. Unzip it in the Content tab first, or turn it off."
            )));
        }
        if file.to_ascii_lowercase().ends_with(".jar") && entry.path().is_file() {
            let mut mod_file = ModFile::default();
            read_mod_file(io::BufReader::new(std::fs::File::open(entry.path())?), false, &mut mod_file);
            files.push((file, mod_file));
        }
    }
    files.sort_by_cached_key(|(file, _)| file.to_lowercase());

    // Other mods can have a copy of a library inside them, but the library itself comes first.
    let mut by_id: HashMap<&str, usize> = HashMap::new();
    for (index, (_, mod_file)) in files.iter().enumerate() {
        if let Some(id) = &mod_file.id {
            by_id.entry(id).or_insert(index);
        }
    }
    for (index, (_, mod_file)) in files.iter().enumerate() {
        for id in &mod_file.provides {
            by_id.entry(id.as_str()).or_insert(index);
        }
    }
    let needs: Vec<Vec<usize>> = files
        .iter()
        .enumerate()
        .map(|(index, (_, mod_file))| {
            let needs: Mods = mod_file
                .needs
                .iter()
                .filter(|id| !mod_file.provides.contains(*id))
                .filter_map(|id| by_id.get(id.as_str()).copied())
                .filter(|needed| *needed != index)
                .collect();
            needs.into_iter().collect()
        })
        .collect();

    fn visit(index: usize, needs: &[Vec<usize>], visited: &mut HashSet<usize>, order: &mut Vec<usize>) {
        if visited.insert(index) {
            for needed in &needs[index] {
                visit(*needed, needs, visited, order);
            }
            order.push(index);
        }
    }
    let (mut visited, mut order) = (HashSet::new(), Vec::new());
    for index in 0..files.len() {
        visit(index, &needs, &mut visited, &mut order);
    }
    let mut new_index = vec![0; files.len()];
    for (new, old) in order.iter().enumerate() {
        new_index[*old] = new;
    }

    Ok(order
        .into_iter()
        .map(|old| {
            let (file, mod_file) = &files[old];
            SearchMod {
                file: file.clone(),
                name: mod_file.name.clone().unwrap_or_else(|| file.trim_end_matches(".jar").to_string()),
                needs: needs[old].iter().map(|needed| new_index[*needed]).collect(),
            }
        })
        .collect())
}

fn load(file: &Path) -> io::Result<ModSearch> {
    crate::fs::read_json(file).map_err(io::Error::other)
}

/// Whether a search is going on, so some mods are off for now.
pub fn is_searching(instance: &Instance) -> bool {
    instance.root_path.join(FILE).exists()
}

pub fn start(backend: &BackendState, id: InstanceID) {
    change(backend, id, |file, mods_folder| begin(file, mods_folder).map(Some));
}

fn begin(file: &Path, mods_folder: &Path) -> io::Result<ModSearchStatus> {
    // A search that came from another computer goes on. A new one would forget which mods are off.
    if let Ok(search) = load(file) {
        return search.advance(file, mods_folder);
    }
    let mods = read_mods(mods_folder)?;
    if mods.is_empty() {
        return Err(io::Error::other("there are no mods turned on"));
    }
    let search = ModSearch {
        mods,
        answers: Vec::new(),
    };
    search.advance(file, mods_folder).inspect_err(|_| {
        // Nothing remembers which mods were turned off already, so they go back on.
        if let Err(err) = search.apply(mods_folder, &(0..search.mods.len()).collect()) {
            log::error!("Unable to turn the mods in {mods_folder:?} back on: {err}");
        }
        _ = std::fs::remove_file(file);
    })
}

/// Continues with what the last attempt showed.
pub fn answer(backend: &BackendState, id: InstanceID, still_broken: bool) {
    change(backend, id, |file, mods_folder| {
        let mut search = load(file)?;
        search.answers.push(still_broken);
        search.advance(file, mods_folder).map(Some)
    });
}

/// Stops the search and turns all mods back on.
pub fn stop(backend: &BackendState, id: InstanceID) {
    change(backend, id, |file, mods_folder| {
        let search = load(file)?;
        search.apply(mods_folder, &(0..search.mods.len()).collect())?;
        std::fs::remove_file(file)?;
        Ok(None)
    });
}

/// Tells the frontend about a search that was going on when the launcher closed.
pub fn send_unfinished(backend: &BackendState, instance: &Instance) {
    let file = instance.root_path.join(FILE);
    if file.exists()
        && let Ok(search) = load(&file)
        && let Step::Try(on) = search.next_step()
    {
        backend.send.send(MessageToFrontend::ModSearchUpdated {
            id: instance.id,
            status: Some(search.testing(&on)),
        });
    }
}

/// Whether the game is running or starting, so its mods can't be changed.
pub fn is_in_use(instance: &Instance) -> bool {
    let launching = instance.launch_keepalive.as_ref().is_some_and(|keepalive| keepalive.is_alive());
    launching || instance.frozen_mods_folder || !instance.processes.is_empty() || !instance.closing_processes.is_empty()
}

fn change(
    backend: &BackendState,
    id: InstanceID,
    change: impl FnOnce(&PathBuf, &Path) -> io::Result<Option<ModSearchStatus>>,
) {
    let mut instance_state = backend.instance_state.write();
    let Some(instance) = instance_state.instances.get_mut(id) else {
        return;
    };
    if is_in_use(instance) {
        backend.send.send_warning("Close the game first");
        return;
    }
    match change(&instance.root_path.join(FILE), &instance.content_state[ContentFolder::Mods].path) {
        Ok(status) => backend.send.send(MessageToFrontend::ModSearchUpdated { id, status }),
        Err(err) => backend.send.send_error(format!("Unable to look for the broken mod: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn search(needs: &[&[usize]]) -> ModSearch {
        let mods = needs
            .iter()
            .enumerate()
            .map(|(index, needs)| SearchMod {
                file: format!("{index}.jar"),
                name: format!("Mod {index}"),
                needs: needs.to_vec(),
            })
            .collect();
        ModSearch {
            mods,
            answers: Vec::new(),
        }
    }

    /// Runs a whole search where `is_broken` plays the game. Returns the result and the number of attempts.
    fn run(mut search: ModSearch, is_broken: impl Fn(&Mods) -> bool) -> (Step, usize) {
        loop {
            match search.next_step() {
                Step::Try(on) => {
                    assert_eq!(on, search.with_needed(&on), "needed mods are on too");
                    search.answers.push(is_broken(&on));
                    assert!(search.answers.len() < 100);
                },
                done => return (done, search.answers.len()),
            }
        }
    }

    #[test]
    fn finds_any_single_mod_quickly() {
        for count in [1, 2, 3, 7, 80] {
            for broken in 0..count {
                let (step, attempts) = run(search(&vec![&[][..]; count]), |on| on.contains(&broken));
                assert_eq!(step, Step::Found(Mods::from([broken])), "{count} mods");
                let ModSearchStatus::Testing { attempts: expected, .. } =
                    search(&vec![&[][..]; count]).testing(&Mods::new())
                else {
                    unreachable!()
                };
                assert!(attempts <= expected, "{attempts} attempts for {count} mods, expected {expected}");
            }
        }
    }

    #[test]
    fn finds_mods_that_only_break_together() {
        for (a, b) in [(3, 40), (0, 79), (10, 11)] {
            let (step, attempts) = run(search(&vec![&[][..]; 80]), |on| on.contains(&a) && on.contains(&b));
            assert_eq!(step, Step::Found(Mods::from([a, b])));
            // Twice as many as for one mod.
            assert!(attempts <= 18, "{attempts} attempts");
        }
    }

    #[test]
    fn blames_a_library_instead_of_the_mods_that_need_it() {
        // 0 is a library that 1, 2 and 3 need.
        let needs: &[&[usize]] = &[&[], &[0], &[0], &[0], &[]];
        assert_eq!(run(search(needs), |on| on.contains(&0)).0, Step::Found(Mods::from([0])));
        assert_eq!(run(search(needs), |on| on.contains(&2)).0, Step::Found(Mods::from([2])));
    }

    #[test]
    fn notices_when_it_is_not_a_mod() {
        assert_eq!(run(search(&[&[], &[], &[], &[]]), |_| true).0, Step::NotMods);
        assert_eq!(run(search(&[&[]]), |_| true).0, Step::NotMods);
    }

    fn jar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, content) in files {
            writer.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    /// A fresh instance folder with these files in its mods folder.
    fn instance(test: &str, files: &[(&str, Vec<u8>)]) -> (PathBuf, PathBuf) {
        let folder = std::env::temp_dir().join(format!("pandora-mod-search-{test}-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&folder);
        let mods = folder.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        for (file, content) in files {
            std::fs::write(mods.join(file), content).unwrap();
        }
        (folder, mods)
    }

    #[test]
    fn reads_what_the_game_reads() {
        let bundled = jar(&[("fabric.mod.json", br#"{"id":"lib"}"#)]);
        let (folder, mods) = instance(
            "reads",
            &[
                (
                    "a.jar",
                    jar(&[
                        ("fabric.mod.json", br#"{"id":"a"}"#),
                        ("META-INF/jars/lib.jar", &bundled),
                    ]),
                ),
                (
                    "b.jar",
                    jar(&[(
                        "fabric.mod.json",
                        b"{\"id\":\"b\",\"description\":\"two\r\n\tlines\",\"depends\":{\"lib\":\"*\"}}",
                    )]),
                ),
                ("lib.jar", jar(&[("fabric.mod.json", br#"{"id":"lib"}"#)])),
            ],
        );
        let read = read_mods(&mods).unwrap();
        let b = read.iter().find(|m| m.file == "b.jar").unwrap();
        assert_eq!(b.name, "b");
        assert_eq!(b.needs.iter().map(|index| &*read[*index].file).collect::<Vec<_>>(), ["lib.jar"]);
        _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn does_not_forget_the_mods_that_are_off() {
        let (folder, mods) = instance(
            "again",
            &[
                ("a.jar", vec![]),
                ("b.jar", vec![]),
                ("c.jar", vec![]),
                ("d.jar", vec![]),
            ],
        );
        let file = folder.join(FILE);
        let first = begin(&file, &mods).unwrap();
        assert_eq!(begin(&file, &mods).unwrap(), first);
        assert_eq!(load(&file).unwrap().mods.len(), 4);
        _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_search_that_cannot_start_changes_nothing() {
        let (folder, mods) = instance("fails", &[("a.jar", vec![]), ("b.jar", vec![])]);
        // Something is in the way of the file that remembers the search.
        let file = folder.join(FILE);
        std::fs::create_dir_all(file.join("x")).unwrap();
        assert!(begin(&file, &mods).is_err());
        assert!(mods.join("a.jar").exists() && mods.join("b.jar").exists());
        _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn modpacks_have_to_be_unzipped_first() {
        let (folder, mods) = instance(
            "modpack",
            &[
                ("a.jar", vec![]),
                ("pack.zip", jar(&[("manifest.json", b"{}")])),
                ("other.zip", jar(&[("x", b"")])),
            ],
        );
        assert!(read_mods(&mods).is_err());
        std::fs::rename(mods.join("pack.zip"), mods.join("pack.zip.disabled")).unwrap();
        assert_eq!(read_mods(&mods).unwrap().len(), 1);
        std::fs::write(mods.join("shared-pack.mrpack"), "").unwrap();
        assert!(read_mods(&mods).is_err());
        _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn turns_mod_files_on_and_off() {
        let folder = std::env::temp_dir().join(format!("pandora-mod-search-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&folder);
        let mods = folder.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let nested = jar(&[("fabric.mod.json", br#"{"id":"fabric-rendering-v1"}"#)]);
        for (file, content) in [
            ("a-menu.jar", jar(&[("fabric.mod.json", br#"{"id":"menu","name":"Menu","depends":{"minecraft":"*","fabric-rendering-v1":"*"}}"#)])),
            ("fabric-api.jar", jar(&[("fabric.mod.json", br#"{"id":"fabric-api","name":"Fabric API"}"#), ("META-INF/jars/rendering.jar", &nested)])),
            ("create.jar", jar(&[("META-INF/neoforge.mods.toml", b"[[mods]]\nmodId=\"create\"\ndisplayName=\"Create\"\n[[dependencies.create]]\nmodId=\"menu\"\ntype=\"required\"\n[[dependencies.create]]\nmodId=\"zoom\"\ntype=\"optional\"\n")])),
            ("zoom.jar", jar(&[("fabric.mod.json", br#"{"id":"zoom","name":"Zoom"}"#)])),
            ("not a zip.jar", b"x".to_vec()),
        ] {
            std::fs::write(mods.join(file), content).unwrap();
        }
        std::fs::write(mods.join("was-off.jar.disabled"), "x").unwrap();

        let read = read_mods(&mods).unwrap();
        let names: Vec<&str> = read.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Fabric API", "Menu", "Create", "not a zip", "Zoom"]);
        assert_eq!((&read[1].needs, &read[2].needs), (&vec![0], &vec![1]));

        let on = || {
            let mut on: Vec<String> = std::fs::read_dir(&mods)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .filter(|f| f.ends_with(".jar"))
                .collect();
            on.sort();
            on
        };
        // Menu is broken, so Create, which needs it, is turned off too.
        let file = folder.join(FILE);
        let mut search = ModSearch {
            mods: read,
            answers: Vec::new(),
        };
        let result = loop {
            match search.advance(&file, &mods).unwrap() {
                ModSearchStatus::Testing { mods_on, .. } => {
                    assert_eq!(on().len(), mods_on);
                    search = load(&file).unwrap();
                    search.answers.push(on().contains(&"a-menu.jar".to_string()));
                },
                done => break done,
            }
        };
        assert_eq!(
            result,
            ModSearchStatus::Found {
                mods: vec!["Menu".into()],
                turned_off: vec!["Menu".into(), "Create".into()]
            }
        );
        assert_eq!(on(), ["fabric-api.jar", "not a zip.jar", "zoom.jar"]);
        assert!(mods.join("was-off.jar.disabled").exists() && !file.exists());
        _ = std::fs::remove_dir_all(&folder);
    }
}
