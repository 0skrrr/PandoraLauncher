//! Add-ons and worlds for Bedrock Edition from CurseForge.

use std::{
    fs::File,
    io::{self, Read, Seek},
    path::{Path, PathBuf},
};

use bridge::{
    bedrock::{BedrockGame, BedrockInstalled},
    modal_action::ModalAction,
};
use rustc_hash::FxHashSet;
use schema::curseforge::{
    CURSEFORGE_RELATION_TYPE_REQUIRED_DEPENDENCY, CurseforgeFile, CurseforgeGetModFilesRequest, CurseforgeReleaseType,
};
use zip::ZipArchive;

use crate::{
    BackendState, bedrock, bedrock_mac, cloud_sync::SYNC_LOCK, directories::LauncherDirectories,
    metadata::items::CurseforgeGetModFilesMetadataItem,
};

const NOT_HERE: &str = "Bedrock Edition isn't on this computer yet. Get it on the Bedrock page first";
const PACKS: [&str; 2] = ["mcpack", "mcaddon"];
/// Only the game itself, or Blockintosh on a Mac, can add these.
const FOR_THE_GAME: [&str; 3] = ["mcworld", "mctemplate", "mcskin"];

/// Downloads a file and the add-ons that it needs, and adds them to the game.
pub async fn install(
    backend: &BackendState,
    file: CurseforgeFile,
    modal_action: &ModalAction,
) -> Result<BedrockInstalled, String> {
    let directories = backend.directories.clone();
    let game = tokio::task::spawn_blocking(move || bedrock::find_game(&directories))
        .await
        .map_err(|err| err.to_string())?;
    if bedrock::packs_folder(&game).is_none() {
        return Err(NOT_HERE.into());
    }

    let mut downloads = Vec::new();
    for file in with_needed(backend, file).await? {
        let path = backend
            .download_curseforge_file(modal_action, &file)
            .await
            .map_err(|err| format!("{}: {err}", file.file_name))?;
        downloads.push((file.file_name.to_string(), path.to_path_buf()));
    }
    let directories = backend.directories.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = SYNC_LOCK.blocking_lock();
        add(&game, &downloads, &directories)
    })
    .await
    .map_err(|err| err.to_string())?
    .map_err(|err| err.to_string())
}

/// Adds files that the user picked.
pub fn add_files(files: &[PathBuf], directories: &LauncherDirectories) -> Result<BedrockInstalled, String> {
    let _guard = SYNC_LOCK.blocking_lock();
    let game = bedrock::find_game(directories);
    if let BedrockGame::Windows { folder, .. } = &game {
        let packs = bedrock::add_to(folder, files, directories).map_err(|err| err.to_string())?;
        return Ok(BedrockInstalled {
            packs,
            ..Default::default()
        });
    }
    let files: Vec<_> = files
        .iter()
        .map(|file| (file.file_name().unwrap_or_default().to_string_lossy().into_owned(), file.clone()))
        .collect();
    add(&game, &files, directories).map_err(|err| err.to_string())
}

/// The file, after the newest files of the projects that it needs.
async fn with_needed(backend: &BackendState, file: CurseforgeFile) -> Result<Vec<CurseforgeFile>, String> {
    let mut known = FxHashSet::from_iter([file.mod_id]);
    let mut files = vec![file];
    let mut next = 0;
    while let Some(file) = files.get(next) {
        next += 1;
        let needed: Vec<u32> = file
            .dependencies
            .iter()
            .filter(|needed| needed.relation_type == CURSEFORGE_RELATION_TYPE_REQUIRED_DEPENDENCY)
            .map(|needed| needed.mod_id)
            .filter(|id| known.insert(*id))
            .collect();
        for mod_id in needed {
            let request = CurseforgeGetModFilesRequest {
                mod_id,
                game_version: None,
                mod_loader_type: None,
                release_types: None,
                page_size: None,
            };
            let result = backend
                .meta
                .fetch(CurseforgeGetModFilesMetadataItem(&request))
                .await
                .map_err(|err| err.to_string())?;
            let release = result.data.iter().find(|file| file.release_type == CurseforgeReleaseType::Release as u32);
            files.push(
                release
                    .or(result.data.first())
                    .ok_or("There's no file for an add-on that this one needs")?
                    .clone(),
            );
        }
    }
    files.reverse();
    Ok(files)
}

fn add(
    game: &BedrockGame,
    downloads: &[(String, PathBuf)],
    directories: &LauncherDirectories,
) -> io::Result<BedrockInstalled> {
    // The game reads the files it opens some time later, so this stays until temporary files are cleaned up.
    let folder = directories.temp_dir.join(format!("bedrock-download-{}", uuid::Uuid::new_v4()));
    let result = add_from(game, downloads, &folder, directories);
    if !result.as_ref().is_ok_and(|installed| !installed.to_open.is_empty()) {
        _ = std::fs::remove_dir_all(&folder);
    }
    result
}

fn add_from(
    game: &BedrockGame,
    downloads: &[(String, PathBuf)],
    folder: &Path,
    directories: &LauncherDirectories,
) -> io::Result<BedrockInstalled> {
    std::fs::create_dir_all(folder)?;
    let mut files = Vec::new();
    for (name, path) in downloads {
        files.extend(prepare(name, path, folder).map_err(|err| io::Error::other(format!("{name}: {err}")))?);
    }
    let to = bedrock::packs_folder(game).ok_or_else(|| io::Error::other(NOT_HERE))?;
    let (packs, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|file| has_extension(file, &PACKS));
    let packs = if packs.is_empty() {
        0
    } else {
        bedrock::add_to(to, &packs, directories)?
    };
    if !matches!(game, BedrockGame::Mac(_)) {
        return Ok(BedrockInstalled {
            packs,
            others: 0,
            to_open: others,
        });
    }
    if !others.is_empty() {
        bedrock_mac::import(&others, directories).map_err(io::Error::other)?;
    }
    Ok(BedrockInstalled {
        packs,
        others: others.len(),
        to_open: Vec::new(),
    })
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .is_some_and(|extension| extensions.iter().any(|known| extension.eq_ignore_ascii_case(known)))
}

fn is_known(path: &Path) -> bool {
    has_extension(path, &PACKS) || has_extension(path, &FOR_THE_GAME)
}

/// Copies a download to `folder` with a name that says what it is. Many are a `.zip` instead.
fn prepare(name: &str, path: &Path, folder: &Path) -> io::Result<Vec<PathBuf>> {
    let name = Path::new(name);
    if is_known(name) {
        return Ok(vec![save(&mut File::open(path)?, name, folder)?]);
    }

    let not_for_bedrock = || io::Error::other("This isn't a Bedrock add-on or world");
    let mut zip = ZipArchive::new(File::open(path)?).map_err(|_| not_for_bedrock())?;
    // Some programs that make add-ons write Windows paths.
    let names: Vec<String> = (0..zip.len())
        .map(|index| Ok(zip.by_index_raw(index)?.name().replace('\\', "/")))
        .collect::<io::Result<_>>()?;
    let is_file = |file: &str| {
        names
            .iter()
            .any(|name| name == file || name.strip_suffix(file).is_some_and(|folder| folder.ends_with('/')))
    };

    // A world has packs of its own in it.
    let extension = if names.iter().any(|name| name == "level.dat") {
        "mcworld"
    } else {
        let mut inside = Vec::new();
        for (index, name) in names.iter().enumerate() {
            // What a Mac adds to zip files.
            if is_known(Path::new(name)) && !name.starts_with("__MACOSX/") {
                inside.push(save(&mut zip.by_index(index)?, Path::new(name), folder)?);
            }
        }
        if !inside.is_empty() {
            return Ok(inside);
        }
        if is_file("level.dat") || !is_file("manifest.json") {
            return Err(not_for_bedrock());
        }
        "mcaddon"
    };
    let mut file = zip.into_inner();
    file.rewind()?;
    Ok(vec![save(&mut file, &name.with_extension(extension), folder)?])
}

fn save(from: &mut impl Read, name: &Path, folder: &Path) -> io::Result<PathBuf> {
    let name = name.file_name().unwrap_or_default().to_string_lossy();
    let name = sanitize_filename::sanitize_with_options(
        &*name,
        sanitize_filename::Options {
            windows: true,
            ..Default::default()
        },
    );
    let to = folder.join(&*crate::fs::unique_name(folder, &name, false));
    io::copy(from, &mut File::create(&to)?)?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use bridge::bedrock::BedrockMac;

    use super::*;
    use crate::{
        bedrock::tests::{manifest, zip},
        world_scan::tests::TempDir,
    };

    fn names(files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .map(|file| file.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn hands_over_or_adds() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().join("pandora").into());
        let pack = zip(&[("manifest.json", manifest("Pack", "A", "[1, 0, 0]", "data").as_bytes())]);
        let world = zip(&[("level.dat", b"x"), ("behavior_packs/a/manifest.json", b"{}")]);
        let both = zip(&[
            ("Both/pack.mcpack", &pack),
            ("Both/world.mcworld", &world),
            ("__MACOSX/Both/._pack.mcpack", b"x"),
            ("readme.txt", b"x"),
        ]);
        let folder = zip(&[("Pack\\manifest.json", manifest("Folder", "B", "[1, 0, 0]", "resources").as_bytes())]);
        // As in the library, where the name of a file is only a hash.
        let downloads: Vec<(String, PathBuf)> = [
            ("one.mcpack", &pack),
            ("map v1.2.zip", &world),
            ("both.zip", &both),
            ("folder.zip", &folder),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (name, content))| {
            let path = temp.path().join(index.to_string());
            std::fs::write(&path, content).unwrap();
            (name.to_string(), path)
        })
        .collect();

        // On a Mac the packs go to the same kind of folder. Blockintosh adds the worlds, so only packs are tried here.
        let mac_packs = temp.path().join("mac");
        let mac = BedrockGame::Mac(BedrockMac {
            packs: Some(mac_packs.clone()),
            ..Default::default()
        });
        let mac = add(&mac, &downloads[..1], &directories).unwrap();
        assert_eq!((mac.packs, mac.others, mac.to_open.len()), (1, 0, 0));
        assert!(mac_packs.join("behavior_packs/Pack/manifest.json").is_file());
        assert!(add(&BedrockGame::Mac(BedrockMac::default()), &downloads, &directories).is_err());

        let game = temp.path().join("com.mojang");
        let windows = add(
            &BedrockGame::Windows {
                folder: game.clone(),
                running: false,
            },
            &downloads,
            &directories,
        )
        .unwrap();
        assert_eq!((windows.packs, windows.others), (3, 0));
        assert_eq!(names(&windows.to_open), ["map v1.2.mcworld", "world.mcworld"]);
        assert_eq!(std::fs::read(&windows.to_open[0]).unwrap(), world);
        assert!(game.join("resource_packs/Folder/manifest.json").is_file());
    }

    #[test]
    fn refuses_other_files() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().join("pandora").into());
        let game = BedrockGame::Windows {
            folder: temp.path().join("com.mojang"),
            running: false,
        };
        for (name, content) in [
            ("java.zip", zip(&[("pack.mcmeta", b"{}")])),
            (
                "nested.zip",
                zip(&[("My world/level.dat", b"x"), ("My world/packs/manifest.json", b"{}")]),
            ),
            ("skin.png", b"nothing".to_vec()),
        ] {
            let path = temp.path().join("download");
            std::fs::write(&path, content).unwrap();
            assert!(add(&game, &[(name.into(), path)], &directories).is_err(), "{name}");
            assert_eq!(std::fs::read_dir(&directories.temp_dir).unwrap().count(), 0, "{name}");
        }
    }
}
