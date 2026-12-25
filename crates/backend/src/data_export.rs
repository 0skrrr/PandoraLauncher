//! Saves everything that Pandora keeps as one zip file.
//!
//! That's the launcher folder, and what Bedrock Edition keeps elsewhere. Instances link to the synced
//! folder, so links to something that is in the zip file already are only written down in it. What
//! other links lead to is saved in their place, such as an instance that was moved to another drive.
//!
//! Sign-ins are never in it. Pandora's own are in the system's password storage.

use std::{
    collections::{BTreeSet, VecDeque},
    fs::File,
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

use bridge::{
    bedrock::{BedrockGame, BedrockMacStep, BedrockSetup},
    data_export::{DataFound, DataKind},
    modal_action::{ModalAction, ProgressTracker},
};
use chrono::{Datelike, Timelike};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use crate::{
    BackendState, bedrock, bedrock_mac, bedrock_worlds,
    cloud_sync::{PendingSync, SYNC_LOCK},
    directories::LauncherDirectories,
    fs::unique_name,
    mod_search::is_in_use,
    own_synced, unused_files, worlds,
};

/// The folders in the zip file.
const LAUNCHER: &str = "PandoraLauncher";
const BEDROCK: &str = "Minecraft Bedrock";
const ABOUT: &str = "About this file.txt";

const KINDS: [DataKind; 7] = [
    DataKind::Instances,
    DataKind::Synced,
    DataKind::Skins,
    DataKind::Bedrock,
    DataKind::RecentlyDeleted,
    DataKind::Game,
    DataKind::Settings,
];

/// The official launcher keeps its sign-ins in these, and an imported folder can have them.
const SIGN_INS: [&str; 4] = [
    "launcher_accounts.json",
    "launcher_accounts_microsoft_store.json",
    "launcher_msa_credentials.bin",
    "launcher_msa_credentials_microsoft_store.bin",
];

/// Files that are compressed already. Trying again only takes time.
const COMPRESSED: [&str; 20] = [
    "7z",
    "gz",
    "jar",
    "jpeg",
    "jpg",
    "litematic",
    "lz4",
    "mcaddon",
    "mcpack",
    "mcworld",
    "mp3",
    "mp4",
    "mrpack",
    "ogg",
    "png",
    "sst",
    "webp",
    "xz",
    "zip",
    "zst",
];

/// Bigger files need another format in the zip file. It has to be known before they are written, and they can still grow.
const LARGE: u64 = 4_000_000_000;

pub const RUNNING: &str = "Pandora is saving all data as a zip file. Wait until that's done, or cancel it";

static IS_RUNNING: AtomicBool = AtomicBool::new(false);

/// Whether files are being saved, so that no game may start.
pub fn is_running() -> bool {
    IS_RUNNING.load(Ordering::SeqCst)
}

struct Running(());

impl Running {
    fn start() -> Option<Self> {
        (!IS_RUNNING.swap(true, Ordering::SeqCst)).then_some(Self(()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        IS_RUNNING.store(false, Ordering::SeqCst);
    }
}

struct DataFile {
    path: PathBuf,
    /// The path in the zip file.
    name: String,
    kind: DataKind,
    size: u64,
}

#[derive(Default)]
struct Data {
    files: Vec<DataFile>,
    empty_folders: Vec<(String, DataKind)>,
    /// Links, and what they lead to in the zip file.
    links: Vec<(String, String)>,
    /// What couldn't be read, and why.
    failed: Vec<(String, String)>,
}

impl Data {
    /// Leaves out what isn't one of these kinds.
    fn keep(&mut self, kinds: &[DataKind]) {
        let is_kept = |kind: DataKind| kind == DataKind::Settings || kinds.contains(&kind);
        let is_name_kept = |name: &str| kind_of(name).is_some_and(is_kept);
        self.files.retain(|file| is_kept(file.kind));
        self.empty_folders.retain(|(_, kind)| is_kept(*kind));
        self.links.retain(|(link, target)| is_name_kept(link) && is_name_kept(target));
        self.failed.retain(|(name, _)| is_name_kept(name));
    }
}

/// The folders with Bedrock Edition's worlds and packs, and their paths in the zip file.
#[derive(Default)]
struct BedrockData {
    folders: Vec<(String, PathBuf)>,
    running: bool,
    failed: Vec<(String, String)>,
}

pub async fn find(backend: &BackendState) -> DataFound {
    let directories = backend.directories.clone();
    tokio::task::spawn_blocking(move || {
        let data = collect(&directories, find_bedrock(&directories));
        let sizes = KINDS
            .into_iter()
            .map(|kind| (kind, data.files.iter().filter(|file| file.kind == kind).map(|file| file.size).sum()))
            .filter(|(_, size)| *size > 0)
            .collect();
        DataFound { sizes }
    })
    .await
    .unwrap_or_default()
}

/// Saves everything of these kinds in a new zip file in `folder`, and returns its path.
pub async fn export(
    backend: &BackendState,
    kinds: Vec<DataKind>,
    folder: PathBuf,
    modal_action: &ModalAction,
) -> Option<PathBuf> {
    let Some(_running) = Running::start() else {
        modal_action.set_finished_with_error(RUNNING.into());
        return None;
    };
    // Half a zip file is of no use, so Pandora stays open until it's done.
    let _pending = PendingSync::new();
    let tracker = modal_action.push_tracker("Waiting until nothing is syncing".into());
    let _guard = tokio::select! {
        guard = SYNC_LOCK.lock() => guard,
        _ = modal_action.request_cancel.cancelled() => {
            modal_action.set_finished();
            return None;
        },
    };
    // Launches look at `is_running` after they became visible here, so none can slip through.
    if backend.instance_state.write().instances.iter_mut().any(|instance| is_in_use(instance)) {
        modal_action.set_finished_with_error("Close the game first. Its worlds could be broken in the zip file".into());
        return None;
    }

    tracker.set_title("Looking for all files".into());
    let directories = backend.directories.clone();
    let result = tokio::task::spawn_blocking({
        let modal_action = modal_action.clone();
        move || {
            let bedrock = find_bedrock(&directories);
            if bedrock.running && kinds.contains(&DataKind::Bedrock) {
                return Err(Stopped::Failed(
                    "Close Minecraft Bedrock Edition first. Its worlds could be broken in the zip file".into(),
                ));
            }
            let mut data = collect(&directories, bedrock);
            data.keep(&kinds);
            save(data, &kinds, &folder, &tracker, &|| modal_action.has_requested_cancel())
        }
    })
    .await
    .unwrap_or_else(|err| Err(Stopped::Failed(err.to_string())));

    match result {
        Ok((path, failed)) => {
            log::info!("Saved all data as {path:?}, without {failed:?}");
            if let Some(first) = failed.first() {
                backend.send.send_error(match failed.len() {
                    1 => format!("1 file couldn't be read, so it isn't in the zip file: {first}"),
                    count => format!("{count} files couldn't be read, so they aren't in the zip file. \"{ABOUT}\" in it lists them. The first one: {first}"),
                });
            }
            modal_action.set_finished();
            Some(path)
        },
        Err(Stopped::Cancelled) => {
            modal_action.set_finished();
            None
        },
        Err(Stopped::Failed(err)) => {
            log::error!("Unable to save all data as a zip file: {err}");
            modal_action.set_finished_with_error(err.into());
            None
        },
    }
}

fn find_bedrock(directories: &LauncherDirectories) -> BedrockData {
    let game = bedrock::find_game(directories);
    let mut data = BedrockData {
        running: game.is_running(),
        ..Default::default()
    };
    let mut names = BTreeSet::new();
    let mut add = |setup: &str, packs: &Path| {
        let setup = setup.replace(['/', '\\', ':'], "_");
        let name = (1..)
            .map(|number| {
                if number == 1 {
                    setup.clone()
                } else {
                    format!("{setup} ({number})")
                }
            })
            .find(|name| names.insert(name.to_lowercase()))
            .unwrap_or_default();
        data.folders.extend(
            bedrock_worlds::player_folders(packs)
                .into_iter()
                .map(|(player, folder)| (format!("{BEDROCK}/{name}/{player}"), folder)),
        );
    };
    if let BedrockGame::Mac(mac) = &game {
        if let Some(packs) = &mac.packs {
            let name = mac
                .setups
                .iter()
                .find(|setup| setup.id == mac.setup)
                .map_or(BedrockSetup::DEFAULT, |setup| &*setup.name);
            add(name, packs);
        }
        if let (Some(_), BedrockMacStep::Failed(err)) = (&mac.app, &mac.step) {
            data.failed.push((BEDROCK.into(), err.to_string()));
        }
        for (name, packs) in bedrock_mac::other_packs(mac) {
            match packs {
                Ok(Some(packs)) => add(&name, &packs),
                Ok(None) => {},
                Err(err) => data.failed.push((format!("{BEDROCK}/{name}"), err)),
            }
        }
    } else if let Some(packs) = bedrock::packs_folder(&game) {
        add(BedrockSetup::DEFAULT, packs);
    }
    data
}

/// What kind of file this is, by its path in the zip file. `None` if it's left out.
fn kind_of(name: &str) -> Option<DataKind> {
    let file = name.rsplit('/').next().unwrap_or(name);
    if SIGN_INS.contains(&file) {
        return None;
    }
    if name == LAUNCHER {
        return Some(DataKind::Settings);
    }
    let Some(path) = name.strip_prefix(LAUNCHER).and_then(|path| path.strip_prefix('/')) else {
        return Some(DataKind::Bedrock);
    };
    let mut parts = path.split('/');
    let (first, second) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    Some(match (first, second) {
        ("temp" | "launcher.lock" | "launcher.sock", _) => return None,
        // What was synced last. If this were put back without all files, the missing ones would seem to be
        // deleted by the user, and the next sync would delete them everywhere.
        ("instance_sync" | crate::cloud_sync::STATE_FILE, _) => return None,
        ("bedrock", file) if file.starts_with("sync_") => return None,
        ("bedrock", file) if file.ends_with(".app") => DataKind::Game,
        ("bedrock", _) => DataKind::Bedrock,
        ("instances", _) => DataKind::Instances,
        ("synced", own_synced::FOLDER) | ("assets", "skins") | ("skins" | "skins_met.json" | "skin_names.json", _) => {
            DataKind::Skins
        },
        ("synced", _) => DataKind::Synced,
        (bridge::recently_deleted::FOLDER, _) => DataKind::RecentlyDeleted,
        ("assets" | "contentlibrary" | "libraries" | "logconfigs" | "metadata" | "runtime" | "sandbox", _) => {
            DataKind::Game
        },
        _ => DataKind::Settings,
    })
}

fn collect(directories: &LauncherDirectories, bedrock: BedrockData) -> Data {
    let mut data = Data {
        failed: bedrock.failed,
        ..Default::default()
    };
    // Real folders that are saved with everything in them, and their paths in the zip file.
    let mut roots: Vec<(PathBuf, String)> = Vec::new();
    for (name, folder) in
        std::iter::once((LAUNCHER.to_string(), directories.root_launcher_dir.to_path_buf())).chain(bedrock.folders)
    {
        match folder.canonicalize() {
            Ok(folder) => roots.push((folder, name)),
            Err(err) => data.failed.push((name, err.to_string())),
        }
    }

    // What's higher up comes first, so what a link there leads to is known before other links to the same files.
    let mut folders: VecDeque<_> = roots.iter().cloned().collect();
    while let Some((folder, name)) = folders.pop_front() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(err) => {
                data.failed.push((name, err.to_string()));
                continue;
            },
        };
        let mut is_empty = true;
        for entry in entries {
            is_empty = false;
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    data.failed.push((name.clone(), err.to_string()));
                    continue;
                },
            };
            let name = format!("{name}/{}", entry.file_name().to_string_lossy());
            let Some(kind) = kind_of(&name) else { continue };
            let path = entry.path();
            // Junctions on Windows count as links too.
            let (path, metadata) = match entry.metadata() {
                Ok(metadata) if metadata.is_symlink() => {
                    match path.canonicalize().and_then(|path| path.metadata().map(|metadata| (path, metadata))) {
                        Ok((target, metadata)) => {
                            if let Some(target) = place_of(&target, &roots) {
                                data.links.push((name, target));
                                continue;
                            }
                            if roots.iter().any(|(root, _)| root.starts_with(&target)) {
                                data.failed.push((name, "it leads to a folder around Pandora's own".into()));
                                continue;
                            }
                            roots.push((target.clone(), name.clone()));
                            (target, metadata)
                        },
                        Err(err) => {
                            data.failed.push((name, format!("what it leads to is missing: {err}")));
                            continue;
                        },
                    }
                },
                Ok(metadata) => {
                    // A link that was found earlier can lead into this folder.
                    if metadata.is_dir()
                        && let Some((_, place)) = roots.iter().find(|(root, _)| *root == path)
                    {
                        data.links.push((name, place.clone()));
                        continue;
                    }
                    (path, metadata)
                },
                Err(err) => {
                    data.failed.push((name, err.to_string()));
                    continue;
                },
            };
            if metadata.is_dir() {
                folders.push_back((path, name));
            } else if metadata.is_file() {
                data.files.push(DataFile {
                    path,
                    name,
                    kind,
                    size: metadata.len(),
                });
            }
        }
        if is_empty && let Some(kind) = kind_of(&name) {
            data.empty_folders.push((name, kind));
        }
    }
    leave_out_copies(directories, &mut data);
    data
}

/// Where in the zip file `path` is, if it's in one of the folders.
fn place_of(path: &Path, roots: &[(PathBuf, String)]) -> Option<String> {
    roots.iter().find_map(|(root, name)| {
        let relative = path.strip_prefix(root).ok()?;
        Some(
            std::iter::once(name.as_str().into())
                .chain(relative.iter().map(|part| part.to_string_lossy()))
                .collect::<Vec<_>>()
                .join("/"),
        )
    })
}

/// The library of downloads has another copy of most mods, resource packs and shaders.
fn leave_out_copies(directories: &LauncherDirectories, data: &mut Data) {
    let library = unused_files::library_files(&directories.content_library_dir);
    let instances: Vec<_> = unused_files::entries(&directories.instances_dir)
        .map(|instance| instance.path().join(".minecraft"))
        .collect();
    let copies = unused_files::used_downloads(&instances, &library, |_| Vec::new());
    let library = format!("{LAUNCHER}/contentlibrary/");
    data.files.retain(|file| {
        let mut hash = unused_files::Hash::default();
        let stem = file.path.file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
        !(file.name.starts_with(&library) && hex::decode_to_slice(stem, &mut hash).is_ok() && copies.contains(&hash))
    });
}

#[derive(Debug)]
enum Stopped {
    Cancelled,
    Failed(String),
}

impl From<io::Error> for Stopped {
    fn from(err: io::Error) -> Self {
        Self::Failed(err.to_string())
    }
}

impl From<zip::result::ZipError> for Stopped {
    fn from(err: zip::result::ZipError) -> Self {
        Self::Failed(err.to_string())
    }
}

/// Returns the path of the zip file, and what couldn't be read.
fn save(
    data: Data,
    kinds: &[DataKind],
    folder: &Path,
    tracker: &ProgressTracker,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<(PathBuf, Vec<String>), Stopped> {
    // The game or another launcher can have a world open that Pandora didn't start.
    let open = data
        .files
        .iter()
        .filter(|file| file.name.ends_with("/session.lock") || file.name.ends_with("/LOCK"))
        .find(|file| file.path.parent().is_some_and(worlds::is_open));
    if let Some(open) = open {
        return Err(Stopped::Failed(format!(
            "Close the game first. It's using {}",
            open.name.rsplit_once('/').map_or("", |(folder, _)| folder)
        )));
    }

    std::fs::create_dir_all(folder)?;
    let total: u64 = data.files.iter().map(|file| file.size).sum();
    let free = free_space(folder)?;
    if free < total {
        return Err(Stopped::Failed(format!(
            "There isn't enough space in {}. The zip file can need up to {}, and {} is free. Turn something off, or choose another folder",
            folder.display(),
            gigabytes(total),
            gigabytes(free),
        )));
    }

    let name = format!("Pandora {}.zip", chrono::Local::now().format("%Y-%m-%d"));
    let path = folder.join(&*unique_name(folder, &name, false));
    let unfinished = path.with_added_extension("unfinished");
    let result = write_zip(data, kinds, &unfinished, total, tracker, is_cancelled).and_then(|failed| {
        std::fs::rename(&unfinished, &path)?;
        Ok((path, failed))
    });
    if result.is_err() {
        _ = std::fs::remove_file(&unfinished);
    }
    result
}

fn write_zip(
    data: Data,
    kinds: &[DataKind],
    path: &Path,
    total: u64,
    tracker: &ProgressTracker,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Vec<String>, Stopped> {
    let mut zip = ZipWriter::new(BufWriter::with_capacity(1 << 20, File::create(path)?));
    let mut buffer = vec![0; 1 << 20];
    let mut failed: Vec<_> = data.failed.iter().map(|(name, err)| format!("{name} ({err})")).collect();
    let mut titled: Option<Instant> = None;
    let mut done = 0;
    tracker.set_total(total as usize);

    for file in &data.files {
        let mut read = |bytes: u64| {
            if is_cancelled() {
                return Err(Stopped::Cancelled);
            }
            done += bytes;
            tracker.set_count(done.min(total) as usize);
            if titled.is_none_or(|titled| titled.elapsed() > Duration::from_millis(250)) {
                titled = Some(Instant::now());
                tracker.set_title(format!("Saved {} of {}", gigabytes(done.min(total)), gigabytes(total)).into());
            }
            Ok(())
        };
        read(0)?;
        if let Err(err) = add_file(&mut zip, file, &mut buffer, &mut read)? {
            failed.push(format!("{} ({err})", file.name));
        }
    }
    for (name, _) in &data.empty_folders {
        zip.add_directory(name.as_str(), SimpleFileOptions::default())?;
    }
    zip.start_file(ABOUT, options(SystemTime::now()))?;
    zip.write_all(about(kinds, &data.links, &failed).as_bytes())?;

    tracker.set_title("Finishing the zip file".into());
    zip.finish()?.into_inner().map_err(|err| err.into_error())?.sync_all()?;
    if is_cancelled() {
        return Err(Stopped::Cancelled);
    }
    Ok(failed)
}

/// The inner error is one of reading the file, which only leaves out that file.
fn add_file(
    zip: &mut ZipWriter<BufWriter<File>>,
    file: &DataFile,
    buffer: &mut [u8],
    read: &mut dyn FnMut(u64) -> Result<(), Stopped>,
) -> Result<io::Result<()>, Stopped> {
    let (mut input, metadata) =
        match File::open(&file.path).and_then(|input| input.metadata().map(|metadata| (input, metadata))) {
            Ok(input) => input,
            Err(err) => return Ok(Err(err)),
        };
    let extension = file
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut options =
        options(metadata.modified().unwrap_or_else(|_| SystemTime::now())).large_file(metadata.len() >= LARGE);
    options = if COMPRESSED.contains(&extension.as_str()) {
        options.compression_method(CompressionMethod::Stored)
    } else {
        options.compression_method(CompressionMethod::Deflated).compression_level(Some(1))
    };
    #[cfg(unix)]
    {
        options = options.unix_permissions(std::os::unix::fs::PermissionsExt::mode(&metadata.permissions()));
    }
    zip.start_file(file.name.as_str(), options)?;
    loop {
        match input.read(buffer) {
            Ok(0) => return Ok(Ok(())),
            Ok(length) => {
                zip.write_all(&buffer[..length])?;
                read(length as u64)?;
            },
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {},
            Err(err) => {
                zip.abort_file()?;
                return Ok(Err(err));
            },
        }
    }
}

fn options(modified: SystemTime) -> SimpleFileOptions {
    let time = chrono::DateTime::<chrono::Local>::from(modified);
    let time = zip::DateTime::from_date_and_time(
        time.year() as u16,
        time.month() as u8,
        time.day() as u8,
        time.hour() as u8,
        time.minute() as u8,
        time.second().min(59) as u8,
    );
    SimpleFileOptions::default().last_modified_time(time.unwrap_or_default())
}

fn about(kinds: &[DataKind], links: &[(String, String)], failed: &[String]) -> String {
    let mut text = format!("\
Everything that Pandora Launcher kept on this computer, saved on {}.

{LAUNCHER}/instances        every instance, with its mods and settings
{LAUNCHER}/synced           what instances share, such as worlds, resource packs and shaders
{LAUNCHER}/synced/{}  a hidden folder with your skins, and those of players you met
{BEDROCK}                worlds and packs of Bedrock Edition

To put it back, close Pandora and copy what's in the {LAUNCHER} folder into Pandora's root folder. Pandora shows where that is in Settings, Files.
You have to sign in again, because your sign-in isn't in this file. Mods can keep private things in their settings, so be careful who you give it to.
", chrono::Local::now().format("%Y-%m-%d %H:%M"), own_synced::FOLDER);

    let left_out: Vec<_> = KINDS
        .into_iter()
        .filter(|kind| *kind != DataKind::Settings && !kinds.contains(kind))
        .map(|kind| match kind {
            DataKind::Instances => "instances",
            DataKind::Synced => "synced files",
            DataKind::Skins => "skins",
            DataKind::Bedrock => "Bedrock Edition",
            DataKind::RecentlyDeleted => "recently deleted files",
            DataKind::Game | DataKind::Settings => "game files and Java, which Pandora downloads again",
        })
        .collect();
    if !left_out.is_empty() {
        text += &format!("\nYou left these out: {}.\n", left_out.join(", "));
    }
    if !failed.is_empty() {
        text += "\nThese couldn't be read, so they are missing:\n";
        failed.iter().for_each(|failed| text += &format!("  {failed}\n"));
    }
    if !links.is_empty() {
        text += "\nThese folders were links to others, so that nothing is in here twice. Pandora makes the ones in an instance again when you play it, and until then its list of worlds is empty:\n";
        links.iter().for_each(|(link, target)| text += &format!("  {link} -> {target}\n"));
    }
    // For Notepad on older versions of Windows.
    text.replace('\n', "\r\n")
}

fn gigabytes(bytes: u64) -> String {
    match bytes {
        0..1_000_000_000 => format!("{} MB", bytes.div_ceil(1_000_000)),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

/// How many bytes the user can still write to the disk with this folder.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn free_space(folder: &Path) -> io::Result<u64> {
    let folder = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(folder.as_os_str()))?;
    let mut info: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(folder.as_ptr(), &mut info) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.f_bavail as u64 * info.f_frsize as u64)
}

#[cfg(windows)]
fn free_space(folder: &Path) -> io::Result<u64> {
    let mut free = 0;
    unsafe {
        windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            &windows::core::HSTRING::from(folder.as_os_str()),
            Some(&mut free),
            None,
            None,
        )
    }?;
    Ok(free)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::world_scan::tests::TempDir;

    fn write(path: impl AsRef<Path>, content: &[u8]) {
        std::fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn link(target: &Path, link: &Path) {
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        junction::create(target, link).unwrap();
    }

    fn names(data: &Data) -> BTreeSet<&str> {
        data.files.iter().map(|file| file.name.as_str()).collect()
    }

    fn save_to(
        data: Data,
        kinds: &[DataKind],
        folder: &Path,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<(PathBuf, Vec<String>), Stopped> {
        let tracker = ModalAction::default().push_tracker("".into());
        save(data, kinds, folder, &tracker, is_cancelled)
    }

    fn unzip(path: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        let mut zip = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        (0..zip.len())
            .map(|index| {
                let mut file = zip.by_index(index).unwrap();
                let mut content = Vec::new();
                file.read_to_end(&mut content).unwrap();
                (file.name().to_string(), content)
            })
            .collect()
    }

    #[test]
    fn saves_everything_once() {
        let temp = TempDir::new(line!());
        let root = temp.path().join("launcher");
        let directories = LauncherDirectories::new(root.as_path().into());
        let world = vec![7; 3 << 20];
        write(root.join("synced/saves/World/level.dat"), &world);
        write(root.join("synced/.pandora/skins/me.png"), b"skin");
        write(root.join("assets/skins/ab/abc"), b"met");
        write(root.join("assets/objects/aa/aa11"), b"sound");
        write(root.join("instances/One/info_v1.json"), b"{}");
        write(root.join("instances/One/.minecraft/mods/a.jar"), b"mod");
        std::fs::create_dir_all(root.join("instances/One/.minecraft/empty")).unwrap();
        link(&root.join("synced/saves"), &root.join("instances/One/.minecraft/saves"));
        write(root.join("config.json"), b"settings");
        for left_out in [
            "temp/x",
            "launcher.lock",
            "cloud_sync_state.json",
            "instance_sync/x.json",
            "bedrock/sync_worlds_1.json",
            "instances/One/.minecraft/launcher_accounts.json",
        ] {
            write(root.join(left_out), b"no");
        }
        // The library has the mod too, and a file that is nowhere else.
        for content in [&b"mod"[..], b"other"] {
            let hash = hex::encode(<sha1::Sha1 as sha1::Digest>::digest(content));
            write(root.join("contentlibrary").join(&hash[..2]).join(format!("{hash}.jar")), content);
        }
        // An instance on another drive, which another one links into.
        write(temp.path().join("drive/Two/.minecraft/mods/b.jar"), b"moved");
        link(&temp.path().join("drive/Two"), &root.join("instances/Two"));
        link(
            &temp.path().join("drive/Two/.minecraft/mods"),
            &root.join("instances/One/.minecraft/more/mods"),
        );
        // One that would never end, and one that leads nowhere.
        link(temp.path(), &root.join("instances/One/around"));
        std::fs::create_dir_all(temp.path().join("gone")).unwrap();
        link(&temp.path().join("gone"), &root.join("instances/One/gone"));
        std::fs::remove_dir(temp.path().join("gone")).unwrap();
        write(temp.path().join("game/1/minecraftWorlds/a=/level.dat"), b"bedrock");

        let bedrock = || BedrockData {
            folders: vec![(format!("{BEDROCK}/default/1"), temp.path().join("game/1"))],
            ..Default::default()
        };
        let data = collect(&directories, bedrock());
        let other = hex::encode(<sha1::Sha1 as sha1::Digest>::digest(b"other"));
        let library = format!("PandoraLauncher/contentlibrary/{}/{other}.jar", &other[..2]);
        assert_eq!(
            names(&data),
            BTreeSet::from([
                "Minecraft Bedrock/default/1/minecraftWorlds/a=/level.dat",
                "PandoraLauncher/assets/objects/aa/aa11",
                "PandoraLauncher/assets/skins/ab/abc",
                "PandoraLauncher/config.json",
                &library,
                "PandoraLauncher/instances/One/.minecraft/mods/a.jar",
                "PandoraLauncher/instances/One/info_v1.json",
                "PandoraLauncher/instances/Two/.minecraft/mods/b.jar",
                "PandoraLauncher/synced/.pandora/skins/me.png",
                "PandoraLauncher/synced/saves/World/level.dat",
            ])
        );
        assert_eq!(
            data.links.iter().cloned().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                (
                    "PandoraLauncher/instances/One/.minecraft/more/mods".into(),
                    "PandoraLauncher/instances/Two/.minecraft/mods".into()
                ),
                (
                    "PandoraLauncher/instances/One/.minecraft/saves".into(),
                    "PandoraLauncher/synced/saves".into()
                ),
            ])
        );
        let mut failed: Vec<_> = data.failed.iter().map(|(name, _)| name.as_str()).collect();
        failed.sort();
        assert_eq!(
            failed,
            [
                "PandoraLauncher/instances/One/around",
                "PandoraLauncher/instances/One/gone"
            ]
        );

        let downloads = temp.path().join("Downloads");
        let count = data.files.len();
        let (path, failed) = save_to(data, &KINDS, &downloads, &|| false).unwrap();
        assert_eq!(failed.len(), 2);
        let saved = unzip(&path);
        // With the empty folder and the text.
        assert_eq!(saved.len(), count + 2);
        assert_eq!(saved["PandoraLauncher/synced/saves/World/level.dat"], world);
        assert!(saved.contains_key("PandoraLauncher/instances/One/.minecraft/empty/"));
        let about = String::from_utf8(saved[ABOUT].clone()).unwrap();
        assert!(
            about.contains(".minecraft/saves -> PandoraLauncher/synced/saves\r\n")
                && about.contains("One/gone (")
                && !about.contains("left these out")
        );

        // A second one on the same day, with less in it.
        let mut data = collect(&directories, bedrock());
        data.keep(&[DataKind::Synced]);
        assert_eq!(
            names(&data),
            BTreeSet::from([
                "PandoraLauncher/config.json",
                "PandoraLauncher/synced/saves/World/level.dat"
            ])
        );
        let (second, failed) = save_to(data, &[DataKind::Synced], &downloads, &|| false).unwrap();
        assert!(second != path && path.exists() && failed.is_empty());
        let about = String::from_utf8(unzip(&second)[ABOUT].clone()).unwrap();
        assert!(about.contains("You left these out: instances, skins, Bedrock Edition") && !about.contains(" -> "));
    }

    #[test]
    fn leaves_nothing_behind_when_it_stops() {
        let temp = TempDir::new(line!());
        let root = temp.path().join("launcher");
        for name in ["a", "b", "c"] {
            write(root.join("instances").join(name), b"file");
        }
        let directories = LauncherDirectories::new(root.as_path().into());
        let downloads = temp.path().join("Downloads");
        let asked = std::cell::Cell::new(0);
        let is_cancelled = || {
            asked.set(asked.get() + 1);
            asked.get() > 3
        };
        let result = save_to(collect(&directories, BedrockData::default()), &KINDS, &downloads, &is_cancelled);
        assert!(matches!(result, Err(Stopped::Cancelled)));
        assert_eq!(std::fs::read_dir(&downloads).unwrap().count(), 0);
    }

    #[test]
    fn a_file_that_cannot_be_read_only_leaves_out_itself() {
        let temp = TempDir::new(line!());
        let root = temp.path().join("launcher");
        for name in ["a", "b", "c"] {
            write(root.join("instances").join(name), name.as_bytes());
        }
        let data = collect(&LauncherDirectories::new(root.as_path().into()), BedrockData::default());
        std::fs::remove_file(root.join("instances/b")).unwrap();
        let (path, failed) = save_to(data, &KINDS, &temp.path().join("Downloads"), &|| false).unwrap();
        assert!(failed.len() == 1 && failed[0].starts_with("PandoraLauncher/instances/b ("));
        let saved = unzip(&path);
        assert!(
            saved["PandoraLauncher/instances/a"] == b"a"
                && saved["PandoraLauncher/instances/c"] == b"c"
                && saved.len() == 3
        );
    }
}
