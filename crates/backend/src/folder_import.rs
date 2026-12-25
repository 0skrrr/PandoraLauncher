//! Makes an instance from any Minecraft folder: the one of the official launcher, an instance
//! of another launcher, or a loose `.minecraft`. The folder itself is only read.

use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use bridge::{
    folder_import::FoundFolder,
    modal_action::{ModalAction, ProgressTrackerFinishType},
};
use schema::{instance::InstanceConfiguration, loader::Loader};
use serde::Deserialize;
use walkdir::WalkDir;
use zip::ZipArchive;

use crate::{BackendState, launcher_import};

/// One of these is in every folder that Minecraft ran in.
const SIGNS: [&str; 6] = [
    "options.txt",
    "saves",
    "mods",
    "resourcepacks",
    "minecraftinstance.json",
    "launcher_profiles.json",
];
/// What launchers keep in the folder. Pandora has its own.
const LAUNCHER_FILES: [&str; 8] = [
    "assets",
    "libraries",
    "versions",
    "runtime",
    "bin",
    "webcache2",
    "minecraftinstance.json",
    "profileImage",
];

/// Looks at a folder. `None` if there's no Minecraft in it.
pub fn find(folder: &Path) -> Option<FoundFolder> {
    let is_minecraft = |folder: &Path| SIGNS.iter().any(|sign| folder.join(sign).exists());
    let inside = [folder.join(".minecraft"), folder.join("minecraft")];
    let minecraft = inside
        .into_iter()
        .find(|folder| is_minecraft(folder))
        .or_else(|| is_minecraft(folder).then(|| folder.to_path_buf()))?;

    // Launchers keep their settings of an instance next to the folder that Minecraft uses, or in it.
    let parent = minecraft
        .parent()
        .filter(|_| minecraft.ends_with(".minecraft") || minecraft.ends_with("minecraft"));
    let known = parent
        .into_iter()
        .chain([&*minecraft])
        .find_map(|folder| Some((folder, known_configuration(folder)?)));
    let (instance, configuration) = match known {
        Some((instance, configuration)) => (Some(instance), configuration),
        None => (None, guess_configuration(&minecraft)),
    };

    let named = instance
        .unwrap_or(folder)
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    let name = if matches!(&*named, ".minecraft" | "minecraft" | "") {
        "Minecraft".into()
    } else {
        named.into_owned()
    };
    let count = |folder: &str, is_one: &dyn Fn(&Path) -> bool| {
        std::fs::read_dir(minecraft.join(folder))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| is_one(&entry.path()))
            .count()
    };
    Some(FoundFolder {
        mods: count("mods", &is_jar),
        worlds: count("saves", &|world| world.join("level.dat").is_file()),
        size: to_copy(&minecraft).ok()?.iter().map(|path| size_of(path)).sum(),
        icon: instance.map(|instance| instance.join("icon.png")).filter(|icon| icon.is_file()),
        name,
        configuration,
        minecraft,
    })
}

fn is_jar(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "jar")
}

fn known_configuration(instance: &Path) -> Option<InstanceConfiguration> {
    if let Ok(info) = std::fs::read(instance.join("info_v1.json")) {
        return serde_json::from_slice(&info).ok();
    }
    let curseforge = instance.join("minecraftinstance.json");
    if curseforge.is_file() {
        return launcher_import::try_load_from_curseforge(&curseforge);
    }
    launcher_import::try_load_from_other_launcher_formats(instance)
}

fn guess_configuration(minecraft: &Path) -> InstanceConfiguration {
    let log = std::fs::read(minecraft.join("logs/latest.log"))
        .ok()
        .and_then(|log| from_log(&String::from_utf8_lossy(&log)));
    let (version, loader) = log
        .or_else(|| from_launcher_profiles(minecraft))
        .unwrap_or_else(|| (from_newest_world(minecraft).unwrap_or_default(), from_mods(&minecraft.join("mods"))));
    InstanceConfiguration::new(version.into(), loader)
}

/// Mod loaders write the version in the log when the game starts.
fn from_log(log: &str) -> Option<(String, Loader)> {
    log.lines().find_map(|line| {
        if let Some((_, rest)) = line.split_once(" Loading Minecraft ") {
            let (version, loader) = rest.split_once(" with ")?;
            return (loader.starts_with("Fabric") || loader.starts_with("Quilt"))
                .then(|| (version.into(), Loader::Fabric));
        }
        let (_, rest) = line.split_once("--fml.mcVersion, ")?;
        let version = rest.split([',', ']']).next()?;
        Some((
            version.into(),
            if line.to_lowercase().contains("neoforge") {
                Loader::NeoForge
            } else {
                Loader::Forge
            },
        ))
    })
}

/// The version that was played last in the official launcher.
fn from_launcher_profiles(minecraft: &Path) -> Option<(String, Loader)> {
    #[derive(Deserialize)]
    struct Profiles {
        profiles: std::collections::HashMap<String, Profile>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Profile {
        #[serde(default)]
        last_used: String,
        last_version_id: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Version {
        inherits_from: Option<String>,
    }

    let profiles: Profiles =
        serde_json::from_slice(&std::fs::read(minecraft.join("launcher_profiles.json")).ok()?).ok()?;
    let id = profiles
        .profiles
        .into_values()
        .max_by(|a, b| a.last_used.cmp(&b.last_used))?
        .last_version_id;
    // Fails for "latest-release", which doesn't say what the version was.
    let version: Version =
        serde_json::from_slice(&std::fs::read(minecraft.join("versions").join(&id).join(format!("{id}.json"))).ok()?)
            .ok()?;
    let loader = match id.to_lowercase() {
        id if id.contains("neoforge") => Loader::NeoForge,
        id if id.contains("forge") => Loader::Forge,
        id if id.contains("fabric") || id.contains("quilt") => Loader::Fabric,
        _ => Loader::Vanilla,
    };
    Some((version.inherits_from.unwrap_or(id), loader))
}

fn from_newest_world(minecraft: &Path) -> Option<String> {
    let levels = std::fs::read_dir(minecraft.join("saves"))
        .ok()?
        .flatten()
        .map(|world| world.path().join("level.dat"));
    let (_, newest) = levels.filter_map(|level| Some((level.metadata().ok()?.modified().ok()?, level))).max()?;
    let mut nbt = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(newest).ok()?)
        .read_to_end(&mut nbt)
        .ok()?;
    let nbt = nbt::decode::read_named(&mut nbt.as_slice()).ok()?;
    nbt.as_compound()?
        .find_compound("Data")?
        .find_compound("Version")?
        .find_string("Name")
        .cloned()
}

/// The loader that most mods are for.
fn from_mods(mods: &Path) -> Loader {
    let files = [
        ("fabric.mod.json", Loader::Fabric),
        ("META-INF/neoforge.mods.toml", Loader::NeoForge),
        ("META-INF/mods.toml", Loader::Forge),
    ];
    let mut counts = [0; 3];
    for entry in std::fs::read_dir(mods)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_jar(&entry.path()))
    {
        let Some(jar) = std::fs::File::open(entry.path())
            .ok()
            .and_then(|jar| ZipArchive::new(io::BufReader::new(jar)).ok())
        else {
            continue;
        };
        for (count, (file, _)) in counts.iter_mut().zip(files) {
            *count += usize::from(jar.index_for_name(file).is_some());
        }
    }
    let most = counts.iter().copied().max().unwrap_or_default();
    files
        .into_iter()
        .zip(counts)
        .find(|(_, count)| *count == most && most > 0)
        .map_or(Loader::Vanilla, |((_, loader), _)| loader)
}

/// The files and folders in a Minecraft folder that belong to the instance.
fn to_copy(minecraft: &Path) -> io::Result<Vec<PathBuf>> {
    let paths = std::fs::read_dir(minecraft)?
        .map(|entry| Ok(entry?.path()))
        .collect::<io::Result<Vec<_>>>()?;
    Ok(paths
        .into_iter()
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            !LAUNCHER_FILES.contains(&&*name) && !name.starts_with("launcher_")
        })
        .collect())
}

fn size_of(path: &Path) -> u64 {
    walk(path)
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .sum()
}

/// Everything in a file or folder, with what's behind links. A link that leads nowhere or back to a
/// folder above it is left out.
fn walk(path: &Path) -> impl Iterator<Item = io::Result<walkdir::DirEntry>> {
    let leads_up = |link: &Path| {
        let (target, folder) = (link.canonicalize().ok(), link.parent().and_then(|folder| folder.canonicalize().ok()));
        target.zip(folder).is_some_and(|(target, folder)| folder.starts_with(target))
    };
    WalkDir::new(path)
        .follow_links(true)
        .into_iter()
        .filter_entry(move |entry| !entry.path_is_symlink() || !leads_up(entry.path()))
        .filter_map(|entry| match entry {
            Ok(entry) => Some(Ok(entry)),
            Err(err)
                if err.loop_ancestor().is_some()
                    || err.path().is_some_and(|path| path.is_symlink() && !path.exists()) =>
            {
                None
            },
            Err(err) => Some(Err(err.into())),
        })
}

/// Copies the folder into a new instance called `folder.name`.
pub async fn import(backend: Arc<BackendState>, folder: FoundFolder, modal_action: ModalAction) {
    let tracker = modal_action.push_tracker(format!("Importing {}", folder.name).into());
    tracker.set_total(folder.size as usize);
    let instance = backend.directories.instances_dir.join(&folder.name);
    let progress = tracker.clone();
    let result =
        tokio::task::spawn_blocking(move || copy(&folder, &instance, &|copied| progress.set_count(copied as usize)))
            .await;
    match result.map_err(io::Error::other).flatten() {
        Ok(()) => {
            tracker.set_finished(ProgressTrackerFinishType::Normal);
            modal_action.set_finished();
        },
        Err(error) => {
            tracker.set_finished(ProgressTrackerFinishType::Error);
            modal_action.set_finished_with_error(error.to_string().into());
        },
    }
}

fn copy(folder: &FoundFolder, instance: &Path, progress: &dyn Fn(u64)) -> io::Result<()> {
    let is_name = crate::fs::is_single_component_path_str(&folder.name);
    if !is_name
        || !sanitize_filename::is_sanitized_with_options(
            &folder.name,
            sanitize_filename::OptionsForCheck {
                windows: true,
                ..Default::default()
            },
        )
    {
        return Err(io::Error::other("An instance can't have this name"));
    }
    std::fs::create_dir(instance).map_err(|error| match error.kind() {
        io::ErrorKind::AlreadyExists => io::Error::other("There is an instance with this name already"),
        _ => error,
    })?;
    // Without `info_v1.json` it isn't an instance yet, so half of a copy never shows up.
    copy_files(folder, instance, progress).inspect_err(|_| _ = std::fs::remove_dir_all(instance))
}

fn copy_files(folder: &FoundFolder, instance: &Path, progress: &dyn Fn(u64)) -> io::Result<()> {
    let minecraft = instance.join(".minecraft");
    std::fs::create_dir(&minecraft)?;
    let mut done = 0;
    for path in to_copy(&folder.minecraft)? {
        // Links are copied as what they lead to, or the new instance would change the old one's files.
        for entry in walk(&path) {
            let entry = entry?;
            let to = minecraft.join(entry.path().strip_prefix(&folder.minecraft).map_err(io::Error::other)?);
            if entry.file_type().is_dir() {
                std::fs::create_dir(&to)?;
            } else if entry.file_type().is_file() {
                done += std::fs::copy(entry.path(), &to)?;
                progress(done);
            }
        }
    }
    if let Some(icon) = &folder.icon {
        std::fs::copy(icon, instance.join("icon.png"))?;
    }
    // An instance of Pandora can be the one that new instances copy, but there's only one.
    let configuration = InstanceConfiguration {
        default_for_new: false,
        ..folder.configuration.clone()
    };
    crate::fs::write_safe(&instance.join("info_v1.json"), &serde_json::to_vec(&configuration)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world_scan::tests::TempDir;

    fn write(path: PathBuf, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn reads_logs() {
        let guess = |line: &str| from_log(&format!("[10:00:00] [main/INFO]: Hello\n{line}\n"));
        assert_eq!(
            guess("[10:00:00] [main/INFO]: Loading Minecraft 1.21.4 with Fabric Loader 0.16.9"),
            Some(("1.21.4".into(), Loader::Fabric))
        );
        assert_eq!(
            guess(
                "[main/INFO]: ModLauncher running: args [--username, A, --fml.forgeVersion, 47.2.0, --fml.mcVersion, 1.20.1, --fml.mcpVersion, 1]"
            ),
            Some(("1.20.1".into(), Loader::Forge))
        );
        assert_eq!(
            guess("[main/INFO]: ModLauncher running: args [--fml.neoForgeVersion, 21.1.72, --fml.mcVersion, 1.21.1]"),
            Some(("1.21.1".into(), Loader::NeoForge))
        );
        assert_eq!(guess("Loading"), None);
    }

    #[cfg(unix)]
    #[test]
    fn copies_what_is_behind_links() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new(line!());
        let minecraft = temp.path().join("old/.minecraft");
        write(minecraft.join("options.txt"), "fov:1");
        write(temp.path().join("old/worlds/World/level.dat"), "abc");
        write(temp.path().join("old/mods/a.jar"), "jar");
        std::fs::create_dir(minecraft.join("mods")).unwrap();
        symlink("../worlds", minecraft.join("saves")).unwrap();
        symlink("../../mods/a.jar", minecraft.join("mods/a.jar")).unwrap();
        symlink("nowhere", minecraft.join("mods/gone.jar")).unwrap();
        symlink("..", minecraft.join("mods/loop")).unwrap();

        let mut found = find(&minecraft).unwrap();
        found.configuration.default_for_new = true;
        assert_eq!(found.size, 11);
        let instance = temp.path().join("Copy");
        copy(&found, &instance, &|_| {}).unwrap();
        let copied = instance.join(".minecraft");
        std::fs::write(copied.join("saves/World/level.dat"), "new").unwrap();
        std::fs::write(copied.join("mods/a.jar"), "new").unwrap();
        assert_eq!(std::fs::read_to_string(minecraft.join("saves/World/level.dat")).unwrap(), "abc");
        assert_eq!(std::fs::read_to_string(minecraft.join("mods/a.jar")).unwrap(), "jar");
        assert!(!copied.join("mods/gone.jar").is_symlink() && !copied.join("mods/loop").exists());
        assert!(!find(&instance).unwrap().configuration.default_for_new);
    }

    #[test]
    fn imports_the_official_launcher() {
        let temp = TempDir::new(line!());
        let minecraft = temp.path().join(".minecraft");
        write(minecraft.join("options.txt"), "fov:1");
        write(minecraft.join("mods/a.jar"), "");
        write(minecraft.join("saves/World/level.dat"), "abc");
        write(minecraft.join("assets/big"), "0123456789");
        write(minecraft.join("launcher_accounts.json"), "secret");
        write(
            minecraft.join("versions/neoforge-21.4.1/neoforge-21.4.1.json"),
            r#"{"inheritsFrom": "1.21.4"}"#,
        );
        write(
            minecraft.join("launcher_profiles.json"),
            r#"{"profiles": {"a": {"lastUsed": "2026-01-01T00:00:00Z", "lastVersionId": "1.8.9"}, "b": {"lastUsed": "2026-12-01T00:00:00Z", "lastVersionId": "neoforge-21.4.1"}, "c": {"lastVersionId": "latest-release"}}}"#,
        );

        let mut found = find(&minecraft).unwrap();
        assert_eq!((&*found.name, found.mods, found.worlds, found.size), ("Minecraft", 1, 1, 8));
        assert_eq!(
            (&*found.configuration.minecraft_version, found.configuration.loader),
            ("1.21.4", Loader::NeoForge)
        );

        let instance = temp.path().join("Copy");
        copy(&found, &instance, &|_| {}).unwrap();
        assert_eq!(std::fs::read_to_string(instance.join(".minecraft/saves/World/level.dat")).unwrap(), "abc");
        assert!(
            !instance.join(".minecraft/launcher_accounts.json").exists()
                && !instance.join(".minecraft/assets").exists()
        );
        assert!(minecraft.join("assets/big").exists());

        // It's an instance of Pandora now, so nothing has to be guessed.
        let again = find(&instance).unwrap();
        assert_eq!((&*again.name, &*again.configuration.minecraft_version), ("Copy", "1.21.4"));
        assert!(copy(&found, &instance, &|_| {}).is_err());
        assert!(instance.join("info_v1.json").exists());
        found.name = "../Copy2".into();
        assert!(copy(&found, &temp.path().join("Copy2"), &|_| {}).is_err());
        assert!(find(temp.path()).is_some());
        assert!(find(&minecraft.join("saves")).is_none());
    }
}
