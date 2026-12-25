//! The data packs of a world. The ones that are off are in a folder next to the one Minecraft
//! looks in, so turning them on and off doesn't change `level.dat`. Minecraft turns on packs it
//! hasn't seen before.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::worlds::{DataPack, DataPackState};
use zip::ZipArchive;

use crate::{directories::LauncherDirectories, recently_deleted};

const ON: &str = "datapacks";
const OFF: &str = "datapacks_off";

pub fn list(world: &Path) -> Vec<DataPack> {
    let off_in_game = off_in_game(world).unwrap_or_default();
    let names = |folder: &str| {
        let entries = std::fs::read_dir(world.join(folder)).into_iter().flatten().flatten();
        entries
            .filter(|entry| is_pack(&entry.path()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect::<Vec<_>>()
    };
    let on = names(ON).into_iter().map(|name| {
        let state = if off_in_game.contains(&format!("file/{name}")) {
            DataPackState::OffInGame
        } else {
            DataPackState::On
        };
        DataPack {
            name: name.into(),
            state,
        }
    });
    let mut packs: Vec<_> = on
        .chain(names(OFF).into_iter().map(|name| DataPack {
            name: name.into(),
            state: DataPackState::Off,
        }))
        .collect();
    packs.sort_by_key(|pack| pack.name.to_lowercase());
    packs
}

/// The packs that were turned off with `/datapack disable`.
fn off_in_game(world: &Path) -> Option<Vec<String>> {
    let mut nbt = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(world.join("level.dat")).ok()?)
        .read_to_end(&mut nbt)
        .ok()?;
    let nbt = nbt::decode::read_named(&mut nbt.as_slice()).ok()?;
    let disabled = nbt
        .as_compound()?
        .find_compound("Data")?
        .find_compound("DataPacks")?
        .find_list("Disabled", nbt::TAG_STRING_ID)?
        .iter()
        .filter_map(|name| name.as_string().cloned())
        .collect();
    Some(disabled)
}

/// Whether Minecraft would see a data pack in this file or folder.
fn is_pack(path: &Path) -> bool {
    if path.is_dir() {
        return path.join("pack.mcmeta").is_file();
    }
    path.extension().is_some_and(|extension| extension == "zip")
}

/// Whether the zip file is a data pack, and not a resource pack or something else.
fn has_data(path: &Path) -> io::Result<bool> {
    let zip = ZipArchive::new(io::BufReader::new(std::fs::File::open(path)?))?;
    // A pack can also have its data in folders that are only for some versions of the game.
    let has_data = zip.file_names().any(|name| {
        name.starts_with("data/")
            || name
                .split_once('/')
                .is_some_and(|(folder, path)| folder != "assets" && path.starts_with("data/"))
    });
    Ok(has_data && zip.index_for_name("pack.mcmeta").is_some())
}

/// Copies data packs into the world. Nothing is copied if there is something wrong with one.
pub fn add(world: &Path, files: &[PathBuf]) -> io::Result<()> {
    let folder = world.join(ON);
    let mut copies = Vec::with_capacity(files.len());
    for file in files {
        let name = file.file_name().ok_or_else(|| io::Error::other("Not a file"))?;
        let shown = name.to_string_lossy();
        if !is_pack(file) || !has_data(file).unwrap_or(false) {
            return Err(io::Error::other(format!("{shown} isn't a data pack")));
        }
        if copies.iter().any(|(_, to)| *to == folder.join(name))
            || world.join(ON).join(name).exists()
            || world.join(OFF).join(name).exists()
        {
            return Err(io::Error::other(format!("The world has a data pack called {shown} already")));
        }
        copies.push((file, folder.join(name)));
    }
    std::fs::create_dir_all(&folder)?;
    for (index, (file, to)) in copies.iter().enumerate() {
        if let Err(err) = std::fs::copy(file, to) {
            // Half of a pack would keep the world from loading.
            for (_, to) in &copies[..=index] {
                _ = std::fs::remove_file(to);
            }
            return Err(err);
        }
    }
    Ok(())
}

/// Where the pack is now, and in which folder it goes when it's switched.
fn find(world: &Path, name: &str) -> io::Result<(PathBuf, &'static str)> {
    let is_name = Path::new(name).file_name().is_some_and(|file_name| file_name == name);
    [(ON, OFF), (OFF, ON)]
        .into_iter()
        .map(|(folder, other)| (world.join(folder).join(name), other))
        .find(|(path, _)| is_name && path.exists())
        .ok_or_else(|| io::Error::other("The data pack is gone"))
}

pub fn switch(world: &Path, name: &str) -> io::Result<()> {
    let (path, other) = find(world, name)?;
    let to = world.join(other).join(name);
    if to.exists() {
        return Err(io::Error::other("The world has this data pack twice"));
    }
    std::fs::create_dir_all(world.join(other))?;
    std::fs::rename(path, to)
}

pub fn delete(world: &Path, name: &Arc<str>, directories: &LauncherDirectories) -> io::Result<()> {
    recently_deleted::move_in(directories, &find(world, name)?.0).map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::world_scan::tests::TempDir;

    fn zip(path: &Path, files: &[&str]) {
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for name in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn show(world: &Path) -> Vec<String> {
        list(world).into_iter().map(|pack| format!("{} {:?}", pack.name, pack.state)).collect()
    }

    #[test]
    fn adds_switches_and_deletes() {
        let temp = TempDir::new(line!());
        let world = temp.path().join("world");
        let (good, resources) = (temp.path().join("Terralith.zip"), temp.path().join("Faithful.zip"));
        zip(&good, &["pack.mcmeta", "data/minecraft/x.json"]);
        zip(&resources, &["pack.mcmeta", "assets/minecraft/x.png"]);

        assert!(add(&world, &[good.clone(), resources]).is_err());
        assert!(show(&world).is_empty());
        add(&world, &[good.clone()]).unwrap();
        assert!(add(&world, &[good]).is_err());

        // Its data is only for some versions of the game.
        let overlay = temp.path().join("Overlay.zip");
        zip(&overlay, &["pack.mcmeta", "v88/data/minecraft/x.json"]);
        add(&world, &[overlay]).unwrap();
        std::fs::remove_file(world.join("datapacks/Overlay.zip")).unwrap();

        // A pack can be a folder too. Other folders and files aren't packs.
        std::fs::create_dir_all(world.join("datapacks/mine")).unwrap();
        std::fs::write(world.join("datapacks/mine/pack.mcmeta"), "").unwrap();
        std::fs::create_dir_all(world.join("datapacks/other")).unwrap();
        std::fs::write(world.join("datapacks/readme.txt"), "").unwrap();
        assert_eq!(show(&world), ["mine On", "Terralith.zip On"]);

        switch(&world, "mine").unwrap();
        switch(&world, "Terralith.zip").unwrap();
        assert_eq!(show(&world), ["mine Off", "Terralith.zip Off"]);
        switch(&world, "Terralith.zip").unwrap();
        assert_eq!(show(&world), ["mine Off", "Terralith.zip On"]);
        assert!(switch(&world, "../world").is_err());

        let directories = LauncherDirectories::new(temp.path().into());
        delete(&world, &"mine".into(), &directories).unwrap();
        assert_eq!(show(&world), ["Terralith.zip On"]);
        assert_eq!(std::fs::read_dir(recently_deleted::folder(&directories)).unwrap().count(), 1);
    }

    #[test]
    fn sees_packs_that_are_off_in_the_game() {
        let world = TempDir::new(line!());
        let world = world.path();
        std::fs::create_dir_all(world.join("datapacks")).unwrap();
        zip(&world.join("datapacks/a.zip"), &[]);
        zip(&world.join("datapacks/b.zip"), &[]);
        let mut level = nbt::NBT::new();
        let mut root = level.as_compound_mut().unwrap();
        let mut data = root.create_compound("Data");
        let mut packs = data.create_compound("DataPacks");
        packs.create_list("Disabled", nbt::TAG_STRING_ID).insert_string("file/a.zip".into());
        let mut file = flate2::write::GzEncoder::new(
            std::fs::File::create(world.join("level.dat")).unwrap(),
            flate2::Compression::fast(),
        );
        file.write_all(&nbt::encode::write_named(&level)).unwrap();
        file.finish().unwrap();
        assert_eq!(show(world), ["a.zip OffInGame", "b.zip On"]);
    }
}
