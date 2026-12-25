//! Sharing an instance as one `.mrpack` file that others follow.
//!
//! The owner saves the pack to a shared folder or uploads it. An instance that follows it has the
//! pack in its mods folder, like any modpack, and gets the new one before it launches. Mods and
//! settings that the player added or changed are theirs, so they stay.

use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use bridge::{
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
    instance::{ContentFolder, ContentSummary, ContentType, InstanceContentSummary, InstanceID, InstancePath},
    message::{
        EmbeddedOrRaw, ExportCurseforgeOptions, ExportFormat, ExportModrinthOptions, ExportOptions, MessageToFrontend,
    },
    modal_action::{ModalAction, ProgressTrackerFinishType},
    safe_path::SafePath,
    shared_pack::SharedPack,
};
use reqwest::{
    StatusCode, Url,
    header::{ETAG, IF_NONE_MATCH},
};
use schema::{
    content::{ContentInstallReason, ContentSource},
    loader::Loader,
};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use ustr::Ustr;

use crate::{BackendState, cloud_sync::SYNC_LOCK, fs::FolderChanges, instance::Instance, packwiz::PackwizRoot};

/// In the folder of the instance.
const FILE: &str = "shared_pack.json";
/// In the mods folder of an instance that follows a pack.
const PACK: &str = "shared-pack.mrpack";
/// The folders of `.minecraft` that are shared. The rest is personal, such as worlds and servers.
const SHARED_FOLDERS: &[&str] = &[
    "mods",
    "resourcepacks",
    "shaderpacks",
    "config",
    "defaultconfigs",
    "kubejs",
];
/// A server that doesn't answer for this long doesn't keep anyone from playing.
pub const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    follows: Option<Follows>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_to: Option<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Follows {
    source: Arc<str>,
    /// The last pack that came from there. After undoing an update that isn't the pack in the
    /// mods folder, and the next one is the first to be installed again.
    sha1: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
}

impl State {
    fn read(instance_folder: &Path) -> Self {
        crate::fs::read_json(&instance_folder.join(FILE)).unwrap_or_default()
    }

    fn save(&self, instance_folder: &Path) -> io::Result<()> {
        crate::fs::write_safe(&instance_folder.join(FILE), &serde_json::to_vec(self).map_err(io::Error::other)?)
    }
}

/// A pack that was copied or downloaded to a temporary file.
pub struct Fetched {
    pub path: PathBuf,
    pub sha1: String,
    etag: Option<String>,
}

impl Drop for Fetched {
    fn drop(&mut self) {
        _ = std::fs::remove_file(&self.path);
    }
}

enum Source {
    Link(Url),
    File(PathBuf),
}

impl Source {
    fn parse(source: &str) -> Result<Self, String> {
        let source = source.trim();
        if Path::new(source).is_absolute() {
            return Ok(Self::File(source.into()));
        }
        let url = Url::parse(source).map_err(|_| "This isn't a link or a file")?;
        // Mods are programs, so nobody on the way may change them.
        let is_this_computer = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
        match url.scheme() {
            "https" => Ok(Self::Link(url)),
            "http" if is_this_computer => Ok(Self::Link(url)),
            _ => Err("The link has to start with https://".into()),
        }
    }

    /// Where the files of a packwiz pack are, if this is one. Such a pack is a folder with a `pack.toml`.
    fn packwiz_root(&self) -> Option<PackwizRoot> {
        match self {
            Self::Link(url) if url.path().ends_with("/pack.toml") => Some(PackwizRoot::Link(url.clone())),
            Self::File(file) if file.file_name()? == "pack.toml" => Some(PackwizRoot::Folder(file.parent()?.into())),
            _ => None,
        }
    }
}

/// Gets the pack, or `None` if it's still the `known` one.
async fn fetch(
    backend: &BackendState,
    source: &str,
    known: Option<&Follows>,
    modal_action: &ModalAction,
) -> Result<Option<Fetched>, String> {
    let temp_dir = &backend.directories.temp_dir;
    std::fs::create_dir_all(temp_dir).map_err(|err| err.to_string())?;
    let mut fetched = Fetched {
        path: temp_dir.join(format!("{}.mrpack", uuid::Uuid::new_v4())),
        sha1: String::new(),
        etag: None,
    };
    let source = Source::parse(source)?;
    if let Some(root) = source.packwiz_root() {
        return crate::packwiz::fetch(backend, root, fetched, known.map(|known| known.sha1.as_str()), modal_action)
            .await;
    }
    match source {
        Source::File(file) => {
            let path = fetched.path.clone();
            let copy = move || copy_and_hash(&file, &path);
            fetched.sha1 = tokio::task::spawn_blocking(copy)
                .await
                .map_err(|err| err.to_string())?
                .map_err(|err| err.to_string())?;
        },
        Source::Link(url) => {
            let client = if url.scheme() == "https" {
                backend.http_client_provider.https_only()
            } else {
                backend.http_client_provider.redirecting()
            };
            let mut request = client.get(url);
            if let Some(etag) = known.and_then(|known| known.etag.as_deref()) {
                request = request.header(IF_NONE_MATCH, etag);
            }
            let no_answer = |_| "The server doesn't answer".to_string();
            let mut response = tokio::time::timeout(TIMEOUT, request.send())
                .await
                .map_err(no_answer)?
                .map_err(|_| "The server can't be reached")?;
            if response.status() == StatusCode::NOT_MODIFIED {
                return Ok(None);
            }
            if !response.status().is_success() {
                return Err(format!("The server answered {}", response.status()));
            }
            fetched.etag = response.headers().get(ETAG).and_then(|etag| etag.to_str().ok()).map(str::to_string);

            let tracker = modal_action.push_tracker("Downloading the pack".into());
            tracker.set_total(response.content_length().unwrap_or(0) as usize);
            let mut file = std::fs::File::create(&fetched.path).map_err(|err| err.to_string())?;
            let mut hasher = Sha1::new();
            while let Some(chunk) = tokio::time::timeout(TIMEOUT, response.chunk())
                .await
                .map_err(no_answer)?
                .map_err(|err| err.without_url().to_string())?
            {
                hasher.update(&chunk);
                file.write_all(&chunk).map_err(|err| err.to_string())?;
                tracker.add_count(chunk.len());
            }
            fetched.sha1 = hex::encode(hasher.finalize());
            tracker.set_finished(ProgressTrackerFinishType::Normal);
        },
    }
    Ok(known.is_none_or(|known| known.sha1 != fetched.sha1).then_some(fetched))
}

fn copy_and_hash(from: &Path, to: &Path) -> io::Result<String> {
    let (mut from, mut to) = (std::fs::File::open(from)?, std::fs::File::create(to)?);
    let mut hasher = Sha1::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let read = from.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
        to.write_all(&buffer[..read])?;
    }
}

struct Pack {
    summary: Arc<ContentSummary>,
    minecraft_version: Ustr,
    loader: Loader,
}

fn read_pack(backend: &BackendState, path: &Path) -> Result<Pack, String> {
    let summary = backend.mod_metadata_manager.get_path(path);
    let ContentType::ModrinthModpack { dependencies, .. } = &summary.extra else {
        return Err("This isn't a pack (.mrpack, or pack.toml from packwiz). A link has to lead to the file itself, not to a page with a download button.".into());
    };
    let minecraft_version = dependencies
        .get("minecraft")
        .ok_or("The pack doesn't say which Minecraft version it's for")?;
    let loader = [
        ("fabric-loader", Loader::Fabric),
        ("neoforge", Loader::NeoForge),
        ("forge", Loader::Forge),
    ]
    .into_iter()
    .find(|(name, _)| dependencies.contains_key(*name))
    .map_or(Loader::Vanilla, |(_, loader)| loader);
    Ok(Pack {
        minecraft_version: Ustr::from(minecraft_version),
        loader,
        summary: summary.clone(),
    })
}

/// Makes an instance that follows the pack at `source`.
pub async fn follow(backend: Arc<BackendState>, source: Arc<str>, modal_action: ModalAction) {
    let result = tokio::select! {
        result = try_follow(&backend, source, &modal_action) => result,
        _ = modal_action.request_cancel.cancelled() => Ok(()),
    };
    if let Err(err) = result {
        modal_action.set_finished_with_error(err.into());
    }
    modal_action.set_finished();
    backend.send.send(MessageToFrontend::Refresh);
}

async fn try_follow(backend: &Arc<BackendState>, source: Arc<str>, modal_action: &ModalAction) -> Result<(), String> {
    let source: Arc<str> = source.trim().into();
    let tracker = modal_action.push_tracker("Getting the pack".into());
    let fetched = fetch(backend, &source, None, modal_action).await?.ok_or("There is no pack")?;
    let pack = read_pack(backend, &fetched.path)?;
    let name = pack
        .summary
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Shared pack");
    let icon = pack.summary.png_icon.clone().map(EmbeddedOrRaw::Raw);
    let folder = backend
        .create_instance_sanitized(name, &pack.minecraft_version, pack.loader, icon)
        .ok_or("Unable to create the instance")?;

    let mods = folder.join(".minecraft").join(ContentFolder::Mods.folder_name());
    std::fs::create_dir_all(&mods)
        .and_then(|()| crate::fs::fastcopy(&fetched.path, &mods.join(PACK), true, false))
        .map_err(|err| err.to_string())?;
    let follows = Follows {
        source,
        sha1: fetched.sha1.clone(),
        etag: fetched.etag.clone(),
    };
    State {
        follows: Some(follows),
        shared_to: None,
    }
    .save(&folder)
    .map_err(|err| err.to_string())?;
    tracker.set_finished(ProgressTrackerFinishType::Normal);
    Ok(())
}

/// Whether the instance follows a pack that the player didn't remove or turn off.
fn follows(backend: &BackendState, id: InstanceID) -> bool {
    let mut instance_state = backend.instance_state.write();
    instance_state.instances.get_mut(id).is_some_and(|instance| {
        let mods = &instance.get_active_content_directories().content_folders[ContentFolder::Mods];
        State::read(&instance.root_path).follows.is_some() && mods.join(PACK).is_file()
    })
}

/// Gets the new version of the pack, if there is one. The game launches either way.
pub async fn update_before_launch(backend: &Arc<BackendState>, id: InstanceID, modal_action: &ModalAction) {
    let is_running = backend
        .instance_state
        .read()
        .instances
        .get(id)
        .is_some_and(|instance| !instance.processes.is_empty());
    if is_running || !follows(backend, id) {
        return;
    }
    let tracker = modal_action.push_tracker("Checking the shared pack".into());
    if let Err(err) = update(backend, id, modal_action).await {
        backend
            .send
            .send_warning(format!("Unable to get the latest shared pack, so this is the one from last time. {err}"));
    }
    tracker.set_finished(ProgressTrackerFinishType::Normal);
}

/// Looks for a new version because the player asked.
pub async fn update_now(backend: Arc<BackendState>, id: InstanceID, modal_action: ModalAction) {
    let in_use = backend.instance_state.read().instances.get(id).is_none_or(crate::mod_search::is_in_use);
    let result = if in_use {
        Err("Close the game first".into())
    } else if !follows(&backend, id) {
        Err("The shared pack isn't in this instance anymore, or it's turned off".into())
    } else {
        let tracker = modal_action.push_tracker("Checking the shared pack".into());
        let result = tokio::select! {
            result = update(&backend, id, &modal_action) => result.map(Some),
            _ = modal_action.request_cancel.cancelled() => Ok(None),
        };
        tracker.set_finished(ProgressTrackerFinishType::from_err(result.is_err()));
        result
    };
    match result {
        Ok(Some(true)) => {},
        Ok(Some(false)) => backend.send.send_info("You have the latest version of the pack"),
        Ok(None) => {},
        Err(err) => modal_action.set_finished_with_error(err.into()),
    }
    modal_action.set_finished();
    backend.send.send(MessageToFrontend::Refresh);
}

/// Whether there was a new version.
async fn update(backend: &Arc<BackendState>, id: InstanceID, modal_action: &ModalAction) -> Result<bool, String> {
    let root = backend
        .instance_state
        .read()
        .instances
        .get(id)
        .map(|instance| instance.root_path.clone())
        .ok_or("The instance is gone")?;
    let mut state = State::read(&root);
    let follows = state.follows.as_mut().ok_or("This instance doesn't follow a pack")?;
    let Some(fetched) = fetch(backend, &follows.source, Some(follows), modal_action).await? else {
        return Ok(false);
    };
    let pack = read_pack(backend, &fetched.path)?;
    let _guard = SYNC_LOCK.lock().await;
    install(backend, id, &fetched, &pack, modal_action).await?;
    follows.sha1 = fetched.sha1.clone();
    follows.etag = fetched.etag.clone();
    state.save(&root).map_err(|err| err.to_string())?;
    backend
        .send
        .send_success(format!("{} is updated", pack.summary.name.as_deref().unwrap_or("The shared pack")));
    Ok(true)
}

async fn install(
    backend: &Arc<BackendState>,
    id: InstanceID,
    fetched: &Fetched,
    pack: &Pack,
    modal_action: &ModalAction,
) -> Result<(), String> {
    let (version, worlds, path) = {
        let mut instance_state = backend.instance_state.write();
        let instance = instance_state.instances.get_mut(id).ok_or("The instance is gone")?;
        let path = instance.get_active_content_directories().content_folders[ContentFolder::Mods].join(PACK);
        (instance.configuration.get().minecraft_version, crate::worlds::all(instance), path)
    };
    // Worlds can't go back after a newer Minecraft opened them.
    if version != pack.minecraft_version && !worlds.is_empty() {
        let tracker = modal_action.push_tracker(
            format!("Backing up worlds, because the pack moves to Minecraft {}", pack.minecraft_version).into(),
        );
        tracker.set_total(worlds.len());
        for world in worlds {
            tokio::task::spawn_blocking(move || world.back_up())
                .await
                .map_err(|err| err.to_string())?
                .map_err(|err| format!("A world can't be backed up: {err}"))?;
            tracker.add_count(1);
        }
        tracker.set_finished(ProgressTrackerFinishType::Normal);
    } else if !worlds.is_empty() && backend.config.lock().get().back_up_worlds {
        crate::worlds::back_up_changed(worlds, modal_action).await?;
    }

    // Which of the pack's mods are turned off is in a file named after the pack.
    let old = backend.mod_metadata_manager.get_path(&path);
    if let Some(old) = crate::fs::pandora_aux_path(&old.id, &old.name, &path)
        && let Some(new) = crate::fs::pandora_aux_path(&pack.summary.id, &pack.summary.name, &path)
        && old != new
        && old.exists()
    {
        std::fs::rename(old, new).map_err(|err| err.to_string())?;
    }

    let pack_path = SafePath::new(PACK).unwrap();
    let place = InstancePath::InContentFolder {
        folder: ContentFolder::Mods,
        path: pack_path.clone(),
    };
    let install = ContentInstall {
        target: InstallTarget::Instance(id),
        loader: pack.loader,
        minecraft_version: pack.minecraft_version,
        files: [ContentInstallFile {
            replace_old: Some(place.clone()),
            path: ContentInstallPath::from(place),
            download: ContentDownload::File {
                path: fetched.path.clone(),
            },
            content_source: ContentSource::Manual,
            reason: ContentInstallReason::Update,
        }]
        .into(),
    };
    let undo = crate::undo_update::before_update(backend, id, std::slice::from_ref(&install));
    // An error in here must not end the launch.
    let installing = ModalAction::default();
    backend.install_content(install, installing.clone()).await;
    crate::undo_update::after_update(backend, id, undo);
    if let Some(err) = installing.get_error_message() {
        return Err(err.to_string());
    }

    let mut instance_state = backend.instance_state.write();
    let instance = instance_state.instances.get_mut(id).ok_or("The instance is gone")?;
    let configuration = instance.configuration.get();
    if configuration.minecraft_version != pack.minecraft_version || configuration.loader != pack.loader {
        instance.configuration.modify(|configuration| {
            configuration.minecraft_version = pack.minecraft_version;
            configuration.loader = pack.loader;
            configuration.preferred_loader_version = None;
        });
        backend.send.send(instance.create_modify_message());
    }
    // The launch continues right away, before the file watcher notices.
    instance.mark_content_dirty(backend, ContentFolder::Mods, FolderChanges::single(pack_path), false);
    Ok(())
}

pub fn load(backend: &BackendState, id: InstanceID) -> SharedPack {
    let instance_state = backend.instance_state.read();
    let state = instance_state
        .instances
        .get(id)
        .map(|instance| State::read(&instance.root_path))
        .unwrap_or_default();
    SharedPack {
        follows: state.follows.map(|follows| follows.source),
        shared_to: state.shared_to,
    }
}

/// The pack stays in the instance, and no longer changes.
pub fn unfollow(backend: &BackendState, id: InstanceID) {
    let instance_state = backend.instance_state.read();
    let Some(instance) = instance_state.instances.get(id) else {
        return;
    };
    let state = State {
        follows: None,
        ..State::read(&instance.root_path)
    };
    if let Err(err) = state.save(&instance.root_path) {
        backend.send.send_error(format!("Unable to stop following the pack: {err}"));
    }
}

/// Saves the instance as a pack for others to follow.
pub async fn share(backend: Arc<BackendState>, id: InstanceID, to: PathBuf, modal_action: ModalAction) {
    if let Err(err) = try_share(&backend, id, to, &modal_action).await {
        modal_action.set_finished_with_error(err.into());
    }
    modal_action.set_finished();
}

async fn try_share(
    backend: &Arc<BackendState>,
    id: InstanceID,
    to: PathBuf,
    modal_action: &ModalAction,
) -> Result<(), String> {
    let (root, name) = {
        let instance_state = backend.instance_state.read();
        let instance = instance_state.instances.get(id).ok_or("The instance is gone")?;
        if crate::mod_search::is_in_use(instance) {
            return Err("Close the game first".into());
        }
        if crate::mod_search::is_searching(instance) {
            return Err("Pandora is looking for a broken mod in this instance, so some mods are off. Finish or stop that first.".into());
        }
        (instance.root_path.clone(), instance.name)
    };
    let mods = Instance::load_content(backend.clone(), id, ContentFolder::Mods).await.unwrap_or_default();
    no_modpacks(mods.iter())?;

    // Friends see this as the version, so it tells them how new it is.
    let version: Arc<str> = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string().into();
    let name: Arc<str> = name.as_str().into();
    let options = ExportOptions {
        include_saves: false,
        include_mods: true,
        include_resourcepacks: true,
        include_shaders: true,
        include_configs: true,
        include_screenshots: false,
        include_backups: false,
        include_logs: false,
        include_cache: false,
        include_synced: true,
        only_folders: Some(SHARED_FOLDERS),
        modrinth: ExportModrinthOptions {
            name: name.clone(),
            version: version.clone(),
            summary: None,
        },
        curseforge: ExportCurseforgeOptions {
            name,
            version,
            author: None,
            recommended_ram: None,
        },
    };
    let exporting = modal_action.clone();
    crate::export::export_instance(backend.clone(), id, ExportFormat::Modrinth, options, to.clone(), exporting).await;
    if modal_action.get_error_message().is_none() && !modal_action.has_requested_cancel() {
        State {
            shared_to: Some(to),
            ..State::read(&root)
        }
        .save(&root)
        .map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// The mods of a modpack aren't in the mods folder, so they would be missing from an export.
pub fn no_modpacks<'a>(mut mods: impl Iterator<Item = &'a InstanceContentSummary>) -> Result<(), String> {
    let Some(modpack) = mods.find(|summary| summary.content_summary.extra.modpack_files().is_some()) else {
        return Ok(());
    };
    let name = modpack.content_summary.name.as_deref().unwrap_or(modpack.relative_path.as_str());
    Err(format!(
        "{name} is a modpack, and its mods can't be exported while they are inside it. Unzip it in the Content tab first."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources() {
        assert!(matches!(Source::parse(" https://example.com/pack.mrpack "), Ok(Source::Link(_))));
        assert!(matches!(Source::parse("http://localhost:8000/pack.mrpack"), Ok(Source::Link(_))));
        let file = std::env::temp_dir().join("pack.mrpack");
        assert!(matches!(Source::parse(file.to_str().unwrap()), Ok(Source::File(path)) if path == file));
        for wrong in [
            "",
            "pack.mrpack",
            "http://example.com/pack.mrpack",
            "http://localhost.example.com/a",
            "file:///pack.mrpack",
            "ftp://example.com/a",
        ] {
            assert!(Source::parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn packwiz_sources() {
        let root = |source: &str| Source::parse(source).unwrap().packwiz_root();
        assert!(matches!(root("https://example.com/pack/pack.toml"), Some(PackwizRoot::Link(_))));
        assert!(root("https://example.com/pack.mrpack").is_none());
        let folder = std::env::temp_dir();
        assert!(
            matches!(root(folder.join("pack.toml").to_str().unwrap()), Some(PackwizRoot::Folder(root)) if root == folder)
        );
    }

    #[test]
    fn copies_and_hashes() {
        let dir = crate::world_scan::tests::TempDir::new(line!());
        let (from, to) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&from, "abc").unwrap();
        assert_eq!(copy_and_hash(&from, &to).unwrap(), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(std::fs::read(to).unwrap(), b"abc");
    }

    #[test]
    fn state_is_kept() {
        let dir = crate::world_scan::tests::TempDir::new(line!());
        assert!(State::read(dir.path()).follows.is_none());
        let follows = Follows {
            source: "https://example.com/a.mrpack".into(),
            sha1: "12".into(),
            etag: None,
        };
        State {
            follows: Some(follows),
            shared_to: Some("/shared/a.mrpack".into()),
        }
        .save(dir.path())
        .unwrap();
        let state = State::read(dir.path());
        assert_eq!(&*state.follows.unwrap().source, "https://example.com/a.mrpack");
        assert_eq!(state.shared_to.unwrap(), Path::new("/shared/a.mrpack"));
    }
}
