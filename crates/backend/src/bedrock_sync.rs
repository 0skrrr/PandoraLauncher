//! Syncs the worlds and packs of Bedrock Edition with a folder, such as one in OneDrive, and starts the
//! game in between.
//!
//! It uses the same sync as the synced folder (see `cloud_sync`), so a world that was played on two
//! computers is kept twice, and nothing is synced while the game is open. The game gives every world its
//! own folder name, so two computers only have the same one if it was synced.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use bridge::{
    bedrock::{BedrockPackKind, BedrockSyncWith, BedrockTask},
    handle::FrontendHandle,
};
use parking_lot::Mutex;
use schema::backend_config::BackendConfig;
use serde::{Deserialize, Serialize};

use crate::{
    BackendState, bedrock,
    bedrock_worlds::{self, WORLDS},
    cloud_sync::{PendingSync, SYNC_LOCK, SyncState, SyncSummary, are_nested, two_way_sync},
    directories::LauncherDirectories,
    persistent::Persistent,
    recently_deleted::FileBatch,
};

const TIMER: Duration = Duration::from_secs(5 * 60);
/// The folder that is made in the one that the user picked. Versions of Pandora that can lose worlds
/// call it "Pandora Bedrock", so they never sync with this one.
const FOLDER: &str = "Pandora Bedrock Sync";

/// Whether Pandora is starting the game, or it's open since then.
pub static PLAYING: AtomicBool = AtomicBool::new(false);

/// A file in the folder of the game that tells whether it's still the same one. If the game was removed
/// and installed again, it's gone.
const MARKER: &str = ".pandora_bedrock";

/// What was synced last, so it starts from scratch if one of the folders is another one.
#[derive(Default, Serialize, Deserialize)]
struct Synced {
    #[serde(default)]
    marker: String,
    local: PathBuf,
    cloud: PathBuf,
    state: SyncState,
}

impl Synced {
    fn path(directories: &LauncherDirectories, name: &str) -> PathBuf {
        bedrock::own_folder(directories).join(format!("sync_{name}.json"))
    }

    /// Syncs the folders `folders` in `local`, which is the folder of a player or the one with the packs.
    /// `player` is empty for the packs.
    fn sync(
        local: &Path,
        cloud: &Path,
        folders: &[&str],
        name: &str,
        player: &str,
        directories: &LauncherDirectories,
    ) -> io::Result<SyncSummary> {
        let path = Self::path(directories, &format!("{name}{player}"));
        let mut synced: Self = crate::fs::read_json(&path).unwrap_or_default();
        // If the game was removed or reset, that's not a reason to delete everything everywhere.
        let marker = std::fs::read_to_string(local.join(MARKER)).unwrap_or_default();
        let is_same =
            !marker.is_empty() && synced.marker == marker && folders.iter().any(|folder| local.join(folder).is_dir());
        if synced.local != local || synced.cloud != cloud || !is_same {
            synced = Self {
                local: local.to_path_buf(),
                cloud: cloud.to_path_buf(),
                marker,
                ..Default::default()
            };
            if synced.marker.is_empty() {
                synced.marker = uuid::Uuid::new_v4().simple().to_string();
                std::fs::write(local.join(MARKER), &synced.marker)?;
            }
        }
        std::fs::create_dir_all(cloud)?;
        let trash = FileBatch::new(directories, local, format!("Bedrock {name}"));
        let skip = |path: &str| !path.split_once('/').is_some_and(|(folder, _)| folders.contains(&folder));
        let summary = two_way_sync(local, cloud, &mut synced.state, &skip, &trash)?;
        std::fs::create_dir_all(bedrock::own_folder(directories))?;
        crate::fs::write_safe(&path, &serde_json::to_vec(&synced).map_err(io::Error::other)?)?;
        Ok(summary)
    }
}

/// `packs` is the folder with the packs. Answers how it went for the packs and for the worlds.
fn sync(packs: &Path, cloud: &Path, directories: &LauncherDirectories) -> io::Result<Vec<SyncSummary>> {
    if !cloud.parent().is_some_and(Path::is_dir) {
        return Err(io::Error::other(format!("The folder {cloud:?} isn't there")));
    }
    let mut summaries = Vec::new();
    // The packs first, because the worlds need them.
    let mut summary = Synced::sync(
        packs,
        &cloud.join("packs"),
        &BedrockPackKind::ALL.map(BedrockPackKind::folder),
        "packs",
        "",
        directories,
    )?;
    if summary.copied_down > 0 || !summary.conflicts.is_empty() {
        // The game shows only one of two packs with the same id, so there's no reason to keep both.
        bedrock::remove_doubles(packs, directories)?;
        summary.conflicts.clear();
    }
    summary
        .waiting
        .iter_mut()
        .for_each(|pack| *pack = pack.split_once('/').map_or("", |(_, name)| name).to_string());
    summaries.push(summary);

    if let Some(player) = bedrock_worlds::last_player(packs) {
        let cloud = cloud.join("worlds");
        // Every player has their own folder, `<player>/games/com.mojang`.
        let id = player.ancestors().nth(2).and_then(Path::file_name).unwrap_or_default().to_string_lossy();
        let mut summary = Synced::sync(&player, &cloud, &[WORLDS], "worlds", &format!("_{id}"), directories)?;
        for (world, older) in &mut summary.conflicts {
            let older_path = player.join(&older);
            let name = bedrock_worlds::name(&older_path);
            // Or else there are two with the same name in the game.
            let new_name = format!("{name} (2)");
            if let Err(err) = bedrock_worlds::rename(&older_path, &new_name) {
                log::warn!("Unable to rename the older version of {name:?}: {err}");
            }
            (*world, *older) = (name, new_name);
        }
        for world in &mut summary.waiting {
            // The folder names of worlds don't say anything.
            let name = std::fs::read_to_string(cloud.join(&*world).join("levelname.txt")).ok();
            *world = name
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "a Bedrock world".into());
        }
        summaries.push(summary);
    }
    Ok(summaries)
}

/// The folder that's used if the user didn't choose one. It's next to the cloud folder of Java Edition
/// and not in it, because everything in that one is synced already.
pub fn automatic_folder(cloud_folder: Option<&Path>) -> Option<PathBuf> {
    let parent = cloud_folder?.parent()?;
    // Then the cloud folder is the whole cloud drive, and next to it nothing is synced.
    let is_outside = parent.parent().is_none()
        || std::env::home_dir().is_some_and(|home| parent == home)
        || parent.ends_with("Library/CloudStorage")
        || parent.ends_with("Library/Mobile Documents");
    (!is_outside).then(|| parent.join(FOLDER))
}

/// The folder to sync with, unless that's turned off.
pub fn folder(settings: &bedrock::Settings, cloud_folder: Option<&Path>) -> Option<PathBuf> {
    if settings.no_sync {
        None
    } else {
        settings.sync_with.clone().or_else(|| automatic_folder(cloud_folder))
    }
}

#[derive(Clone)]
pub struct BedrockSync {
    directories: Arc<LauncherDirectories>,
    config: Arc<Mutex<Persistent<BackendConfig>>>,
    send: FrontendHandle,
}

impl BedrockSync {
    pub fn new(backend: &BackendState) -> Self {
        Self {
            directories: backend.directories.clone(),
            config: backend.config.clone(),
            send: backend.send.clone(),
        }
    }

    fn cloud_folder(&self) -> Option<PathBuf> {
        self.config.lock().get().cloud_folder.clone()
    }

    /// Backs up and syncs now, unless the game is open. `before` runs before anything else can use the folders.
    async fn sync_and(&self, show_errors: bool, before: impl FnOnce()) {
        let _pending = PendingSync::new();
        let _guard = SYNC_LOCK.lock().await;
        let settings = bedrock::Settings::load(&self.directories);
        // Every setup would need its own folder, so only the first one is synced.
        let cloud = folder(&settings, self.cloud_folder().as_deref()).filter(|_| settings.setup.is_none());
        let (directories, send) = (self.directories.clone(), self.send.clone());
        let result = tokio::task::spawn_blocking(move || {
            let game = bedrock::find_game(&directories);
            let Some(packs) = bedrock::packs_folder(&game).filter(|packs| !game.is_running() && packs.is_dir()) else {
                return Ok(Vec::new());
            };
            if let Err(err) = bedrock_worlds::back_up_changed(packs, &bedrock::backups_folder(&game, &directories)) {
                log::error!("Unable to back up the Bedrock worlds: {err}");
                if show_errors {
                    send.send_error(format!("Unable to back up the Bedrock worlds: {err}"));
                }
            }
            cloud.map_or(Ok(Vec::new()), |cloud| sync(packs, &cloud, &directories))
        })
        .await
        .map_err(io::Error::other)
        .flatten();
        match result {
            Ok(summaries) => {
                for summary in summaries {
                    log::info!("Synced Bedrock Edition: {summary:?}");
                    summary.conflict_messages().for_each(|message| self.send.send_warning(message));
                    if show_errors {
                        summary.waiting_message().into_iter().for_each(|message| self.send.send_warning(message));
                        summary.error().into_iter().for_each(|error| self.send.send_error(error));
                    }
                }
            },
            Err(err) if show_errors => self.send.send_error(format!("Unable to sync Bedrock Edition: {err}")),
            Err(err) => log::error!("Unable to sync Bedrock Edition: {err}"),
        }
        before();
    }

    pub async fn sync_now(&self, show_errors: bool) {
        self.sync_and(show_errors, || {}).await;
    }

    /// Syncs when Pandora starts, and then every few minutes.
    pub async fn run_timer(self) {
        loop {
            if !PLAYING.load(Ordering::SeqCst) {
                self.sync_now(false).await;
            }
            tokio::time::sleep(TIMER).await;
        }
    }

    /// Sets what to sync with, and syncs.
    pub async fn sync_with(&self, with: BedrockSyncWith) {
        let no_sync = matches!(with, BedrockSyncWith::Nothing);
        let folder = match with {
            BedrockSyncWith::Folder(folder) => Some(if folder.ends_with(FOLDER) {
                folder
            } else {
                folder.join(FOLDER)
            }),
            BedrockSyncWith::Automatic | BedrockSyncWith::Nothing => None,
        };
        // This one can be in the instance sync folder, because it isn't an instance.
        let folder = folder.filter(|folder| automatic_folder(self.cloud_folder().as_deref()).as_ref() != Some(folder));
        if let Some(folder) = &folder {
            // Those would sync the files a second time.
            let others = [
                self.cloud_folder(),
                crate::instance_sync::sync_folder(),
                Some(self.directories.root_launcher_dir.to_path_buf()),
            ];
            if others.into_iter().flatten().any(|other| are_nested(folder, &other)) {
                self.send.send_warning(
                    "Choose a folder that isn't in Pandora's own folder, the cloud folder or the instance sync folder",
                );
                return;
            }
        }
        {
            let _guard = SYNC_LOCK.lock().await;
            if let Err(err) = bedrock::Settings::change(&self.directories, |settings| {
                (settings.sync_with, settings.no_sync) = (folder, no_sync)
            }) {
                self.send.send_error(format!("Unable to save the Bedrock sync folder: {err}"));
                return;
            }
        }
        self.sync_now(true).await;
    }

    /// Syncs, runs the game with `start` until it's closed, and syncs again.
    pub async fn play(&self, start: impl FnOnce() -> Result<(), String> + Send + 'static) -> Result<(), String> {
        self.sync_and(true, || PLAYING.store(true, Ordering::SeqCst)).await;
        let started = Instant::now();
        let result = tokio::task::spawn_blocking(start).await.map_err(|err| err.to_string()).flatten();
        PLAYING.store(false, Ordering::SeqCst);
        log::info!("Bedrock Edition ended after {} seconds: {result:?}", started.elapsed().as_secs());
        _ = bedrock::Settings::change(&self.directories, |settings| {
            settings.seconds_played += started.elapsed().as_secs()
        });
        self.sync_now(true).await;
        result
    }
}

/// Ends when the task does. For `Play` that's when the game is closed.
pub async fn run(
    task: BedrockTask,
    backend: &BackendState,
    modal_action: bridge::modal_action::ModalAction,
) -> Result<(), String> {
    let (client, directories) = (backend.http_client_provider.redirecting(), backend.directories.clone());
    match task {
        BedrockTask::Play if crate::data_export::is_running() => Err(crate::data_export::RUNNING.into()),
        BedrockTask::Play if cfg!(windows) => BedrockSync::new(backend).play(play_on_windows).await,
        BedrockTask::Play => crate::bedrock_mac::play(BedrockSync::new(backend), directories).await,
        task => crate::bedrock_mac::run(task, client, directories, modal_action).await,
    }
}

fn play_on_windows() -> Result<(), String> {
    open::that_detached("minecraft://").map_err(|err| err.to_string())?;
    let started = Instant::now();
    while !bedrock::is_open_on_windows() {
        if started.elapsed() > Duration::from_secs(90) {
            return Err("Minecraft didn't start".into());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    // It can restart itself, so it's only closed once it stays away.
    let mut last_seen = Instant::now();
    while last_seen.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_secs(2));
        if bedrock::is_open_on_windows() {
            last_seen = Instant::now();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bedrock::tests::manifest, bedrock_worlds::tests::make_world, world_scan::tests::TempDir};

    struct Computer {
        packs: PathBuf,
        cloud: PathBuf,
        directories: LauncherDirectories,
    }

    impl Computer {
        fn new(temp: &TempDir, name: &str) -> Self {
            let packs = temp.path().join(name).join("Users/Shared/games/com.mojang");
            std::fs::create_dir_all(&packs).unwrap();
            Self {
                packs,
                cloud: temp.path().join("cloud").join(FOLDER),
                directories: LauncherDirectories::new(temp.path().join(name).join("pandora").into()),
            }
        }

        fn sync(&self) -> Vec<SyncSummary> {
            let summaries = sync(&self.packs, &self.cloud, &self.directories).unwrap();
            assert!(
                summaries.iter().all(|summary| summary.failed.is_empty() && summary.waiting.is_empty()),
                "{summaries:?}"
            );
            summaries
        }

        fn worlds(&self) -> Vec<String> {
            let mut names: Vec<_> = bedrock_worlds::list(&self.packs, Path::new(""))
                .into_iter()
                .map(|world| world.name.to_string())
                .collect();
            names.sort();
            names
        }

        fn add_pack(&self, folder: &str, version: &str) {
            let folder = self.packs.join("resource_packs").join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("manifest.json"), manifest("Pack", "a", version, "resources")).unwrap();
        }

        fn packs_with_id(&self, folder: &str, id: &str) {
            std::fs::write(
                self.packs.join("resource_packs").join(folder).join("manifest.json"),
                manifest("Pack", id, "[1]", "resources"),
            )
            .unwrap();
        }

        fn packs(&self) -> Vec<String> {
            let mut packs: Vec<_> = std::fs::read_dir(self.packs.join("resource_packs"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.file_name().into_string().unwrap())
                .collect();
            packs.sort();
            packs
        }
    }

    fn computers(temp: &TempDir) -> [Computer; 2] {
        std::fs::create_dir(temp.path().join("cloud")).unwrap();
        ["mac", "pc"].map(|name| Computer::new(temp, name))
    }

    #[test]
    fn finds_the_folder_to_sync_with() {
        let automatic = |cloud: &str| automatic_folder(Some(Path::new(cloud)));
        assert_eq!(
            automatic("/x/OneDrive/PandoraSync/synced"),
            Some(Path::new("/x/OneDrive/PandoraSync").join(FOLDER))
        );
        assert_eq!(automatic_folder(None), None);
        // These are the whole cloud drive.
        let home = std::env::home_dir().unwrap().join("Dropbox");
        for cloud in [
            "/x/Library/CloudStorage/OneDrive-Personal",
            "/x/Library/Mobile Documents/com~apple~CloudDocs",
            "/My Drive",
            home.to_str().unwrap(),
        ] {
            assert_eq!(automatic(cloud), None);
        }

        let cloud = Some(Path::new("/x/PandoraSync/synced"));
        let mut settings = bedrock::Settings::default();
        assert_eq!(folder(&settings, cloud), automatic_folder(cloud));
        settings.sync_with = Some("/chosen".into());
        assert_eq!(folder(&settings, cloud), Some("/chosen".into()));
        settings.no_sync = true;
        assert_eq!(folder(&settings, cloud), None);
    }

    #[test]
    fn worlds_reach_another_player_folder() {
        let temp = TempDir::new(line!());
        let [mac, pc] = computers(&temp);
        let world = make_world(&mac.packs, "1", "a=", "From the Mac");
        make_world(&pc.packs, "2", "b=", "From the PC");
        mac.sync();
        pc.sync();
        mac.sync();
        assert_eq!(mac.worlds(), ["From the Mac", "From the PC"]);
        assert_eq!(pc.worlds(), mac.worlds());

        std::fs::remove_dir_all(&world).unwrap();
        mac.sync();
        pc.sync();
        assert_eq!(pc.worlds(), ["From the PC"]);
        assert_eq!(mac.worlds(), pc.worlds());
    }

    #[test]
    fn a_world_played_on_both_is_kept_twice_with_another_name() {
        let temp = TempDir::new(line!());
        let [mac, pc] = computers(&temp);
        let here = make_world(&mac.packs, "1", "a=", "World");
        std::fs::create_dir_all(pc.packs.ancestors().nth(3).unwrap().join("2/games/com.mojang/minecraftWorlds"))
            .unwrap();
        mac.sync();
        pc.sync();
        let there = pc.packs.ancestors().nth(3).unwrap().join("2/games/com.mojang/minecraftWorlds/a=");
        for (world, text) in [(&here, "played on the Mac"), (&there, "PC")] {
            std::fs::write(world.join("db/000003.ldb"), text).unwrap();
        }
        mac.sync();
        let conflicts: Vec<_> = pc.sync().into_iter().flat_map(|summary| summary.conflicts).collect();
        assert_eq!(conflicts, [("World".into(), "World (2)".into())]);
        pc.sync();
        mac.sync();
        assert_eq!(pc.worlds(), ["World", "World (2)"]);
        assert_eq!(mac.worlds(), pc.worlds());
    }

    #[test]
    fn a_reset_game_or_another_player_deletes_nothing() {
        let temp = TempDir::new(line!());
        let [mac, pc] = computers(&temp);
        make_world(&mac.packs, "1", "a=", "World");
        mac.add_pack("Pack", "[1]");
        mac.sync();
        // The game was installed again, and already used before the next sync.
        std::fs::remove_dir_all(mac.packs.ancestors().nth(3).unwrap()).unwrap();
        make_world(&mac.packs, "1", "n=", "New");
        mac.add_pack("New", "[1]");
        mac.packs_with_id("New", "b");
        mac.sync();
        assert_eq!(
            (mac.worlds(), mac.packs()),
            (vec!["New".into(), "World".into()], vec!["New".into(), "Pack".into()])
        );
        std::fs::remove_dir_all(mac.packs.ancestors().nth(3).unwrap().join("1/games/com.mojang/minecraftWorlds/n="))
            .unwrap();
        mac.sync();
        assert_eq!(mac.worlds(), ["World"]);

        // Another account plays, which has no worlds yet or others.
        let options = mac.packs.ancestors().nth(3).unwrap().join("3/games/com.mojang/minecraftpe/options.txt");
        make_world(&mac.packs, "3", "c=", "Other");
        std::fs::create_dir_all(options.parent().unwrap()).unwrap();
        std::fs::write(options, "").unwrap();
        mac.sync();
        assert_eq!(mac.worlds(), ["Other", "World", "World"]);

        // They play in turns, which is no conflict.
        let folder = |player: &str| {
            mac.packs
                .ancestors()
                .nth(3)
                .unwrap()
                .join(player)
                .join("games/com.mojang/minecraftWorlds/a=")
        };
        std::fs::write(folder("3").join("db/000003.ldb"), "played by 3").unwrap();
        mac.sync();
        let play_next = |player: &str| {
            let options = mac
                .packs
                .ancestors()
                .nth(3)
                .unwrap()
                .join(player)
                .join("games/com.mojang/minecraftpe/options.txt");
            std::fs::create_dir_all(options.parent().unwrap()).unwrap();
            std::fs::write(&options, "").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&options)
                .unwrap()
                .set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
                .unwrap();
        };
        play_next("1");
        assert!(mac.sync().iter().all(|summary| summary.conflicts.is_empty()));
        assert_eq!(std::fs::read(folder("1").join("db/000003.ldb")).unwrap(), b"played by 3");
        make_world(&pc.packs, "2", "b=", "PC");
        pc.sync();
        assert_eq!(pc.worlds(), ["Other", "PC", "World"]);
    }

    #[test]
    fn the_last_world_can_be_deleted() {
        let temp = TempDir::new(line!());
        let [mac, pc] = computers(&temp);
        let world = make_world(&mac.packs, "1", "a=", "World");
        make_world(&pc.packs, "2", "b=", "Other");
        mac.add_pack("Pack", "[1]");
        for computer in [&mac, &pc, &mac] {
            computer.sync();
        }
        let worlds = world.parent().unwrap();
        for id in ["a=", "b="] {
            std::fs::remove_dir_all(worlds.join(id)).unwrap();
        }
        std::fs::remove_dir_all(mac.packs.join("resource_packs/Pack")).unwrap();
        for computer in [&mac, &pc, &mac, &pc] {
            computer.sync();
            assert!(computer.worlds().is_empty() && computer.packs().is_empty());
        }
        // In case that was a mistake.
        for computer in [&mac, &pc] {
            let kept = walkdir::WalkDir::new(crate::recently_deleted::folder(&computer.directories))
                .into_iter()
                .flatten()
                .filter(|entry| entry.file_name() == "level.dat");
            assert_eq!(kept.count(), 2);
        }
        make_world(&pc.packs, "2", "c=", "New");
        pc.sync();
        mac.sync();
        assert_eq!(mac.worlds(), ["New"]);
    }

    #[test]
    fn the_newest_of_the_same_pack_stays() {
        let temp = TempDir::new(line!());
        let [mac, pc] = computers(&temp);
        mac.add_pack("Pack", "[1, 9, 0]");
        pc.add_pack("Other name", "[1, 10, 0]");
        for computer in [&mac, &pc, &mac, &pc, &mac] {
            computer.sync();
        }
        assert_eq!(mac.packs(), ["Other name"]);
        assert_eq!(pc.packs(), mac.packs());
    }

    #[test]
    fn a_missing_folder_stops_the_sync() {
        let temp = TempDir::new(line!());
        let mac = Computer::new(&temp, "mac");
        make_world(&mac.packs, "1", "a=", "World");
        assert!(sync(&mac.packs, &mac.cloud, &mac.directories).is_err());
        std::fs::create_dir(temp.path().join("cloud")).unwrap();
        mac.sync();
        std::fs::remove_dir_all(&mac.cloud).unwrap();
        // It was emptied by something else, so nothing is deleted here.
        assert!(sync(&mac.packs, &mac.cloud, &mac.directories).is_err());
        assert_eq!(mac.worlds(), ["World"]);
    }
}
