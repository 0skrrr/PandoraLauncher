//! Syncs the worlds and packs of Bedrock Edition with a folder, such as one in OneDrive, and starts the
//! game in between.
//!
//! It uses the same sync as the synced folder (see `cloud_sync`), so a world that was played on two
//! computers is kept twice, and nothing is synced while the game is open. The game gives every world its
//! own folder name, so two computers only have the same one if it was synced.

use std::{
    io, path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};

use bridge::{bedrock::{BedrockPackKind, BedrockTask}, handle::FrontendHandle};
use serde::{Deserialize, Serialize};

use crate::{
    BackendState, bedrock, bedrock_worlds::{self, WORLDS},
    cloud_sync::{PendingSync, SYNC_LOCK, SyncState, SyncSummary, are_nested, two_way_sync},
    directories::LauncherDirectories, recently_deleted::FileBatch,
};

const TIMER: Duration = Duration::from_secs(5 * 60);
/// The folder that is made in the one that the user picked.
const FOLDER: &str = "Pandora Bedrock";

/// Whether Pandora is starting the game, or it's open since then.
pub static PLAYING: AtomicBool = AtomicBool::new(false);

/// What was synced last, so it starts from scratch if one of the folders is another one.
#[derive(Default, Serialize, Deserialize)]
struct Synced {
    local: PathBuf,
    cloud: PathBuf,
    state: SyncState,
}

impl Synced {
    fn path(directories: &LauncherDirectories, name: &str) -> PathBuf {
        bedrock::own_folder(directories).join(format!("sync_{name}.json"))
    }

    /// Syncs the folders `folders` in `local`, which is the folder of a player or the one with the packs.
    fn sync(local: &Path, cloud: &Path, folders: &[&str], name: &str, directories: &LauncherDirectories) -> io::Result<SyncSummary> {
        let path = Self::path(directories, name);
        let mut synced: Self = crate::fs::read_json(&path).unwrap_or_default();
        // If all of it is gone, the game was removed or reset. That's not a reason to delete it everywhere.
        let has_any = folders.iter().any(|folder| std::fs::read_dir(local.join(folder)).is_ok_and(|mut entries| entries.next().is_some()));
        if synced.local != local || synced.cloud != cloud || !has_any {
            synced = Self { local: local.to_path_buf(), cloud: cloud.to_path_buf(), ..Default::default() };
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
    let mut summary = Synced::sync(packs, &cloud.join("packs"), &BedrockPackKind::ALL.map(BedrockPackKind::folder), "packs", directories)?;
    if summary.copied_down > 0 || !summary.conflicts.is_empty() {
        // The game shows only one of two packs with the same id, so there's no reason to keep both.
        bedrock::remove_doubles(packs, directories)?;
        summary.conflicts.clear();
    }
    summary.waiting.iter_mut().for_each(|pack| *pack = pack.split_once('/').map_or("", |(_, name)| name).to_string());
    summaries.push(summary);

    if let Some(player) = bedrock_worlds::last_player(packs) {
        let cloud = cloud.join("worlds");
        let mut summary = Synced::sync(&player, &cloud, &[WORLDS], "worlds", directories)?;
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
            *world = name.map(|name| name.trim().to_string()).filter(|name| !name.is_empty()).unwrap_or_else(|| "a Bedrock world".into());
        }
        summaries.push(summary);
    }
    Ok(summaries)
}

#[derive(Clone)]
pub struct BedrockSync {
    directories: Arc<LauncherDirectories>,
    send: FrontendHandle,
}

impl BedrockSync {
    pub fn new(backend: &BackendState) -> Self {
        Self { directories: backend.directories.clone(), send: backend.send.clone() }
    }

    /// Syncs now, unless the game is open. `before` runs before anything else can use the folders.
    async fn sync_and(&self, show_errors: bool, before: impl FnOnce()) {
        let _pending = PendingSync::new();
        let _guard = SYNC_LOCK.lock().await;
        let settings = bedrock::Settings::load(&self.directories);
        // Every setup would need its own folder, so only the first one is synced.
        if let Some(cloud) = settings.sync_folder.filter(|_| settings.setup.is_none()) {
            let directories = self.directories.clone();
            let result = tokio::task::spawn_blocking(move || {
                let game = bedrock::find_game(&directories);
                match bedrock::packs_folder(&game) {
                    Some(packs) if !game.is_running() && packs.is_dir() => sync(packs, &cloud, &directories),
                    _ => Ok(Vec::new()),
                }
            }).await.map_err(io::Error::other).flatten();
            match result {
                Ok(summaries) => for summary in summaries {
                    log::info!("Synced Bedrock Edition: {summary:?}");
                    summary.conflict_messages().for_each(|message| self.send.send_warning(message));
                    if show_errors {
                        summary.waiting_message().into_iter().for_each(|message| self.send.send_warning(message));
                        summary.error().into_iter().for_each(|error| self.send.send_error(error));
                    }
                },
                Err(err) if show_errors => self.send.send_error(format!("Unable to sync Bedrock Edition: {err}")),
                Err(err) => log::error!("Unable to sync Bedrock Edition: {err}"),
            }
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

    /// Sets the folder to sync with, or turns syncing off.
    pub async fn set_folder(&self, folder: Option<PathBuf>, cloud_folder: Option<PathBuf>) {
        let folder = folder.map(|folder| if folder.ends_with(FOLDER) { folder } else { folder.join(FOLDER) });
        if let Some(folder) = &folder {
            // Those would sync the files a second time.
            let others = [cloud_folder, crate::instance_sync::sync_folder(), Some(self.directories.root_launcher_dir.to_path_buf())];
            if others.into_iter().flatten().any(|other| are_nested(folder, &other)) {
                self.send.send_warning("Choose a folder that isn't in Pandora's own folder, the cloud folder or the instance sync folder");
                return;
            }
        }
        {
            let _guard = SYNC_LOCK.lock().await;
            if let Err(err) = bedrock::Settings::change(&self.directories, |settings| settings.sync_folder = folder) {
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
        _ = bedrock::Settings::change(&self.directories, |settings| settings.seconds_played += started.elapsed().as_secs());
        self.sync_now(true).await;
        result
    }
}

/// Ends when the task does. For `Play` that's when the game is closed.
pub async fn run(task: BedrockTask, backend: &BackendState, modal_action: bridge::modal_action::ModalAction) -> Result<(), String> {
    let (client, directories) = (backend.http_client_provider.redirecting(), backend.directories.clone());
    match task {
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
    while bedrock::is_open_on_windows() {
        std::thread::sleep(Duration::from_secs(5));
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
            Self { packs, cloud: temp.path().join("cloud").join(FOLDER), directories: LauncherDirectories::new(temp.path().join(name).join("pandora").into()) }
        }

        fn sync(&self) -> Vec<SyncSummary> {
            let summaries = sync(&self.packs, &self.cloud, &self.directories).unwrap();
            assert!(summaries.iter().all(|summary| summary.failed.is_empty() && summary.waiting.is_empty()), "{summaries:?}");
            summaries
        }

        fn worlds(&self) -> Vec<String> {
            let mut names: Vec<_> = bedrock_worlds::list(&self.packs, Path::new("")).into_iter().map(|world| world.name.to_string()).collect();
            names.sort();
            names
        }

        fn add_pack(&self, folder: &str, version: &str) {
            let folder = self.packs.join("resource_packs").join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("manifest.json"), manifest("Pack", "a", version, "resources")).unwrap();
        }

        fn packs(&self) -> Vec<String> {
            let mut packs: Vec<_> = std::fs::read_dir(self.packs.join("resource_packs")).into_iter().flatten().flatten()
                .map(|entry| entry.file_name().into_string().unwrap()).collect();
            packs.sort();
            packs
        }
    }

    fn computers(temp: &TempDir) -> [Computer; 2] {
        std::fs::create_dir(temp.path().join("cloud")).unwrap();
        ["mac", "pc"].map(|name| Computer::new(temp, name))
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
        std::fs::create_dir_all(pc.packs.ancestors().nth(3).unwrap().join("2/games/com.mojang/minecraftWorlds")).unwrap();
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
        let world = make_world(&mac.packs, "1", "a=", "World");
        mac.add_pack("Pack", "[1]");
        mac.sync();
        std::fs::remove_dir_all(&world).unwrap();
        std::fs::remove_dir_all(mac.packs.join("resource_packs")).unwrap();
        mac.sync();
        assert_eq!((mac.worlds(), mac.packs()), (vec!["World".into()], vec!["Pack".into()]));

        // Another account plays, which has no worlds yet or others.
        let options = mac.packs.ancestors().nth(3).unwrap().join("3/games/com.mojang/minecraftpe/options.txt");
        make_world(&mac.packs, "3", "c=", "Other");
        std::fs::create_dir_all(options.parent().unwrap()).unwrap();
        std::fs::write(options, "").unwrap();
        mac.sync();
        assert_eq!(mac.worlds(), ["Other", "World", "World"]);
        make_world(&pc.packs, "2", "b=", "PC");
        pc.sync();
        assert_eq!(pc.worlds(), ["Other", "PC", "World"]);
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
