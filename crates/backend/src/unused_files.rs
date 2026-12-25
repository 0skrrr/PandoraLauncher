//! Finds and deletes files that Pandora downloaded and no instance uses. Only files that Pandora
//! downloads again by itself are ever deleted, so they don't go to Recently deleted.

use std::{
    fs::Metadata,
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use bridge::unused_files::{UnusedFiles, UnusedKind};
use rustc_hash::FxHashSet;
use schema::content::ContentSource;
use sha1::{Digest, Sha1};
use ustr::Ustr;

use crate::{
    BackendState,
    directories::LauncherDirectories,
    metadata::items::{AssetsIndexMetadataItem, MinecraftVersionManifestMetadataItem, MinecraftVersionMetadataItem},
    mod_search::is_in_use,
};

pub type Hash = [u8; 20];

/// Something may still be busy with files that are newer than this.
const MIN_AGE: Duration = Duration::from_secs(60 * 60);
const MIN_AGE_TEMPORARY: Duration = Duration::from_secs(24 * 60 * 60);

struct Unused {
    kind: UnusedKind,
    path: PathBuf,
    size: u64,
}

pub async fn find(backend: &BackendState) -> UnusedFiles {
    let (unused, versions_unknown) = find_all(backend).await;
    let kinds = [
        UnusedKind::Downloads,
        UnusedKind::Game,
        UnusedKind::Java,
        UnusedKind::Temporary,
    ];
    let sizes = kinds
        .into_iter()
        .map(|kind| (kind, unused.iter().filter(|unused| unused.kind == kind).map(|unused| unused.size).sum()))
        .filter(|(_, size)| *size > 0)
        .collect();
    UnusedFiles {
        sizes,
        versions_unknown,
    }
}

/// Deletes what is unused now, and returns how many bytes that was. `None` if a game is running.
pub async fn delete(backend: &BackendState, kinds: &[UnusedKind]) -> Option<u64> {
    let (unused, _) = find_all(backend).await;
    // Nothing can start while this is held.
    let mut instance_state = backend.instance_state.write();
    if instance_state.instances.iter_mut().any(|instance| is_in_use(instance)) {
        backend.send.send_error("Close the game before you delete unused files");
        return None;
    }
    let mut deleted = 0;
    for unused in unused.into_iter().filter(|unused| kinds.contains(&unused.kind)) {
        let result = if unused.path.is_dir() {
            std::fs::remove_dir_all(&unused.path)
        } else {
            std::fs::remove_file(&unused.path)
        };
        match result {
            Ok(()) => deleted += unused.size,
            Err(error) => log::warn!("Unable to delete unused {:?}: {error}", unused.path),
        }
    }
    Some(deleted)
}

async fn find_all(backend: &BackendState) -> (Vec<Unused>, bool) {
    let mut folders = Vec::new();
    let mut versions = FxHashSet::default();
    for instance in backend.instance_state.write().instances.iter_mut() {
        folders.push(instance.dot_minecraft_path.to_path_buf());
        versions.insert(instance.configuration.get().minecraft_version);
    }
    // Restoring a deleted instance should work without a download.
    for entry in entries(&crate::recently_deleted::folder(&backend.directories)) {
        folders.push(entry.path().join(".minecraft"));
        if let Ok(configuration) =
            crate::fs::read_json::<schema::instance::InstanceConfiguration>(&entry.path().join("info_v1.json"))
        {
            versions.insert(configuration.minecraft_version);
        }
    }

    let needed = needed_by(backend, &versions).await;
    let directories = backend.directories.clone();
    let mod_metadata_manager = backend.mod_metadata_manager.clone();
    tokio::task::spawn_blocking(move || {
        let library = library_files(&directories.content_library_dir);
        let used = used_downloads(&folders, &library, |path| {
            let summary = mod_metadata_manager.get_path(path);
            summary
                .extra
                .modpack_files()
                .map(|files| files.iter().map(|file| file.hash).collect())
                .unwrap_or_default()
        });
        let sources = mod_metadata_manager.read_content_sources();
        let mut unused = Vec::new();
        for (hash, path, metadata) in library {
            // The library can hold the only copy of a file that came from this computer.
            let from_here = sources.get(&hash) == ContentSource::Manual || sources.is_linked(&hash);
            if !used.contains(&hash) && !from_here && is_older(&metadata, MIN_AGE) {
                unused.push(Unused {
                    kind: UnusedKind::Downloads,
                    path,
                    size: metadata.len(),
                });
            }
        }
        drop(sources);

        if let Some(needed) = &needed {
            find_game_files(&directories, needed, &mut unused);
        }

        for entry in entries(&directories.temp_dir) {
            // Pandora only makes this one when it starts.
            if entry.file_name().to_string_lossy().starts_with("LaunchWrapper") {
                continue;
            }
            if entry.metadata().is_ok_and(|metadata| is_older(&metadata, MIN_AGE_TEMPORARY)) {
                unused.push(Unused {
                    kind: UnusedKind::Temporary,
                    size: size_of(&entry.path()),
                    path: entry.path(),
                });
            }
        }
        (unused, needed.is_none())
    })
    .await
    .unwrap_or_default()
}

/// What the Minecraft versions need to run.
struct Needed {
    versions: FxHashSet<Ustr>,
    assets: FxHashSet<Ustr>,
    java: FxHashSet<Ustr>,
}

/// `None` if one of the versions can't be looked up, because it would seem to need nothing.
async fn needed_by(backend: &BackendState, versions: &FxHashSet<Ustr>) -> Option<Needed> {
    let manifest = backend.meta.fetch(MinecraftVersionManifestMetadataItem).await.ok()?;
    let mut needed = Needed {
        versions: versions.clone(),
        assets: Default::default(),
        java: Default::default(),
    };
    for version in versions {
        let link = manifest.versions.iter().find(|link| link.id == *version)?;
        let info = backend.meta.fetch(MinecraftVersionMetadataItem(link)).await.ok()?;
        needed
            .java
            .insert(info.java_version.as_ref().map_or_else(|| "jre-legacy".into(), |java| java.component));
        let index = backend
            .meta
            .fetch(AssetsIndexMetadataItem {
                url: info.asset_index.url,
                cache: backend.directories.assets_index_dir.join(format!("{}.json", info.assets)).into(),
                hash: info.asset_index.sha1,
            })
            .await
            .ok()?;
        needed.assets.extend(index.objects.values().map(|asset| asset.hash));
    }
    Some(needed)
}

fn find_game_files(directories: &LauncherDirectories, needed: &Needed, unused: &mut Vec<Unused>) {
    for folder in entries(&directories.assets_objects_dir) {
        for asset in entries(&folder.path()) {
            let is_needed = asset.file_name().to_str().is_none_or(|name| needed.assets.contains(&Ustr::from(name)));
            if let Ok(metadata) = asset.metadata()
                && !is_needed
                && metadata.is_file()
                && is_older(&metadata, MIN_AGE)
            {
                unused.push(Unused {
                    kind: UnusedKind::Game,
                    path: asset.path(),
                    size: metadata.len(),
                });
            }
        }
    }
    let mut folder = |kind, entry: std::fs::DirEntry, needed: &FxHashSet<Ustr>| {
        let is_needed = entry.file_name().to_str().is_none_or(|name| needed.contains(&Ustr::from(name)));
        if !is_needed && entry.metadata().is_ok_and(|metadata| is_older(&metadata, MIN_AGE)) {
            unused.push(Unused {
                kind,
                size: size_of(&entry.path()),
                path: entry.path(),
            });
        }
    };
    for version in entries(&directories.libraries_dir.join("net").join("minecraft")) {
        // Forge keeps other things in this folder too.
        let name = version.file_name();
        if version.path().join(format!("minecraft-client-{}.jar", name.to_string_lossy())).is_file() {
            folder(UnusedKind::Game, version, &needed.versions);
        }
    }
    for java in entries(&directories.runtime_base_dir) {
        folder(UnusedKind::Java, java, &needed.java);
    }
}

/// The files of the content library. Their names are the SHA-1 of what's in them.
pub fn library_files(library: &Path) -> Vec<(Hash, PathBuf, Metadata)> {
    let mut files = Vec::new();
    for file in entries(library).flat_map(|folder| entries(&folder.path())) {
        let path = file.path();
        let mut hash = Hash::default();
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
            && hex::decode_to_slice(stem, &mut hash).is_ok()
            && let Ok(metadata) = file.metadata()
        {
            files.push((hash, path, metadata));
        }
    }
    files
}

/// The hashes of the files in the library that are in one of the `.minecraft` folders too, or in a
/// modpack there. `modpack_files` returns what a modpack downloads.
pub fn used_downloads(
    folders: &[PathBuf],
    library: &[(Hash, PathBuf, Metadata)],
    modpack_files: impl Fn(&Path) -> Vec<Hash>,
) -> FxHashSet<Hash> {
    let sizes: FxHashSet<u64> = library.iter().map(|(_, _, metadata)| metadata.len()).collect();
    let mut used = FxHashSet::default();
    for folder in folders
        .iter()
        .flat_map(|folder| ["mods", "resourcepacks", "shaderpacks"].map(|name| folder.join(name)))
    {
        for file in walkdir::WalkDir::new(folder)
            .follow_root_links(true)
            .into_iter()
            .flatten()
            .filter(|file| file.file_type().is_file())
        {
            let name = file.file_name().to_string_lossy();
            let name = name.strip_suffix(".disabled").unwrap_or(&name);
            if name.ends_with(".mrpack") || name.ends_with(".zip") {
                used.extend(modpack_files(file.path()));
            }
            // Only a file of the same size can be the same file.
            if file.metadata().is_ok_and(|metadata| sizes.contains(&metadata.len()))
                && let Ok(hash) = hash_of(file.path())
            {
                used.insert(hash);
            }
        }
    }
    used
}

fn hash_of(path: &Path) -> io::Result<Hash> {
    let mut hasher = Sha1::new();
    io::copy(&mut std::fs::File::open(path)?, &mut hasher)?;
    Ok(hasher.finalize().into())
}

fn is_older(metadata: &Metadata, age: Duration) -> bool {
    metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|since| since > age)
}

fn size_of(path: &Path) -> u64 {
    walkdir::WalkDir::new(path)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .filter(Metadata::is_file)
        .map(|metadata| metadata.len())
        .sum()
}

pub fn entries(folder: &Path) -> impl Iterator<Item = std::fs::DirEntry> + use<> {
    std::fs::read_dir(folder).into_iter().flatten().flatten()
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{File, FileTimes},
        path::{Path, PathBuf},
        time::{Duration, SystemTime},
    };

    use bridge::unused_files::UnusedKind;

    use super::*;
    use crate::world_scan::tests::TempDir;

    fn write(path: PathBuf, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        make_old(&path);
    }

    fn make_old(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(3 * 24 * 60 * 60);
        let mut options = File::options();
        #[cfg(not(windows))]
        options.read(true);
        // The right to change the time, and FILE_FLAG_BACKUP_SEMANTICS to open folders too.
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::custom_flags(
            std::os::windows::fs::OpenOptionsExt::access_mode(&mut options, 0x100),
            0x0200_0000,
        );
        options.open(path).unwrap().set_times(FileTimes::new().set_modified(old)).unwrap();
    }

    fn in_library(library: &Path, content: &str) -> Hash {
        let hash: Hash = Sha1::digest(content).into();
        let name = hex::encode(hash);
        write(library.join(&name[..2]).join(format!("{name}.jar")), content);
        hash
    }

    #[test]
    fn keeps_downloads_that_an_instance_or_its_modpack_has() {
        let dir = TempDir::new(line!());
        let library = dir.path().join("library");
        let [in_mods, turned_off, in_pack, unused] =
            ["one", "two", "three", "four"].map(|content| in_library(&library, content));
        write(library.join("ab").join("not a hash.jar"), "five");

        let minecraft = dir.path().join(".minecraft");
        write(minecraft.join("mods/a.jar"), "one");
        write(minecraft.join("mods/group/b.jar.disabled"), "two");
        write(minecraft.join("mods/pack.mrpack.disabled"), "a pack");
        write(minecraft.join("mods/other.jar"), "none");

        let files = library_files(&library);
        assert_eq!(files.len(), 4);
        let used = used_downloads(&[minecraft], &files, |path| {
            assert!(path.ends_with("pack.mrpack.disabled"));
            vec![in_pack]
        });
        assert!([in_mods, turned_off, in_pack].iter().all(|hash| used.contains(hash)));
        assert!(!used.contains(&unused));
    }

    #[test]
    fn finds_game_files_of_versions_without_an_instance() {
        let dir = TempDir::new(line!());
        let directories = LauncherDirectories::new(dir.path().into());
        write(directories.assets_objects_dir.join("aa/aa11"), "needed");
        write(directories.assets_objects_dir.join("bb/bb22"), "sound");
        let minecraft = directories.libraries_dir.join("net/minecraft");
        for (path, content) in [
            ("1.21/minecraft-client-1.21.jar", "needed"),
            ("1.8/minecraft-client-1.8.jar", "client"),
            ("client/1.20/forge.jar", "forge"),
        ] {
            write(minecraft.join(path), content);
        }
        write(directories.runtime_base_dir.join("java-21/linux/java"), "needed");
        write(directories.runtime_base_dir.join("java-8/linux/java"), "java 8");
        for folder in [
            minecraft.join("1.21"),
            minecraft.join("1.8"),
            directories.runtime_base_dir.join("java-21"),
            directories.runtime_base_dir.join("java-8"),
        ] {
            make_old(&folder);
        }
        // Just downloaded, maybe for an instance that is being made.
        std::fs::write(directories.assets_objects_dir.join("bb/bb33"), "new").unwrap();

        let set = |name: &str| [Ustr::from(name)].into_iter().collect();
        let needed = Needed {
            versions: set("1.21"),
            assets: set("aa11"),
            java: set("java-21"),
        };
        let mut unused = Vec::new();
        find_game_files(&directories, &needed, &mut unused);
        let mut found: Vec<_> = unused
            .iter()
            .map(|unused| {
                (
                    unused.path.strip_prefix(dir.path()).unwrap().to_str().unwrap().replace('\\', "/"),
                    unused.size,
                )
            })
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                ("assets/objects/bb/bb22".into(), 5),
                ("libraries/net/minecraft/1.8".into(), 6),
                ("runtime/java-8".into(), 6),
            ]
        );
        assert!(unused.iter().filter(|unused| unused.kind == UnusedKind::Java).count() == 1);
    }
}
