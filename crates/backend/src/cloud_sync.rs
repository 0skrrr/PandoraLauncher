//! Syncs the synced folder with a cloud folder (such as one in OneDrive), only while no game is running.
//!
//! Instances always use the local synced folder (`<launcher>/synced`), so nothing writes into
//! the cloud folder while Minecraft is running. Before an instance launches, and after the last
//! running instance closes, the two folders are synced both ways:
//!
//! - A file that changed on one side since the last sync is copied to the other side.
//! - A file that changed on both sides: the newer one wins, and the older one goes to Recently
//!   deleted.
//! - A world, or a `.voxy` database, that changed on both sides: both are kept, and the older one
//!   gets a new name. Their files only work together, so they are never mixed.
//! - A file deleted on one side and unchanged on the other is deleted there too. Local files go
//!   to Recently deleted; cloud files are left to the cloud's own recycle bin.
//! - Nothing under a `.voxy` folder is ever deleted on either side. If its database removes a file
//!   itself, the other side keeps it. If the whole folder is gone, it's copied back.
//! - A file that can't be copied stays as it is on both sides until the next sync, and so does the
//!   whole world it's in. The rest is still synced.
//!
//! What both sides held after the last sync is kept in `cloud_sync_state.json` in the launcher
//! folder, which is how a deletion is told apart from a file that is simply new.

use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{Hash, Hasher},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use bridge::handle::FrontendHandle;
use parking_lot::{Mutex, RwLock};
use schema::backend_config::BackendConfig;

use crate::{
    BackendState, BackendStateInstances, directories::LauncherDirectories, instance::Instance, own_synced,
    persistent::Persistent, recently_deleted::FileBatch, worlds,
};

/// Only one sync runs at a time, and launches wait for it.
pub(crate) static SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

static PENDING_SYNCS: AtomicUsize = AtomicUsize::new(0);

/// Keeps Pandora open until a sync is done, also after its window is closed. Half a world in the
/// cloud folder would reach the other computers.
pub struct PendingSync(());

impl PendingSync {
    pub fn new() -> Self {
        PENDING_SYNCS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }

    pub fn any() -> bool {
        PENDING_SYNCS.load(Ordering::SeqCst) > 0
    }
}

impl Drop for PendingSync {
    fn drop(&mut self) {
        PENDING_SYNCS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether one of the folders is the other one, or is inside it.
pub fn are_nested(a: &Path, b: &Path) -> bool {
    let [a, b] = [a, b].map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    a.starts_with(&b) || b.starts_with(&a)
}

/// Modification times closer than this count as the same. Some file systems and cloud
/// clients round modification times to 2 seconds.
const TIME_TOLERANCE_SECS: u64 = 2;

/// Folders whose files are never deleted by sync, only copied.
const NEVER_DELETE: &[&str] = &[".voxy"];

/// The folders with worlds. Everything in one of these is synced as a whole. Those of Bedrock Edition
/// are here too, with its packs.
const WHOLE_FOLDERS: &[&str] = &[
    "saves",
    "minecraftWorlds",
    "behavior_packs",
    "resource_packs",
    "skin_packs",
];

/// Files the operating system leaves in folders someone looked at. Not worth syncing.
const SYSTEM_FILES: &[&str] = &[".DS_Store", "desktop.ini", "Thumbs.db"];

/// Whether a file isn't worth syncing. OneDrive never uploads `.tmp` files, so another computer would
/// wait for them.
fn is_ignored(name: &str) -> bool {
    SYSTEM_FILES.contains(&name) || name.to_ascii_lowercase().ends_with(".tmp")
}

/// The end of the names of files that aren't complete yet.
const TEMP_SUFFIX: &str = ".pandora-sync-tmp";

/// OneDrive on a Mac stops syncing everything, and doesn't start anymore, when one path is too long.
/// It took 388 characters and refused 429. The sync folder's own path is longer on a Mac than on
/// other computers, which this leaves room for.
const MAX_CLOUD_PATH: usize = 350;

/// The folder in the cloud folder with a [`UnitList`] for every world and database.
const LISTS: &str = ".pandora_sync";

/// How long the files in the cloud must stay different from their list, without any change, before
/// it's no download anymore, for the computer that wrote the list. Then something that writes no
/// lists changed them, like an older Pandora, or two computers synced at the same time.
const TAKE_AFTER_SECS: u64 = 10 * 60;
/// The same for other computers, in case the one that wrote the list is gone for good.
const GIVE_UP_AFTER_SECS: u64 = 24 * 60 * 60;

const OPEN: &str = "a game has it open";

pub const STATE_FILE: &str = "cloud_sync_state.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: u64,
}

impl FileStamp {
    pub fn of(metadata: &std::fs::Metadata) -> Self {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        Self {
            size: metadata.len(),
            modified,
        }
    }

    pub fn same_as(&self, other: &FileStamp) -> bool {
        self.size == other.size && self.modified.abs_diff(other.modified) <= TIME_TOLERANCE_SECS
    }
}

/// What both sides held after the last sync, by path relative to the synced folder.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncState {
    pub files: BTreeMap<String, FileStamp>,
    /// Starts the [`UnitList::id`] of every list written by this computer.
    #[serde(default)]
    origin: String,
    /// The version of each world and database that this computer has, see [`UnitList::id`].
    #[serde(default)]
    versions: BTreeMap<String, String>,
    /// Worlds and databases that are still arriving: how they looked, and since when.
    #[serde(default)]
    waiting: BTreeMap<String, (u64, u64)>,
}

impl SyncState {
    pub fn new(files: BTreeMap<String, FileStamp>) -> Self {
        Self {
            files,
            ..Default::default()
        }
    }
}

fn same_files(a: &BTreeMap<String, FileStamp>, b: &BTreeMap<String, FileStamp>) -> bool {
    a.len() == b.len() && a.iter().all(|(path, stamp)| b.get(path).is_some_and(|other| other.same_as(stamp)))
}

/// What a world or database in the cloud consists of. A cloud drive brings its files one by one,
/// and when two computers sync at the same time it mixes theirs, so this tells when it's whole.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UnitList {
    name: String,
    /// Every version has its own.
    id: String,
    /// The versions that this one is based on.
    known: Vec<String>,
    /// By lowercase path, because cloud drives don't always pass on another case.
    files: BTreeMap<String, FileStamp>,
}

impl UnitList {
    fn path(cloud: &Path, unit: &str) -> PathBuf {
        cloud.join(LISTS).join(format!("{}.json", unit.to_lowercase()))
    }

    fn is_readable(&self) -> bool {
        !self.id.is_empty()
    }

    fn matches(&self, files: &BTreeMap<String, FileStamp>) -> bool {
        self.is_readable() && same_files(files, &self.files)
    }

    /// Whether `files`, by lowercase path, have copies that a cloud drive made because two computers
    /// uploaded the same file: "level-NAME OF THE COMPUTER.dat" next to "level.dat".
    fn is_mixed(&self, files: &BTreeMap<String, FileStamp>) -> bool {
        files.keys().filter(|path| !self.files.contains_key(*path)).any(|path| {
            let (stem, extension) = path.rsplit_once('.').unwrap_or((path, ""));
            stem.match_indices('-').any(|(end, _)| {
                self.files.contains_key(&if extension.is_empty() {
                    stem[..end].to_string()
                } else {
                    format!("{}.{extension}", &stem[..end])
                })
            })
        })
    }

    /// Every list in the cloud folder, by lowercase name. The second ones are copies that a cloud
    /// drive made, under another file name, because two computers wrote the list at the same time.
    fn read_all(cloud: &Path) -> (BTreeMap<String, UnitList>, Vec<(PathBuf, UnitList)>) {
        let (mut lists, mut copies) = (BTreeMap::new(), Vec::new());
        let normalizer = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
        for entry in walkdir::WalkDir::new(cloud.join(LISTS))
            .into_iter()
            .flatten()
            .filter(|entry| entry.file_type().is_file())
        {
            let path = entry.path().strip_prefix(cloud).unwrap_or(entry.path()).to_string_lossy();
            let path = normalizer.normalize(&path);
            let Some(mut list) = std::fs::read(entry.path())
                .ok()
                .and_then(|json| serde_json::from_slice::<UnitList>(&json).ok())
            else {
                // The cloud drive can't provide it right now, so nobody knows what is whole.
                let name = Path::new(&*path).strip_prefix(LISTS).unwrap_or(Path::new("")).with_extension("");
                let name = name.to_string_lossy().replace('\\', "/");
                lists.insert(
                    name.clone(),
                    UnitList {
                        name,
                        ..Default::default()
                    },
                );
                continue;
            };
            // Earlier versions put these in it.
            list.files.retain(|path, _| !is_ignored(path));
            if Self::path(Path::new(""), &list.name) == Path::new(&*path) {
                lists.insert(list.name.to_lowercase(), list);
            } else {
                copies.push((entry.into_path(), list));
            }
        }
        (lists, copies)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub copied_down: usize,
    pub copied_up: usize,
    pub deleted_here: usize,
    pub deleted_in_cloud: usize,
    /// What couldn't be synced, and why.
    pub failed: Vec<String>,
    /// Worlds and databases that changed on both sides, with the new name of the older one.
    pub conflicts: Vec<(String, String)>,
    /// Worlds and databases that haven't arrived completely, and weren't synced.
    pub waiting: Vec<String>,
}

impl SyncSummary {
    /// What to tell the user about `failed`.
    pub fn error(&self) -> Option<String> {
        let first = self.failed.first()?;
        Some(match self.failed.len() {
            1 => format!("Unable to sync {first}"),
            count => format!("Unable to sync {count} files or worlds. The first one is {first}"),
        })
    }

    /// What to tell the user about `waiting`.
    pub fn waiting_message(&self) -> Option<String> {
        (!self.waiting.is_empty()).then(|| {
            format!(
                "Still arriving from your other computer: {}. Wait until it's there before you play it",
                self.waiting.join(", ")
            )
        })
    }

    /// What to tell the user about `conflicts`.
    pub fn conflict_messages(&self) -> impl Iterator<Item = String> {
        self.conflicts.iter().map(|(name, older)| {
            format!("\"{name}\" was used on two computers since the last sync. The older one is kept as \"{older}\"")
        })
    }
}

/// The folder of an instance with mods, which each computer turns on and off for itself.
pub(crate) const MODS: &str = ".minecraft/mods/";

/// The path that a mod is synced as, if `relative` is a mod that's turned off. It's the path it has
/// while it's on, so that turning it off isn't a change.
pub(crate) fn path_when_on(relative: &str) -> Option<&str> {
    let on = relative.strip_suffix(".disabled")?;
    let name = on.strip_prefix(MODS)?;
    let is_mod = [".jar", ".zip", ".mrpack"].iter().any(|extension| name.ends_with(extension));
    (is_mod && !name.contains('/')).then_some(on)
}

/// The mods of which there is a file that's on and another one that's off. Those are synced as two
/// files, under their own names.
fn double_mods<'a>(files: impl Iterator<Item = &'a BTreeMap<String, FileStamp>>) -> BTreeSet<String> {
    files
        .flat_map(|files| files.keys().filter_map(|path| path_when_on(path).filter(|on| files.contains_key(*on))))
        .map(str::to_string)
        .collect()
}

/// Gives the mods in `files` that are off the path they have while they're on. Returns the paths that changed.
fn as_if_on(files: &mut BTreeMap<String, FileStamp>, double: &BTreeSet<String>) -> Vec<(String, String)> {
    let off: Vec<(String, String)> = files
        .keys()
        .filter_map(|path| {
            path_when_on(path)
                .filter(|on| !double.contains(*on))
                .map(|on| (path.clone(), on.to_string()))
        })
        .collect();
    for (off, on) in &off {
        if let Some(stamp) = files.remove(off) {
            files.insert(on.clone(), stamp);
        }
    }
    off
}

impl SyncState {
    /// What both sides held, like [`scan_instance`] lists it.
    pub fn instance_files(&self) -> BTreeMap<String, FileStamp> {
        let mut files = self.files.clone();
        let double = double_mods([&files].into_iter());
        as_if_on(&mut files, &double);
        files
    }
}

#[derive(Debug, Default)]
pub struct Scan {
    /// Every regular file, by its path relative to the scanned folder with `/` separators.
    /// Accented letters are always stored composed, see `spelled`.
    pub files: BTreeMap<String, FileStamp>,
    /// Links and junctions, by the same kind of path. They aren't followed.
    links: BTreeSet<String>,
    /// How files and folders are really spelled, where that's different. "é" can be one character
    /// or two, and Macs and cloud drives change one into the other.
    spelled: BTreeMap<String, String>,
}

impl Scan {
    /// Lists mods that are off as if they were on.
    fn ignore_switches(&mut self, double: &BTreeSet<String>) {
        for (off, on) in as_if_on(&mut self.files, double) {
            let real = self.spelled.remove(&off).unwrap_or(off);
            self.spelled.insert(on, real);
        }
    }

    /// Whether `relative` is a link, or is reached through one.
    fn is_behind_link(&self, relative: &str) -> bool {
        !self.links.is_empty()
            && (self.links.contains(relative)
                || relative.match_indices('/').any(|(end, _)| self.links.contains(&relative[..end])))
    }

    /// Where `relative` is, or should go, in the scanned folder `root`.
    pub fn path(&self, root: &Path, relative: &str) -> PathBuf {
        if let Some(spelled) = self.spelled.get(relative) {
            return root.join(spelled);
        }
        match relative.rsplit_once('/') {
            Some((folder, name)) => self.path(root, folder).join(name),
            None => root.join(relative),
        }
    }
}

/// Like [`scan`], for an instance. Mods that are off are listed as if they were on.
pub fn scan_instance(root: &Path) -> io::Result<Scan> {
    let mut scan = scan(root)?;
    let double = double_mods([&scan.files].into_iter());
    scan.ignore_switches(&double);
    Ok(scan)
}

pub fn scan(root: &Path) -> io::Result<Scan> {
    let normalizer = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
    let mut scan = Scan::default();
    // The instance sync folder can be inside the cloud folder. Those instances aren't synced files.
    let entries = walkdir::WalkDir::new(root).follow_links(false).into_iter().filter_entry(|entry| {
        let is_lists = entry.depth() == 1 && entry.file_name() == LISTS;
        let is_instance = entry.depth() > 0
            && entry.file_type().is_dir()
            && entry.path().join(crate::instance_sync::ID_FILE).is_file();
        // Half a world, if Pandora stopped while it restored a backup.
        let is_unfinished = entry.depth() > 0 && entry.file_name().to_string_lossy().starts_with(".restoring ");
        !is_lists && !is_instance && !is_unfinished
    });
    for entry in entries {
        let entry = entry.map_err(io::Error::other)?;
        if entry.depth() == 0 || (!entry.file_type().is_dir() && entry.file_name().to_str().is_some_and(is_ignored)) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        let Some(relative) = relative.to_str() else {
            log::warn!("Skipping {:?} in sync, its name isn't valid UTF-8", entry.path());
            continue;
        };
        if relative.ends_with(TEMP_SUFFIX) {
            continue;
        }
        let relative = if cfg!(windows) {
            relative.replace('\\', "/")
        } else if relative.contains('\\') {
            log::warn!("Skipping {:?} in sync, its name can't exist on Windows", entry.path());
            continue;
        } else {
            relative.to_string()
        };

        let mut composed = normalizer.normalize(&relative).into_owned();
        if composed != relative {
            if scan.files.contains_key(&composed) {
                // Both spellings are there, as two files.
                composed = relative;
            } else {
                scan.spelled.insert(composed.clone(), relative);
            }
        }
        if entry.file_type().is_symlink() {
            scan.links.insert(composed);
        } else if entry.file_type().is_file() {
            scan.files.insert(composed, FileStamp::of(&entry.metadata().map_err(io::Error::other)?));
        }
    }
    Ok(scan)
}

pub(crate) fn is_protected(relative: &str) -> bool {
    relative.split('/').any(|part| NEVER_DELETE.contains(&part))
}

fn folder_of(relative: &str) -> &str {
    relative.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn is_in(relative: &str, folder: &str) -> bool {
    relative.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// Copies `from` to a temporary file next to `to`, keeping its modification time, and returns the
/// temporary file.
fn copy_to_temp(from: &Path, to: &Path) -> io::Result<PathBuf> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut temp = to.as_os_str().to_owned();
    temp.push(TEMP_SUFFIX);
    let temp = PathBuf::from(temp);

    let copy = || {
        let before = std::fs::metadata(from)?;
        let copied = std::fs::copy(from, &temp)?;
        let after = std::fs::metadata(from)?;
        if copied != before.len() || after.len() != before.len() || after.modified()? != before.modified()? {
            return Err(io::Error::other("the file changed while it was copied"));
        }
        // A read-only copy couldn't be changed by the next sync.
        let mut permissions = std::fs::metadata(&temp)?.permissions();
        if permissions.readonly() {
            #[cfg(unix)]
            std::os::unix::fs::PermissionsExt::set_mode(
                &mut permissions,
                std::os::unix::fs::PermissionsExt::mode(&after.permissions()) | 0o200,
            );
            #[cfg(not(unix))]
            permissions.set_readonly(false);
            std::fs::set_permissions(&temp, permissions)?;
        }
        std::fs::File::options().write(true).open(&temp)?.set_modified(before.modified()?)
    };
    match copy() {
        Ok(()) => Ok(temp),
        Err(err) => {
            _ = std::fs::remove_file(&temp);
            Err(err)
        },
    }
}

/// Renames `from` to `to` in the keys of `files`, which are paths.
fn rename_in(files: &mut BTreeMap<String, FileStamp>, from: &str, to: &str) {
    *files = std::mem::take(files)
        .into_iter()
        .map(|(path, stamp)| match path.strip_prefix(from) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => (format!("{to}{rest}"), stamp),
            _ => (path, stamp),
        })
        .collect();
}

/// One of the two folders of a sync.
struct Side<'a> {
    root: &'a Path,
    scan: Scan,
    /// Set for an instance: see [`double_mods`].
    double: Option<BTreeSet<String>>,
    /// Where files go that are only on the other side, if that's not under their own name.
    new: BTreeMap<String, String>,
}

impl<'a> Side<'a> {
    fn new(root: &'a Path) -> io::Result<Self> {
        Ok(Self {
            root,
            scan: scan(root)?,
            double: None,
            new: BTreeMap::new(),
        })
    }

    fn path(&self, relative: &str) -> PathBuf {
        match self.new.get(relative) {
            Some(path) => self.root.join(path),
            None => self.scan.path(self.root, relative),
        }
    }

    fn ignore_switches(&mut self, double: &BTreeSet<String>) {
        self.scan.ignore_switches(double);
        self.double = Some(double.clone());
    }

    /// Whether the mod `relative` is listed as if it was on, but is off.
    fn is_off(&self, relative: &str) -> bool {
        self.scan
            .spelled
            .get(relative)
            .is_some_and(|spelled| spelled.ends_with(".disabled") && !relative.ends_with(".disabled"))
    }

    /// Mods that `other` gets from this side are on there if they're on here.
    fn pass_on_switches(&self, other: &mut Side) {
        for path in self
            .scan
            .files
            .keys()
            .filter(|path| !other.scan.files.contains_key(*path) && self.is_off(path))
        {
            let new = other.scan.path(Path::new(""), path).to_string_lossy().into_owned() + ".disabled";
            other.new.insert(path.clone(), new);
        }
    }

    /// Gives the file or folder `relative` another name, in the same folder.
    fn rename(&mut self, relative: &str, name: &str) -> io::Result<()> {
        let path = self.path(relative);
        std::fs::rename(&path, path.with_file_name(self.name_like(relative, name)))?;
        self.scan = scan(self.root)?;
        if let Some(double) = &self.double {
            self.scan.ignore_switches(double);
        }
        Ok(())
    }

    /// The name for `relative` to be renamed to `name`, so that a mod that's off stays off.
    fn name_like(&self, relative: &str, name: &str) -> String {
        if self.is_off(relative) {
            format!("{name}.disabled")
        } else {
            name.to_string()
        }
    }

    /// Whether there is something called exactly `name` next to `relative`. On Macs and Windows a
    /// name that only differs in case also seems to exist, but it's the same file.
    fn has_next_to(&self, relative: &str, name: &str) -> io::Result<bool> {
        let path = self.path(relative);
        let name = self.name_like(relative, name);
        for entry in std::fs::read_dir(path.parent().unwrap_or(self.root))? {
            if entry?.file_name() == *name {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// How one side changed a world or a database since the last sync.
#[derive(Default)]
struct UnitChange {
    exists: bool,
    changed: bool,
    newest: u64,
}

/// A sync that is running.
struct TwoWaySync<'a> {
    here: Side<'a>,
    there: Side<'a>,
    before: BTreeMap<String, FileStamp>,
    skip: &'a dyn Fn(&str) -> bool,
    trash: &'a FileBatch<'a>,
    summary: SyncSummary,
    /// Files and folders that something went wrong with, which are left alone.
    blocked: BTreeSet<String>,
    lists: BTreeMap<String, UnitList>,
    list_copies: Vec<(PathBuf, UnitList)>,
    origin: String,
    versions: BTreeMap<String, String>,
    waiting: BTreeMap<String, (u64, u64)>,
    /// Worlds and databases that were damaged in the cloud, which get the files of this computer.
    repair: BTreeSet<String>,
    /// Whether every world is gone here. In case that's no choice of the user, those in the cloud
    /// go to Recently deleted.
    no_worlds_here: bool,
}

/// What to do with a file.
enum Step {
    /// Nothing. This is what both sides had, for the next sync.
    Leave(Option<FileStamp>),
    CopyDown(FileStamp),
    /// With `keep_other`, the file that is replaced goes to Recently deleted.
    CopyUp {
        stamp: FileStamp,
        keep_other: bool,
    },
    DeleteHere,
    /// With `keep`, the file goes to Recently deleted.
    DeleteInCloud {
        keep: bool,
    },
}

impl TwoWaySync<'_> {
    fn block(&mut self, relative: &str, err: &io::Error) {
        log::error!("Unable to sync {relative:?}: {err}");
        self.summary.failed.push(format!("\"{relative}\": {err}"));
        self.blocked.insert(relative.to_string());
    }

    fn is_blocked(&self, relative: &str) -> bool {
        self.blocked.iter().any(|blocked| relative == blocked || is_in(relative, blocked))
    }

    fn is_left_alone(&self, relative: &str) -> bool {
        (self.skip)(relative) || self.here.scan.is_behind_link(relative) || self.there.scan.is_behind_link(relative)
    }

    /// Follows renames that only change upper and lower case as renames. Macs and Windows see both
    /// names as the same file, so copying one and deleting the other would delete the copy.
    fn follow_case_renames(&mut self) {
        let mut done = BTreeSet::new();
        loop {
            let (here, there) = (&self.here.scan.files, &self.there.scan.files);
            let only_there: BTreeMap<String, &String> = there
                .keys()
                .filter(|path| !here.contains_key(*path))
                .map(|path| (path.to_lowercase(), path))
                .collect();
            let found = here
                .keys()
                .filter(|path| !there.contains_key(*path) && !self.is_left_alone(path))
                .find_map(|here| {
                    let there = *only_there.get(&here.to_lowercase())?;
                    // The first folder on the way that has another name, or the file itself.
                    let same = here.split('/').zip(there.split('/')).take_while(|(here, there)| here == there).count();
                    let upto = |path: &str| path.split('/').take(same + 1).collect::<Vec<_>>().join("/");
                    let names = (upto(here), upto(there));
                    (!done.contains(&names) && !self.is_left_alone(there))
                        .then(|| (names, self.before.contains_key(there)))
                });
            let Some((names, renamed_here)) = found else {
                return;
            };
            done.insert(names.clone());
            let (here, there) = names;
            let (side, old, new) = if renamed_here {
                (&mut self.there, there, here)
            } else {
                (&mut self.here, here, there)
            };
            let name = new.rsplit('/').next().unwrap_or(&new);
            match side.has_next_to(&old, name).and_then(|taken| {
                if taken {
                    Ok(false)
                } else {
                    side.rename(&old, name).map(|()| true)
                }
            }) {
                Ok(true) => rename_in(&mut self.before, &old, &new),
                // They are two files after all.
                Ok(false) => {},
                Err(err) => {
                    self.block(&old, &err);
                    self.blocked.insert(new);
                },
            }
        }
    }

    /// The folders with a database, whose files only work together.
    fn databases(&self) -> BTreeSet<String> {
        let listed = self
            .lists
            .values()
            .filter(|list| list.is_readable())
            .map(|list| list.name.clone())
            .filter(|name| unit_of(&format!("{name}/_"), &BTreeSet::new()).is_none());
        self.here
            .scan
            .files
            .keys()
            .chain(self.there.scan.files.keys())
            .filter(|path| {
                is_protected(path) && path.ends_with("/CURRENT")
                    || path.ends_with(".sqlite") && path.split('/').any(|part| part == "Distant_Horizons_server_data")
            })
            .map(|path| folder_of(path).to_string())
            .chain(listed)
            .collect()
    }

    /// Leaves worlds and databases alone that haven't arrived completely, and finds those that two
    /// computers synced at the same time.
    fn check_lists(&mut self, databases: &BTreeSet<String>) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs());
        // By lowercase name: how it's spelled, and the files in the cloud, here and before.
        let mut units: BTreeMap<String, (BTreeSet<String>, [BTreeMap<String, FileStamp>; 3])> = BTreeMap::new();
        for (side, files) in [&self.there.scan.files, &self.here.scan.files, &self.before].into_iter().enumerate() {
            for (path, stamp) in files {
                if let Some(unit) =
                    unit_of(path, databases).filter(|_| !self.is_left_alone(path) && !self.is_blocked(path))
                {
                    let (spelled, files) = units.entry(unit.to_lowercase()).or_default();
                    spelled.insert(unit.to_string());
                    files[side].insert(path.to_lowercase(), *stamp);
                }
            }
        }
        for list in self.lists.values().filter(|list| list.is_readable()) {
            units
                .entry(list.name.to_lowercase())
                .or_insert_with(|| (BTreeSet::from([list.name.clone()]), Default::default()));
        }

        let mut waiting = BTreeMap::new();
        for (unit, (spelled, [files, here, before])) in units {
            if !same_files(&files, &here)
                && let Some(open) = spelled.iter().find(|unit| worlds::is_open(&self.here.path(unit))).cloned()
            {
                self.block(&open, &io::Error::other(OPEN));
                self.blocked.extend(spelled);
                waiting.extend(self.waiting.get(&unit).map(|since| (unit, *since)));
                continue;
            }
            let missing = UnitList {
                name: spelled.first().cloned().unwrap_or_default(),
                ..Default::default()
            };
            let list = match self.lists.get(&unit) {
                Some(list) => list,
                // The files can arrive before their list. Without any lists, no computer writes them.
                None if self.lists.is_empty()
                    || files.is_empty()
                    || same_files(&files, &before)
                    || same_files(&files, &here) =>
                {
                    continue;
                },
                None => &missing,
            };
            let version = self.versions.get(&unit);
            let is_ours = version == Some(&list.id) || list.id.starts_with(&self.origin);
            let is_whole = list.matches(&files);
            // If all of it is gone, somebody deleted it.
            if !is_whole && !(is_ours && files.is_empty()) {
                let mut hasher = std::hash::DefaultHasher::new();
                (&list.id, &files).hash(&mut hasher);
                let looks = hasher.finish();
                let since = self
                    .waiting
                    .get(&unit)
                    .filter(|(before, since)| *before == looks || (is_ours && *since == 0))
                    .map_or(now, |(_, since)| *since);
                let limit = if is_ours || !self.lists.contains_key(&unit) {
                    TAKE_AFTER_SECS
                } else {
                    GIVE_UP_AFTER_SECS
                };
                if now.saturating_sub(since) < limit {
                    log::info!("{:?} hasn't arrived completely in the cloud folder, leaving it alone", list.name);
                    waiting.insert(unit, (looks, since));
                    self.summary.waiting.push(list.name.clone());
                    self.blocked.extend(spelled);
                    continue;
                }
                if !self.lists.contains_key(&unit) {
                    continue;
                }
                if is_ours {
                    // Also if it was deleted here since then: the other computer still has its own.
                    if list.is_mixed(&files)
                        || self.list_copies.iter().any(|(_, copy)| copy.name.to_lowercase() == unit)
                    {
                        log::warn!(
                            "The cloud drive mixed two versions of {:?}, restoring this computer's version there",
                            list.name
                        );
                        self.repair.insert(unit);
                    }
                    continue;
                }
            } else if is_ours || version.is_none_or(|version| list.known.contains(version)) {
                continue;
            }
            // The version of this computer was replaced by one that isn't based on it. As if it was
            // never synced, both are kept.
            self.before.retain(|path, _| !spelled.iter().any(|unit| is_in(path, unit)));
        }
        self.waiting = waiting;
    }

    /// Writes down what `unit` is about to consist of in the cloud. That's done before its files
    /// are copied there, so that other computers wait for them.
    fn write_list(&mut self, unit: &str, files: BTreeMap<String, FileStamp>) -> io::Result<()> {
        let key = unit.to_lowercase();
        let mut known = self
            .lists
            .get(&key)
            .map(|list| [list.known.as_slice(), &[list.id.clone()]].concat())
            .unwrap_or_default();
        known.extend(self.versions.get(&key).filter(|version| !known.contains(version)).cloned());
        known.drain(..known.len().saturating_sub(50));
        let list = UnitList {
            name: unit.to_string(),
            id: format!("{}-{:016x}", self.origin, rand::random::<u64>()),
            known,
            files,
        };
        let path = UnitList::path(self.there.root, unit);
        std::fs::create_dir_all(path.parent().unwrap_or(self.there.root))?;
        crate::fs::write_safe(&path, &serde_json::to_vec(&list).map_err(io::Error::other)?)?;
        self.list_copies
            .retain(|(copy, list)| list.name.to_lowercase() != key || std::fs::remove_file(copy).is_err());
        self.versions.insert(key.clone(), list.id.clone());
        self.lists.insert(key, list);
        Ok(())
    }

    /// Makes sure that worlds and databases are synced as a whole.
    fn keep_units_whole(&mut self, databases: &BTreeSet<String>) {
        let mut units: BTreeMap<String, [UnitChange; 2]> = BTreeMap::new();
        for (index, (side, other)) in [(&self.here, &self.there), (&self.there, &self.here)].into_iter().enumerate() {
            for (path, stamp) in &side.scan.files {
                let Some(unit) =
                    unit_of(path, databases).filter(|_| !self.is_left_alone(path) && !self.is_blocked(path))
                else {
                    continue;
                };
                let change = &mut units.entry(unit.to_string()).or_default()[index];
                change.exists = true;
                change.newest = change.newest.max(stamp.modified);
                change.changed |= !other.scan.files.get(path).is_some_and(|other| other.same_as(stamp))
                    && !self.before.get(path).is_some_and(|before| before.same_as(stamp));
            }
        }

        for (unit, [here, there]) in units {
            if self.repair.contains(&unit.to_lowercase()) {
                continue;
            }
            if here.exists && there.exists && here.changed && there.changed {
                let (folder, name) = unit.rsplit_once('/').unwrap_or(("", &unit));
                let older = (2..)
                    .map(|n| format!("{name} ({n})"))
                    .find(|new| {
                        [&self.here, &self.there]
                            .into_iter()
                            .all(|side| !side.path(&unit).with_file_name(new).exists())
                    })
                    .unwrap_or_default();
                let side = if here.newest <= there.newest {
                    &mut self.here
                } else {
                    &mut self.there
                };
                match side.rename(&unit, &older) {
                    Ok(()) => {
                        // Now each of the two is only on one side, and new.
                        self.before.retain(|path, _| !is_in(path, &unit));
                        let older = if folder.is_empty() {
                            older
                        } else {
                            format!("{folder}/{older}")
                        };
                        self.summary.conflicts.push((unit, older));
                    },
                    Err(err) => self.block(&unit, &err),
                }
            } else if here.exists != there.exists && (here.changed || there.changed) {
                // Deleted on one side, but used on the other since. Then all of it comes back, not
                // only the files that changed.
                self.before.retain(|path, _| !is_in(path, &unit));
            }
        }
    }

    fn step(&self, relative: &str, kept_folders: [&BTreeSet<&str>; 2], repair: bool) -> Step {
        let here = self.here.scan.files.get(relative).copied();
        let there = self.there.scan.files.get(relative).copied();
        let before = self.before.get(relative).copied();
        let changed = |now: FileStamp| before.is_none_or(|before| !now.same_as(&before));
        let [folders_here, folders_there] = kept_folders;

        match (here, there) {
            (Some(here), Some(there)) if here.same_as(&there) => Step::Leave(Some(here)),
            (Some(here), there) if repair => Step::CopyUp {
                stamp: here,
                keep_other: there.is_some(),
            },
            (None, Some(_)) if repair && !is_protected(relative) => Step::DeleteInCloud { keep: true },
            (Some(here), Some(there)) => match (changed(here), changed(there)) {
                (false, true) => Step::CopyDown(there),
                (true, false) => Step::CopyUp {
                    stamp: here,
                    keep_other: false,
                },
                // Changed on both sides, or never synced before: the newer one wins.
                _ if there.modified > here.modified => Step::CopyDown(there),
                _ => Step::CopyUp {
                    stamp: here,
                    keep_other: true,
                },
            },
            (None, Some(there)) if changed(there) => Step::CopyDown(there),
            (None, Some(there)) if is_protected(relative) => {
                if folders_here.contains(folder_of(relative)) {
                    Step::Leave(before)
                } else {
                    Step::CopyDown(there)
                }
            },
            (None, Some(_)) => Step::DeleteInCloud {
                keep: self.no_worlds_here && unit_of(relative, &BTreeSet::new()).is_some(),
            },
            (Some(here), None) if changed(here) => Step::CopyUp {
                stamp: here,
                keep_other: false,
            },
            (Some(here), None) if is_protected(relative) => {
                if folders_there.contains(folder_of(relative)) {
                    Step::Leave(before)
                } else {
                    Step::CopyUp {
                        stamp: here,
                        keep_other: false,
                    }
                }
            },
            (Some(_), None) => Step::DeleteHere,
            (None, None) => Step::Leave(None),
        }
    }

    /// Copies what `step` needs to a temporary file, without changing anything else.
    fn prepare(&self, relative: &str, step: &Step) -> io::Result<Option<PathBuf>> {
        let (here, there) = (self.here.path(relative), self.there.path(relative));
        match step {
            Step::CopyDown(_) => copy_to_temp(&there, &here).map(Some),
            Step::CopyUp { keep_other, .. } => {
                if there.to_string_lossy().chars().count() > MAX_CLOUD_PATH {
                    return Err(io::Error::other("its path is too long for cloud drives"));
                }
                if *keep_other {
                    self.trash.copy_in(&there, relative)?;
                }
                copy_to_temp(&here, &there).map(Some)
            },
            Step::DeleteInCloud { keep: true } => self.trash.copy_in(&there, relative).map(|()| None),
            _ => Ok(None),
        }
    }

    /// Whether the files of a world or database are still what they were when the sync started, and
    /// no game has opened it.
    fn check_unchanged(&self, unit: &str, steps: &BTreeMap<String, Step>) -> io::Result<()> {
        if steps.values().all(|step| matches!(step, Step::Leave(_))) {
            return Ok(());
        }
        if worlds::is_open(&self.here.path(unit)) {
            return Err(io::Error::other(OPEN));
        }
        for (path, side) in steps.keys().flat_map(|path| [(path, &self.here), (path, &self.there)]) {
            let now = std::fs::metadata(side.path(path)).ok().map(|metadata| FileStamp::of(&metadata));
            if now != side.scan.files.get(path).copied() {
                return Err(io::Error::other("it changed during the sync"));
            }
        }
        Ok(())
    }

    /// Returns what both sides have now.
    fn finish(&mut self, relative: &str, step: &Step, temp: Option<&Path>) -> io::Result<Option<FileStamp>> {
        let (here, there) = (self.here.path(relative), self.there.path(relative));
        let rename = |to: &Path| temp.map_or(Ok(()), |temp| std::fs::rename(temp, to));
        match step {
            Step::Leave(stamp) => return Ok(*stamp),
            Step::CopyDown(stamp) => {
                self.trash.move_in(&here)?;
                rename(&here)?;
                self.summary.copied_down += 1;
                return Ok(Some(*stamp));
            },
            Step::CopyUp { stamp, .. } => {
                rename(&there)?;
                self.summary.copied_up += 1;
                return Ok(Some(*stamp));
            },
            Step::DeleteHere => {
                self.trash.move_in(&here)?;
                self.summary.deleted_here += 1;
            },
            Step::DeleteInCloud { .. } => {
                std::fs::remove_file(&there)?;
                self.summary.deleted_in_cloud += 1;
            },
        }
        Ok(None)
    }

    /// Undoes the changes to `replaced`, and to `failed` if it's gone.
    fn put_back(&mut self, failed: &str, replaced: &[&String]) {
        let failed = Some(self.here.path(failed)).filter(|path| !path.exists());
        let replaced = replaced
            .iter()
            .map(|path| self.here.path(path))
            .inspect(|path| _ = std::fs::remove_file(path));
        for path in replaced.chain(failed) {
            if let Err(err) = self.trash.put_back(&path) {
                log::error!("Unable to put {path:?} back from Recently deleted: {err}");
            }
        }
    }

    fn run(&mut self) -> BTreeMap<String, FileStamp> {
        self.follow_case_renames();
        let databases = self.databases();
        self.check_lists(&databases);
        self.keep_units_whole(&databases);
        self.here.pass_on_switches(&mut self.there);
        self.there.pass_on_switches(&mut self.here);

        // The files of a world or database together, and every other file by itself.
        let mut groups: BTreeMap<String, BTreeMap<String, Step>> = BTreeMap::new();
        let mut now = BTreeMap::new();
        {
            let (here, there) = (&self.here.scan.files, &self.there.scan.files);
            let kept = |files: &'_ BTreeMap<String, FileStamp>| -> BTreeSet<String> {
                files
                    .keys()
                    .filter(|path| is_protected(path))
                    .map(|path| folder_of(path).to_string())
                    .collect()
            };
            let (kept_here, kept_there) = (kept(here), kept(there));
            let kept = [
                &kept_here.iter().map(String::as_str).collect(),
                &kept_there.iter().map(String::as_str).collect(),
            ];
            let paths: BTreeSet<&String> = here.keys().chain(there.keys()).chain(self.before.keys()).collect();
            for path in paths {
                // What is behind a link isn't known, so it's forgotten. If the link is removed
                // later, the files are new instead of deleted.
                if self.is_left_alone(path) {
                    continue;
                }
                if self.is_blocked(path) {
                    now.extend(self.before.get(path).map(|before| (path.clone(), *before)));
                    continue;
                }
                let group = unit_of(path, &databases).unwrap_or(path).to_string();
                let repair = self.repair.contains(&group.to_lowercase());
                groups.entry(group).or_default().insert(path.clone(), self.step(path, kept, repair));
            }
        }

        for (group, steps) in groups {
            // All copies are made before anything is replaced or deleted. A file in the cloud may
            // not be on this computer yet, and can't be downloaded while offline.
            let mut temps = BTreeMap::new();
            let prepared = steps.iter().try_for_each(|(path, step)| {
                temps.extend(self.prepare(path, step)?.map(|temp| (path.clone(), temp)));
                Ok(())
            });
            let is_unit = steps.keys().next().is_some_and(|path| unit_of(path, &databases).is_some());
            let prepared = prepared.and_then(|()| {
                if is_unit {
                    self.check_unchanged(&group, &steps)
                } else {
                    Ok(())
                }
            });
            if let Err(err) = prepared {
                temps.values().for_each(|temp| _ = std::fs::remove_file(temp));
                self.block(&group, &err);
                now.extend(
                    steps
                        .into_keys()
                        .filter_map(|path| self.before.get(&path).map(|before| (path.clone(), *before))),
                );
                continue;
            }
            if is_unit {
                let in_cloud: BTreeMap<_, _> = steps
                    .iter()
                    .filter_map(|(path, step)| {
                        Some((
                            path.to_lowercase(),
                            match step {
                                Step::Leave(_) => self.there.scan.files.get(path).copied()?,
                                Step::CopyDown(stamp) | Step::CopyUp { stamp, .. } => *stamp,
                                Step::DeleteHere | Step::DeleteInCloud { .. } => return None,
                            },
                        ))
                    })
                    .collect();
                let changes_cloud = steps
                    .values()
                    .any(|step| matches!(step, Step::CopyUp { .. } | Step::DeleteInCloud { .. }))
                    || self.summary.conflicts.iter().any(|(_, older)| *older == group);
                let list = self.lists.get(&group.to_lowercase());
                if changes_cloud || list.is_some_and(|list| !list.matches(&in_cloud)) {
                    if let Err(err) = self.write_list(&group, in_cloud) {
                        log::warn!("Unable to write the file list of {group:?}: {err}");
                    }
                } else if let Some(list) = list {
                    self.versions.insert(group.to_lowercase(), list.id.clone());
                }
            }
            let mut worked = true;
            // Files of a world that were replaced or deleted here.
            let mut replaced = Vec::new();
            for (path, step) in &steps {
                let temp = temps.get(path);
                let is_local = is_unit && matches!(step, Step::CopyDown(_) | Step::DeleteHere);
                match self.finish(path, step, temp.map(PathBuf::as_path)) {
                    Ok(stamp) => {
                        now.extend(stamp.map(|stamp| (path.clone(), stamp)));
                        replaced.extend(is_local.then_some(path));
                    },
                    Err(err) if is_local => {
                        // Half a world here is worse than an old one, so all of it is put back.
                        self.block(&group, &err);
                        temps.values().for_each(|temp| _ = std::fs::remove_file(temp));
                        self.put_back(path, &replaced);
                        now.retain(|path, _| !steps.contains_key(path));
                        now.extend(
                            steps
                                .keys()
                                .filter_map(|path| self.before.get(path).map(|before| (path.clone(), *before))),
                        );
                        worked = false;
                        break;
                    },
                    Err(err) => {
                        temp.map(std::fs::remove_file);
                        self.block(path, &err);
                        now.extend(self.before.get(path).map(|before| (path.clone(), *before)));
                        worked = false;
                    },
                }
            }
            if is_unit && !worked {
                // Some of it is missing in the cloud, which the next sync makes up for right away.
                self.waiting.insert(group.to_lowercase(), (0, 0));
            }
        }
        now
    }
}

/// The folder of the world or database that `relative` is in.
fn unit_of<'a>(relative: &'a str, databases: &BTreeSet<String>) -> Option<&'a str> {
    let inner = relative.strip_prefix(".minecraft/").unwrap_or(relative);
    if let Some((folder, rest)) = inner.split_once('/')
        && WHOLE_FOLDERS.contains(&folder)
        && let Some((_, file)) = rest.split_once('/')
    {
        return Some(&relative[..relative.len() - file.len() - 1]);
    }
    Some(folder_of(relative)).filter(|folder| databases.contains(*folder))
}

/// Syncs `local` and `cloud` both ways. Local files that are replaced or deleted go to `trash`.
/// Files that `skip` picks, and files behind a link on either side, are left alone.
pub fn two_way_sync(
    local: &Path,
    cloud: &Path,
    state: &mut SyncState,
    skip: &dyn Fn(&str) -> bool,
    trash: &FileBatch,
) -> io::Result<SyncSummary> {
    sync_folders(local, cloud, state, skip, trash, false)
}

/// Like [`two_way_sync`], for an instance. Turning a mod on or off isn't a change, so every computer
/// has its own mods on. A mod that is new on one side starts there like it is on the other.
pub fn two_way_sync_instance(
    local: &Path,
    cloud: &Path,
    state: &mut SyncState,
    skip: &dyn Fn(&str) -> bool,
    trash: &FileBatch,
) -> io::Result<SyncSummary> {
    sync_folders(local, cloud, state, skip, trash, true)
}

fn sync_folders(
    local: &Path,
    cloud: &Path,
    state: &mut SyncState,
    skip: &dyn Fn(&str) -> bool,
    trash: &FileBatch,
    is_instance: bool,
) -> io::Result<SyncSummary> {
    if state.origin.is_empty() {
        state.origin = format!("{:016x}", rand::random::<u64>());
    }
    let (lists, list_copies) = UnitList::read_all(cloud);
    if !cloud.is_dir() {
        return Err(io::Error::other(format!("The cloud folder {cloud:?} isn't there")));
    }
    std::fs::create_dir_all(local)?;
    let (mut here, mut there) = (Side::new(local)?, Side::new(cloud)?);
    if is_instance {
        let double = double_mods([&here.scan.files, &there.scan.files, &state.files].into_iter());
        here.ignore_switches(&double);
        there.ignore_switches(&double);
        // Earlier versions of Pandora wrote these down under their own names.
        as_if_on(&mut state.files, &double);
    }

    // An empty side that held files at the last sync is far more likely an unmounted or
    // unsynced folder than a deliberate delete of everything, so stop instead.
    // Their lists tell if another computer did delete all worlds.
    let is_emptied = !lists.is_empty() && lists.values().all(|list| list.is_readable() && list.files.is_empty());
    // Pandora's own files don't count, because it makes those itself.
    let had_others = state.files.keys().any(|path| !own_synced::is_own(path));
    let is_missing = |path: &String| had_others && own_synced::is_own(path);
    let is_missing_there = there.scan.files.keys().all(|path| skip(path) || is_missing(path)) && !is_emptied;
    if state.files.keys().any(|path| !skip(path)) && (here.scan.files.keys().all(is_missing) || is_missing_there) {
        return Err(io::Error::other(
            "One side of the sync is empty although it had files before, so nothing was synced",
        ));
    }

    let no_worlds_here = !here
        .scan
        .files
        .keys()
        .any(|path| !skip(path) && unit_of(path, &BTreeSet::new()).is_some());

    let mut sync = TwoWaySync {
        no_worlds_here,
        here,
        there,
        skip,
        trash,
        before: std::mem::take(&mut state.files),
        summary: SyncSummary::default(),
        blocked: BTreeSet::new(),
        lists,
        list_copies,
        origin: state.origin.clone(),
        versions: std::mem::take(&mut state.versions),
        waiting: std::mem::take(&mut state.waiting),
        repair: BTreeSet::new(),
    };
    state.files = sync.run();
    state.versions = std::mem::take(&mut sync.versions);
    state.waiting = std::mem::take(&mut sync.waiting);
    for (side, deleted) in [
        (&sync.here, sync.summary.deleted_here),
        (&sync.there, sync.summary.deleted_in_cloud),
    ] {
        if deleted > 0 {
            remove_empty_worlds(side);
        }
    }
    Ok(sync.summary)
}

/// Removes the empty folders that deleted worlds leave behind, which would show up as broken worlds.
fn remove_empty_worlds(side: &Side) {
    for saves in WHOLE_FOLDERS.iter().copied().chain([".minecraft/saves"]) {
        if side.scan.is_behind_link(saves) {
            continue;
        }
        for entry in std::fs::read_dir(side.root.join(saves)).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|file_type| file_type.is_dir())
                && walkdir::WalkDir::new(entry.path()).into_iter().all(|entry| {
                    entry.is_ok_and(|entry| {
                        entry.file_type().is_dir() || entry.file_name().to_str().is_some_and(is_ignored)
                    })
                })
            {
                _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn state_path(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join(STATE_FILE)
}

/// When the last sync was.
pub fn last_sync(directories: &LauncherDirectories) -> Option<SystemTime> {
    std::fs::metadata(state_path(directories)).ok()?.modified().ok()
}

pub fn load_state(directories: &LauncherDirectories) -> SyncState {
    std::fs::read(state_path(directories))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save_state(directories: &LauncherDirectories, state: &SyncState) -> io::Result<()> {
    let bytes = serde_json::to_vec(state).map_err(io::Error::other)?;
    crate::fs::write_safe(&state_path(directories), &bytes)
}

/// The parts of the backend that sync uses, so it can run on its own task.
#[derive(Clone)]
pub struct SyncContext {
    directories: Arc<LauncherDirectories>,
    config: Arc<Mutex<Persistent<BackendConfig>>>,
    instance_state: Arc<RwLock<BackendStateInstances>>,
    send: FrontendHandle,
}

impl SyncContext {
    pub fn new(backend: &BackendState) -> Self {
        Self {
            directories: backend.directories.clone(),
            config: backend.config.clone(),
            instance_state: backend.instance_state.clone(),
            send: backend.send.clone(),
        }
    }

    fn any_instance_running(&self) -> bool {
        self.instance_state.read().instances.iter().any(Instance::uses_files)
    }

    /// If the synced folder is still a link into the cloud folder (how it worked before), turns
    /// it into a plain local folder and remembers the link's target as the cloud folder.
    /// The files are copied down by the next sync.
    fn unlink_synced_dir(&self) -> io::Result<()> {
        let synced_dir = &*self.directories.synced_dir;

        #[cfg(unix)]
        let target = match std::fs::symlink_metadata(synced_dir) {
            Ok(metadata) if metadata.file_type().is_symlink() => Some(std::fs::read_link(synced_dir)?),
            _ => None,
        };
        #[cfg(windows)]
        let target = if junction::exists(synced_dir).unwrap_or(false) {
            Some(junction::get_target(synced_dir)?)
        } else {
            None
        };

        let Some(target) = target else {
            return Ok(());
        };
        let target = if target.is_absolute() {
            target
        } else {
            synced_dir.parent().unwrap_or(Path::new(".")).join(target)
        };

        log::info!(
            "The synced folder links to {target:?}; making it a local folder that syncs with {target:?} while no game runs"
        );
        self.config.lock().modify(|config| {
            if config.cloud_folder.is_none() {
                config.cloud_folder = Some(target.clone());
            }
        });

        #[cfg(unix)]
        std::fs::remove_file(synced_dir)?;
        #[cfg(windows)]
        {
            junction::delete(synced_dir)?;
            _ = std::fs::remove_dir(synced_dir);
        }
        std::fs::create_dir_all(synced_dir)
    }

    /// Syncs with the cloud folder, if one is set and no game is running.
    /// Waits for any sync already running.
    pub async fn sync_now(self, reason: &'static str) {
        let _pending = PendingSync::new();
        let _guard = SYNC_LOCK.lock().await;

        let Some(cloud) = self.config.lock().get().cloud_folder.clone() else {
            return;
        };
        if self.any_instance_running() {
            log::info!("Not syncing with the cloud folder ({reason}): a game is running");
            return;
        }

        let directories = self.directories.clone();
        let config = self.config.lock().get().clone();
        let result = tokio::task::spawn_blocking(move || {
            let synced_dir = directories.synced_dir.clone();
            let mut state = load_state(&directories);
            own_synced::prepare(&directories, &cloud, &state, &config);
            let trash = FileBatch::new(&directories, &synced_dir, "Synced files".to_string());
            let summary =
                two_way_sync(&synced_dir, &cloud, &mut state, &|path| own_synced::is_off(path, &config), &trash)?;
            save_state(&directories, &state)?;
            Ok::<_, io::Error>(summary)
        })
        .await;

        match result {
            Ok(Ok(summary)) => {
                log::info!("Synced with the cloud folder ({reason}): {summary:?}");
                if summary.deleted_here > 0 {
                    self.send.send_info(format!(
                        "{} synced files deleted on another computer were moved to Recently Deleted",
                        summary.deleted_here
                    ));
                }
                summary
                    .conflict_messages()
                    .chain(summary.waiting_message())
                    .for_each(|message| self.send.send_warning(message));
                if let Some(error) = summary.error() {
                    self.send.send_error(error);
                }
            },
            Ok(Err(err)) => self.send.send_error(format!("Unable to sync with the cloud folder: {err}")),
            Err(err) => log::error!("Cloud sync task failed: {err}"),
        }
    }

    /// Run once when the launcher starts: moves away from the old live link, then syncs.
    pub async fn startup(self) {
        if let Err(err) = self.unlink_synced_dir() {
            self.send.send_error(format!("Unable to make the synced folder local: {err}"));
            return;
        }
        self.sync_now("launcher started").await;
    }

    /// Sets the cloud folder chosen in the settings, and syncs with it.
    pub async fn set_cloud_folder(self, folder: PathBuf) {
        {
            let _guard = SYNC_LOCK.lock().await;
            if let Err(err) = self.unlink_synced_dir() {
                self.send.send_error(format!("Unable to make the synced folder local: {err}"));
                return;
            }
            if are_nested(&folder, &self.directories.synced_dir) {
                self.send
                    .send_warning("The cloud folder and Pandora's own synced folder can't be inside each other");
                return;
            }
            // A different cloud folder starts from scratch: nothing in it was synced before.
            _ = std::fs::remove_file(state_path(&self.directories));
            self.config.lock().modify(|config| config.cloud_folder = Some(folder));
        }
        self.sync_now("cloud folder changed").await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pandora-cloud-sync-{test}-{}", std::process::id()));
            _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("local")).unwrap();
            std::fs::create_dir_all(path.join("cloud")).unwrap();
            Self(path)
        }
        fn local(&self) -> PathBuf {
            self.0.join("local")
        }
        fn cloud(&self) -> PathBuf {
            self.0.join("cloud")
        }
        /// What's in Recently deleted, by its path in the synced folder.
        fn trashed(&self) -> BTreeMap<String, String> {
            let folder = crate::recently_deleted::folder(&LauncherDirectories::new(self.0.clone().into()));
            std::fs::read_dir(folder)
                .into_iter()
                .flatten()
                .flatten()
                .flat_map(|entry| texts(&entry.path()))
                .collect()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: PathBuf, text: &str, seconds_ago: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let time = SystemTime::now() - Duration::from_secs(seconds_ago);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
    }

    fn read(path: PathBuf) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    /// Every file in a folder with its text.
    fn texts(root: &Path) -> BTreeMap<String, String> {
        walkdir::WalkDir::new(root)
            .into_iter()
            .flatten()
            .filter(|entry| entry.file_type().is_file())
            .filter(|entry| !entry.path().starts_with(root.join(LISTS)))
            .map(|entry| {
                (
                    entry.path().strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/"),
                    read(entry.path().into()).unwrap(),
                )
            })
            .collect()
    }

    /// A change in the cloud folder by a Pandora that doesn't write lists.
    fn forget_lists(dir: &TempDir) {
        _ = std::fs::remove_dir_all(dir.cloud().join(LISTS));
    }

    fn map(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        files.iter().map(|(path, text)| (path.to_string(), text.to_string())).collect()
    }

    fn try_run(dir: &TempDir, state: &mut SyncState) -> io::Result<SyncSummary> {
        let directories = LauncherDirectories::new(dir.0.clone().into());
        let local = dir.local();
        let trash = FileBatch::new(&directories, &local, "Synced files".to_string());
        two_way_sync(&local, &dir.cloud(), state, &|_| false, &trash)
    }

    fn run(dir: &TempDir, state: &mut SyncState) -> SyncSummary {
        try_run(dir, state).unwrap()
    }

    #[test]
    fn first_sync_copies_both_ways() {
        let dir = TempDir::new("first");
        write(dir.local().join("saves/a/a.dat"), "local", 100);
        write(dir.cloud().join(".voxy/db/1.sst"), "cloud", 100);
        let mut state = SyncState::default();
        let summary = run(&dir, &mut state);
        assert_eq!(
            summary,
            SyncSummary {
                copied_down: 1,
                copied_up: 1,
                ..Default::default()
            }
        );
        assert!(dir.trashed().is_empty());
        assert_eq!(read(dir.cloud().join("saves/a/a.dat")).as_deref(), Some("local"));
        assert_eq!(read(dir.local().join(".voxy/db/1.sst")).as_deref(), Some("cloud"));
        assert_eq!(state.files.len(), 2);

        // Nothing changed, so a second sync does nothing.
        assert_eq!(run(&dir, &mut state), SyncSummary::default());
    }

    #[test]
    fn changes_flow_from_the_side_that_changed() {
        let dir = TempDir::new("changes");
        write(dir.local().join("config/a.toml"), "v1", 1000);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        // Another computer changed the cloud copy, even with an older clock.
        write(dir.cloud().join("config/a.toml"), "v2 from cloud", 2000);
        assert_eq!(run(&dir, &mut state).copied_down, 1);
        assert_eq!(dir.trashed(), map(&[("config/a.toml", "v1")]));
        assert_eq!(read(dir.local().join("config/a.toml")).as_deref(), Some("v2 from cloud"));

        // Then this computer changed it.
        write(dir.local().join("config/a.toml"), "v3 local", 10);
        assert_eq!(run(&dir, &mut state).copied_up, 1);
        assert_eq!(read(dir.cloud().join("config/a.toml")).as_deref(), Some("v3 local"));
    }

    #[test]
    fn deletes_follow_but_never_in_voxy() {
        let dir = TempDir::new("deletes");
        write(dir.local().join("config/old.dat"), "x", 100);
        write(dir.local().join("config/keep.dat"), "k", 100);
        write(dir.local().join(".voxy/db/1.sst"), "v", 100);
        write(dir.local().join("config/c.toml"), "c", 100);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        // Deleted on this computer: goes from the cloud too.
        std::fs::remove_file(dir.local().join("config/old.dat")).unwrap();
        // Deleted on another computer: goes from here too, into Recently deleted.
        std::fs::remove_file(dir.cloud().join("config/c.toml")).unwrap();
        // Voxy data deleted in the cloud is copied back up instead.
        std::fs::remove_dir_all(dir.cloud().join(".voxy")).unwrap();

        let summary = run(&dir, &mut state);
        assert_eq!((summary.deleted_in_cloud, summary.deleted_here), (1, 1));
        assert_eq!(dir.trashed(), map(&[("config/c.toml", "c")]));
        assert_eq!(texts(&dir.local()), map(&[(".voxy/db/1.sst", "v"), ("config/keep.dat", "k")]));
        assert_eq!(texts(&dir.cloud()), texts(&dir.local()));
    }

    #[test]
    fn empty_side_stops_the_sync() {
        let dir = TempDir::new("empty");
        write(dir.local().join("saves/a/a.dat"), "a", 100);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        // The cloud folder looks empty, as when OneDrive isn't mounted: nothing may be deleted.
        std::fs::remove_dir_all(dir.cloud()).unwrap();
        std::fs::create_dir_all(dir.cloud()).unwrap();
        assert!(try_run(&dir, &mut state).is_err());
        assert!(dir.local().join("saves/a/a.dat").exists());

        // A missing cloud folder stops it too.
        std::fs::remove_dir_all(dir.cloud()).unwrap();
        assert!(try_run(&dir, &mut state).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_links() {
        let dir = TempDir::new("links");
        write(dir.0.join("elsewhere/a.dat"), "linked", 100);
        write(dir.local().join("mods/a.jar"), "jar", 100);
        std::os::unix::fs::symlink(dir.0.join("elsewhere"), dir.local().join("saves")).unwrap();
        write(dir.cloud().join("saves/a.dat"), "from another computer", 10);
        let mut state = SyncState::default();
        assert_eq!(
            run(&dir, &mut state),
            SyncSummary {
                copied_up: 1,
                ..Default::default()
            }
        );
        assert_eq!(read(dir.0.join("elsewhere/a.dat")).as_deref(), Some("linked"));
        assert_eq!(read(dir.cloud().join("saves/a.dat")).as_deref(), Some("from another computer"));
    }

    /// Turning a synced folder off for an instance removes the link, which isn't a delete.
    #[cfg(unix)]
    #[test]
    fn removing_a_link_deletes_nothing() {
        let dir = TempDir::new("unlink");
        write(dir.local().join("saves/World/level.dat"), "world", 100);
        write(dir.local().join("mods/a.jar"), "jar", 100);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        std::fs::rename(dir.local().join("saves"), dir.0.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(dir.0.join("elsewhere"), dir.local().join("saves")).unwrap();
        run(&dir, &mut state);
        std::fs::remove_file(dir.local().join("saves")).unwrap();
        run(&dir, &mut state);
        assert_eq!(read(dir.cloud().join("saves/World/level.dat")).as_deref(), Some("world"));
    }

    #[test]
    fn edited_on_both_sides_newer_wins_and_older_is_kept() {
        let dir = TempDir::new("conflict");
        write(dir.local().join("options.txt"), "base", 1000);
        write(dir.local().join("servers.dat"), "base", 1000);
        let mut state = SyncState::default();
        run(&dir, &mut state);

        write(dir.local().join("options.txt"), "local edit", 500);
        write(dir.cloud().join("options.txt"), "cloud edit, newer", 100);
        write(dir.local().join("servers.dat"), "local edit, newer", 100);
        write(dir.cloud().join("servers.dat"), "cloud edit", 500);
        run(&dir, &mut state);
        assert_eq!(
            texts(&dir.local()),
            map(&[
                ("options.txt", "cloud edit, newer"),
                ("servers.dat", "local edit, newer")
            ])
        );
        assert_eq!(texts(&dir.cloud()), texts(&dir.local()));
        assert_eq!(dir.trashed(), map(&[("options.txt", "local edit"), ("servers.dat", "cloud edit")]));
    }

    /// OneDrive can list a file that it can't download right now. A folder where the temporary
    /// file goes makes the copy fail in the same place.
    fn block_copy_to(path: PathBuf) -> PathBuf {
        let mut temp = path.into_os_string();
        temp.push(".pandora-sync-tmp");
        let temp = PathBuf::from(temp);
        std::fs::create_dir_all(&temp).unwrap();
        temp
    }

    #[test]
    fn a_failed_download_changes_nothing_and_the_rest_still_syncs() {
        let dir = TempDir::new("failed");
        for file in [
            "config/a.toml",
            "options.txt",
            "saves/World/level.dat",
            "saves/World/region/r.mca",
        ] {
            write(dir.local().join(file), "old", 1000);
        }
        let mut state = SyncState::default();
        run(&dir, &mut state);
        for file in [
            "config/a.toml",
            "options.txt",
            "saves/World/level.dat",
            "saves/World/region/r.mca",
        ] {
            write(dir.cloud().join(file), "newer", 100);
        }
        forget_lists(&dir);
        let blocks = [
            block_copy_to(dir.local().join("config/a.toml")),
            block_copy_to(dir.local().join("saves/World/region/r.mca")),
        ];

        let failed = try_run(&dir, &mut state).map(|summary| summary.failed.len());
        assert_eq!(read(dir.local().join("config/a.toml")).as_deref(), Some("old"));
        assert_eq!(read(dir.local().join("options.txt")).as_deref(), Some("newer"));
        // Never half of a world.
        assert_eq!(read(dir.local().join("saves/World/level.dat")).as_deref(), Some("old"));
        assert_eq!(failed.unwrap(), 2);

        blocks.iter().for_each(|block| std::fs::remove_dir_all(block).unwrap());
        assert_eq!(run(&dir, &mut state).copied_down, 3);
        assert_eq!(texts(&dir.cloud()), texts(&dir.local()));
        assert_eq!(read(dir.local().join("saves/World/level.dat")).as_deref(), Some("newer"));
    }

    #[test]
    fn a_path_that_would_stop_onedrive_is_not_copied_up() {
        let dir = TempDir::new("long");
        let long = format!("saves/World/{}/a.txt", ["d"; 6].map(|name| name.repeat(60)).join("/"));
        for file in ["saves/World/level.dat", long.as_str(), "options.txt"] {
            write(dir.local().join(file), "text", 1000);
        }
        let mut state = SyncState::default();

        let failed = try_run(&dir, &mut state).unwrap().failed;
        assert_eq!(failed, ["\"saves/World\": its path is too long for cloud drives"]);
        assert_eq!(texts(&dir.cloud()), map(&[("options.txt", "text")]));
        assert!(!dir.cloud().join("saves/World").join("d".repeat(60)).exists());
        assert_eq!(read(dir.local().join(&long)).as_deref(), Some("text"));
    }

    #[test]
    fn a_rename_that_only_changes_case_is_a_rename() {
        for (from, to, file) in [
            ("config/mod.toml", "config/Mod.toml", ""),
            ("saves/new world", "saves/New World", "/level.dat"),
        ] {
            for renamed_here in [true, false] {
                let dir = TempDir::new("case");
                write(dir.local().join(format!("{from}{file}")), "x", 1000);
                write(dir.local().join("options.txt"), "o", 1000);
                let mut state = SyncState::default();
                run(&dir, &mut state);

                let side = if renamed_here { dir.local() } else { dir.cloud() };
                std::fs::rename(side.join(from), side.join(to)).unwrap();
                assert_eq!(run(&dir, &mut state), SyncSummary::default());
                for side in [dir.local(), dir.cloud()] {
                    assert_eq!(texts(&side), map(&[(&format!("{to}{file}"), "x"), ("options.txt", "o")]));
                }
                assert_eq!(run(&dir, &mut state), SyncSummary::default());
                assert!(dir.trashed().is_empty());
            }
        }
    }

    /// Macs and cloud drives can store an accented letter in two ways.
    #[test]
    fn accented_names_are_the_same_file() {
        let dir = TempDir::new("accents");
        write(dir.local().join("saves/S\u{301}wiat/level.dat"), "x", 1000);
        write(dir.cloud().join("saves/\u{15a}wiat/level.dat"), "x", 1000);
        let mut state = SyncState::default();
        assert_eq!(run(&dir, &mut state), SyncSummary::default());
        write(dir.local().join("saves/S\u{301}wiat/level.dat"), "played", 10);
        assert_eq!(run(&dir, &mut state).copied_up, 1);
        assert_eq!(texts(&dir.cloud()), map(&[("saves/\u{15a}wiat/level.dat", "played")]));
    }

    #[test]
    fn a_world_played_on_two_computers_is_never_mixed() {
        for newer_here in [true, false] {
            let dir = TempDir::new("two-worlds");
            for file in ["level.dat", "region/a.mca", "region/b.mca"] {
                write(dir.local().join("saves/World").join(file), "base", 1000);
            }
            let mut state = SyncState::default();
            run(&dir, &mut state);

            // Each computer changed other chunks.
            write(dir.local().join("saves/World/region/a.mca"), "here", 500);
            write(dir.local().join("saves/World/level.dat"), "here", if newer_here { 10 } else { 400 });
            forget_lists(&dir);
            write(dir.cloud().join("saves/World/region/b.mca"), "there", 200);
            write(dir.cloud().join("saves/World/level.dat"), "there", 200);
            let summary = run(&dir, &mut state);
            assert_eq!(summary.conflicts, [("saves/World".to_string(), "saves/World (2)".to_string())]);

            let here = [
                ("level.dat", "here"),
                ("region/a.mca", "here"),
                ("region/b.mca", "base"),
            ];
            let there = [
                ("level.dat", "there"),
                ("region/a.mca", "base"),
                ("region/b.mca", "there"),
            ];
            let (newer, older) = if newer_here { (here, there) } else { (there, here) };
            for side in [dir.local(), dir.cloud()] {
                assert_eq!(texts(&side.join("saves/World")), map(&newer));
                assert_eq!(texts(&side.join("saves/World (2)")), map(&older));
            }
            assert_eq!(run(&dir, &mut state), SyncSummary::default());
        }
    }

    #[test]
    fn a_world_deleted_here_but_played_elsewhere_comes_back_whole() {
        let dir = TempDir::new("played-elsewhere");
        for file in ["level.dat", "region/a.mca", "region/b.mca"] {
            write(dir.local().join("saves/World").join(file), "base", 1000);
        }
        write(dir.local().join("options.txt"), "o", 1000);
        let mut state = SyncState::default();
        run(&dir, &mut state);
        std::fs::remove_dir_all(dir.local().join("saves/World")).unwrap();
        forget_lists(&dir);
        write(dir.cloud().join("saves/World/level.dat"), "played", 10);
        run(&dir, &mut state);
        let world = map(&[
            ("level.dat", "played"),
            ("region/a.mca", "base"),
            ("region/b.mca", "base"),
        ]);
        assert_eq!(texts(&dir.local().join("saves/World")), world);
        assert_eq!(texts(&dir.cloud().join("saves/World")), world);
    }

    #[test]
    fn voxy_databases_are_never_mixed_and_old_files_stay_gone() {
        let dir = TempDir::new("voxy");
        let db = |side: PathBuf| side.join(".voxy/saves/server/storage");
        for file in ["CURRENT", "1.sst", "2.sst"] {
            write(db(dir.local()).join(file), "base", 1000);
        }
        let mut state = SyncState::default();
        run(&dir, &mut state);

        // The database merged its files into a new one.
        std::fs::remove_file(db(dir.local()).join("1.sst")).unwrap();
        write(db(dir.local()).join("3.sst"), "merged", 500);
        assert_eq!(
            run(&dir, &mut state),
            SyncSummary {
                copied_up: 1,
                ..Default::default()
            }
        );
        assert!(!db(dir.local()).join("1.sst").exists());
        assert!(db(dir.cloud()).join("1.sst").exists());

        // Used by another computer only: no conflict, although 1.sst is still missing here.
        forget_lists(&dir);
        write(db(dir.cloud()).join("CURRENT"), "there", 400);
        assert_eq!(
            run(&dir, &mut state),
            SyncSummary {
                copied_down: 1,
                ..Default::default()
            }
        );

        // Used on both.
        write(db(dir.local()).join("4.sst"), "here", 300);
        forget_lists(&dir);
        write(db(dir.cloud()).join("4.sst"), "there", 200);
        let summary = run(&dir, &mut state);
        assert_eq!(summary.conflicts.len(), 1);
        assert_eq!(read(db(dir.local()).join("4.sst")).as_deref(), Some("there"));
        assert_eq!(read(dir.local().join(".voxy/saves/server/storage (2)/4.sst")).as_deref(), Some("here"));
    }

    /// Locks a file the way a game in another process does.
    #[cfg(target_os = "linux")]
    fn lock(path: &Path) -> std::fs::File {
        let file = std::fs::File::options().write(true).create(true).truncate(false).open(path).unwrap();
        set_lock(&file, libc::F_WRLCK);
        file
    }

    /// A program that another test starts at the same time can hold a copy of the file for a moment,
    /// so closing it isn't enough to unlock it.
    #[cfg(target_os = "linux")]
    fn set_lock(file: &std::fs::File, kind: libc::c_int) {
        use std::os::fd::AsRawFd;
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = kind as _;
        assert_eq!(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_OFD_SETLK, &lock) }, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_world_that_is_open_in_a_game_is_left_alone() {
        for (world, data, file) in [
            ("saves/World", "region/a.mca", "session.lock"),
            ("minecraftWorlds/a=", "db/1.ldb", "db/LOCK"),
            (".voxy/db", "1.sst", "LOCK"),
        ] {
            let dir = TempDir::new("open");
            for name in ["CURRENT", data, file] {
                write(dir.local().join(world).join(name), "base", 1000);
            }
            let mut state = SyncState::default();
            run(&dir, &mut state);
            forget_lists(&dir);
            write(dir.cloud().join(world).join("CURRENT"), "there", 100);
            write(dir.cloud().join("options.txt"), "o", 100);

            let game = lock(&dir.local().join(world).join(file));
            for played in [false, true] {
                if played {
                    write(dir.local().join(world).join(data), "here", 50);
                }
                let before = texts(&dir.0);
                let summary = run(&dir, &mut state);
                assert_eq!(summary.failed, [format!("\"{world}\": {OPEN}")]);
                assert_eq!(summary.conflicts, []);
                assert_eq!(read(dir.local().join("options.txt")).as_deref(), Some("o"));
                assert_eq!(texts(&dir.local().join(world)), texts_in(&before, &format!("local/{world}/")));
                assert_eq!(texts(&dir.cloud().join(world)), texts_in(&before, &format!("cloud/{world}/")));
            }
            set_lock(&game, libc::F_UNLCK);
            assert_eq!(run(&dir, &mut state).conflicts.len(), 1);
        }
    }

    #[test]
    fn a_world_that_changes_during_the_sync_waits_for_the_next_one() {
        let world = "minecraftWorlds/a=";
        // The side that the sync wants to copy, and the one where the game or the cloud drive writes meanwhile.
        for (synced_from, written) in [
            ("cloud", "local"),
            ("cloud", "cloud"),
            ("local", "local"),
            ("local", "cloud"),
        ] {
            let dir = TempDir::new("during");
            for name in ["db/CURRENT", "db/1.ldb"] {
                write(dir.local().join(world).join(name), "base", 1000);
            }
            let mut state = SyncState::default();
            run(&dir, &mut state);
            forget_lists(&dir);
            write(dir.0.join(synced_from).join(world).join("db/CURRENT"), "new", 100);

            let expected = std::cell::RefCell::new(None);
            let directories = LauncherDirectories::new(dir.0.clone().into());
            let local = dir.local();
            let trash = FileBatch::new(&directories, &local, "Synced files".to_string());
            // This is asked for the first time after both sides were read.
            let write_once = |_: &str| {
                expected.borrow_mut().get_or_insert_with(|| {
                    write(dir.0.join(written).join(world).join("db/1.ldb"), "meanwhile", 10);
                    (texts(&dir.local()), texts(&dir.cloud().join(world)))
                });
                false
            };
            let summary = two_way_sync(&dir.local(), &dir.cloud(), &mut state, &write_once, &trash).unwrap();
            assert_eq!(summary.failed.len(), 1, "{synced_from} {written}: {summary:?}");
            assert_eq!(expected.into_inner().unwrap(), (texts(&dir.local()), texts(&dir.cloud().join(world))));
        }
    }

    #[cfg(target_os = "linux")]
    fn texts_in(files: &BTreeMap<String, String>, folder: &str) -> BTreeMap<String, String> {
        files
            .iter()
            .filter_map(|(path, text)| Some((path.strip_prefix(folder)?.to_string(), text.clone())))
            .collect()
    }

    /// The path of the last file is so long that it doesn't fit in Recently deleted.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_world_that_can_not_be_replaced_whole_is_not_replaced() {
        let dir = TempDir::new("half-replaced");
        let mut last = "saves/World/z".to_string();
        while dir.local().join(&last).as_os_str().len() < 4095 - TEMP_SUFFIX.len() - 210 {
            last += &format!("/{}", "z".repeat(200));
        }
        last += &format!("/{}", "z".repeat(4090 - TEMP_SUFFIX.len() - dir.local().join(&last).as_os_str().len()));
        for file in ["saves/World/level.dat", "saves/World/old.dat", &last] {
            write(dir.local().join(file), "base", 1000);
        }
        write(dir.local().join("options.txt"), "o", 1000);
        for file in ["saves/World/level.dat", "saves/World/new.dat", &last] {
            write(dir.cloud().join(file), "there", 100);
        }
        write(dir.cloud().join("options.txt"), "o", 1000);
        let base = [
            ("saves/World/level.dat", "base"),
            ("saves/World/old.dat", "base"),
            (&last, "base"),
            ("options.txt", "o"),
        ];
        let mut state = SyncState::new(scan(&dir.local()).unwrap().files);

        for _ in 0..2 {
            assert_eq!(run(&dir, &mut state).failed.len(), 1);
            assert_eq!(texts(&dir.local()), map(&base));
        }
        assert_eq!(state.files.len(), 4);
    }

    #[test]
    fn files_that_never_arrive_do_not_hold_up_a_world() {
        let dir = TempDir::new("tmp-files");
        write(dir.local().join("saves/World/level.dat"), "base", 1000);
        write(dir.local().join("saves/World/data/a.TMP"), "t", 1000);
        let mut state = SyncState::default();
        assert_eq!(
            run(&dir, &mut state),
            SyncSummary {
                copied_up: 1,
                ..Default::default()
            }
        );
        assert!(!dir.cloud().join("saves/World/data/a.TMP").exists());

        // An earlier version listed it.
        let path = UnitList::path(&dir.cloud(), "saves/World");
        let mut list: UnitList = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        list.files.insert("saves/world/data/a.tmp".into(), list.files["saves/world/level.dat"]);
        std::fs::write(&path, serde_json::to_vec(&list).unwrap()).unwrap();
        assert_eq!(run(&dir, &mut state), SyncSummary::default());
        std::fs::remove_dir_all(dir.local()).unwrap();
        let mut other = SyncState::default();
        assert_eq!(
            run(&dir, &mut other),
            SyncSummary {
                copied_down: 1,
                ..Default::default()
            }
        );

        // It doesn't keep a deleted world either.
        write(dir.local().join("options.txt"), "o", 100);
        run(&dir, &mut other);
        write(dir.local().join("saves/World/data/a.tmp"), "t", 10);
        std::fs::remove_dir_all(dir.cloud().join("saves/World")).unwrap();
        forget_lists(&dir);
        assert_eq!(run(&dir, &mut other).deleted_here, 1);
        assert!(!dir.local().join("saves/World").exists());
    }

    #[test]
    fn deleted_worlds_leave_no_empty_folder() {
        let dir = TempDir::new("empty-world");
        write(dir.local().join("saves/World/region/a.mca"), "x", 1000);
        write(dir.local().join("options.txt"), "o", 1000);
        std::fs::create_dir_all(dir.local().join("saves/World/datapacks")).unwrap();
        let mut state = SyncState::default();
        run(&dir, &mut state);
        std::fs::remove_dir_all(dir.cloud().join("saves/World")).unwrap();
        assert_eq!(run(&dir, &mut state).deleted_here, 1);
        assert!(!dir.local().join("saves/World").exists());
    }

    /// Two computers, each with its own copy of the cloud folder.
    struct Computers([(TempDir, SyncState); 2]);

    impl Computers {
        /// Both have the same world.
        fn new(test: &str) -> Self {
            let mut computers =
                Self(["a", "b"].map(|name| (TempDir::new(&format!("{test}-{name}")), SyncState::default())));
            for file in ["level.dat", "region/a.mca", "region/b.mca"] {
                write(computers.0[0].0.local().join("saves/World").join(file), "base", 1000);
            }
            computers.sync(0);
            computers.deliver(0, |_| true);
            assert_eq!(
                computers.sync(1),
                SyncSummary {
                    copied_down: 3,
                    ..Default::default()
                }
            );
            computers
        }

        fn sync(&mut self, computer: usize) -> SyncSummary {
            let (dir, state) = &mut self.0[computer];
            run(dir, state)
        }

        fn play(&self, computer: usize, files: &[&str], text: &str, seconds_ago: u64) {
            files
                .iter()
                .for_each(|file| write(self.0[computer].0.local().join("saves/World").join(file), text, seconds_ago));
        }

        fn world(&self, computer: usize, name: &str) -> BTreeMap<String, String> {
            texts(&self.0[computer].0.local().join("saves").join(name))
        }

        /// The cloud drive brings the files of one computer that match to the other one.
        fn deliver(&self, from: usize, matches: impl Fn(&str) -> bool) {
            let (from, to) = (self.0[from].0.cloud(), self.0[1 - from].0.cloud());
            let files = |root: &Path| -> Vec<String> {
                walkdir::WalkDir::new(root)
                    .into_iter()
                    .flatten()
                    .filter(|entry| entry.file_type().is_file())
                    .map(|entry| entry.path().strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/"))
                    .filter(|file| matches(file))
                    .collect()
            };
            files(&to)
                .iter()
                .filter(|file| !from.join(file).exists())
                .for_each(|file| std::fs::remove_file(to.join(file)).unwrap());
            for file in files(&from) {
                std::fs::create_dir_all(to.join(&file).parent().unwrap()).unwrap();
                std::fs::copy(from.join(&file), to.join(&file)).unwrap();
                let modified = std::fs::metadata(from.join(&file)).unwrap().modified().unwrap();
                std::fs::File::options()
                    .write(true)
                    .open(to.join(&file))
                    .unwrap()
                    .set_modified(modified)
                    .unwrap();
            }
        }

        /// As if the computer has been waiting for `seconds` longer.
        fn wait(&mut self, computer: usize, seconds: u64) {
            self.0[computer].1.waiting.values_mut().for_each(|(_, since)| *since -= seconds);
        }
    }

    #[test]
    fn a_world_is_synced_once_all_of_it_arrived() {
        let order = [
            ".pandora_sync/saves/world.json",
            "saves/World/level.dat",
            "saves/World/region/a.mca",
        ];
        for reversed in [false, true] {
            let mut computers = Computers::new("arriving");
            let base = computers.world(1, "World");
            computers.play(0, &["level.dat", "region/a.mca"], "played", 100);
            assert_eq!(computers.sync(0).copied_up, 2);
            let mut order = order;
            if reversed {
                order.reverse();
            }
            for file in &order[..2] {
                computers.deliver(0, |path| path == *file);
                let summary = computers.sync(1);
                assert_eq!(
                    summary,
                    SyncSummary {
                        waiting: vec!["saves/World".into()],
                        ..Default::default()
                    }
                );
                assert_eq!(computers.world(1, "World"), base);
            }
            computers.deliver(0, |path| path == order[2]);
            assert_eq!(
                computers.sync(1),
                SyncSummary {
                    copied_down: 2,
                    ..Default::default()
                }
            );
            assert_eq!(computers.world(1, "World"), computers.world(0, "World"));
            assert_eq!(computers.sync(1), SyncSummary::default());
        }
    }

    #[test]
    fn a_world_waits_for_a_list_that_can_not_be_read() {
        let mut computers = Computers::new("unreadable-list");
        computers.play(0, &["level.dat"], "played", 100);
        computers.sync(0);
        computers.deliver(0, |path| path == "saves/World/level.dat");
        std::fs::write(computers.0[1].0.cloud().join(".pandora_sync/saves/world.json"), "").unwrap();
        assert_eq!(
            computers.sync(1),
            SyncSummary {
                waiting: vec!["saves/world".into()],
                ..Default::default()
            }
        );
        computers.deliver(0, |_| true);
        assert_eq!(
            computers.sync(1),
            SyncSummary {
                copied_down: 1,
                ..Default::default()
            }
        );
    }

    #[test]
    fn a_new_world_is_not_synced_half() {
        let mut computers = Computers::new("new-world");
        for file in ["level.dat", "region/a.mca"] {
            write(computers.0[0].0.local().join("saves/New").join(file), "new", 100);
        }
        computers.sync(0);
        for missing in ["saves/New/region/a.mca", ".pandora_sync/saves/new.json"] {
            _ = std::fs::remove_dir_all(computers.0[1].0.cloud().join("saves/New"));
            computers.deliver(0, |path| path != missing && !path.starts_with(".pandora_sync/saves/new"));
            if missing.starts_with("saves") {
                computers.deliver(0, |path| path.ends_with("new.json"));
            }
            assert_eq!(computers.sync(1).waiting, ["saves/New"], "without {missing}");
            assert!(computers.world(1, "New").is_empty());
            _ = std::fs::remove_file(computers.0[1].0.cloud().join(".pandora_sync/saves/new.json"));
        }
        computers.deliver(0, |_| true);
        assert_eq!(computers.sync(1).copied_down, 2);
    }

    #[test]
    fn a_deleted_world_is_deleted_everywhere() {
        let mut computers = Computers::new("deleted-world");
        std::fs::remove_dir_all(computers.0[0].0.local().join("saves/World")).unwrap();
        write(computers.0[0].0.local().join("options.txt"), "o", 100);
        assert_eq!(computers.sync(0).deleted_in_cloud, 3);
        computers.deliver(0, |path| path != "saves/World/level.dat");
        assert_eq!(computers.sync(1).waiting, ["saves/World"]);
        computers.deliver(0, |_| true);
        assert_eq!(computers.sync(1).deleted_here, 3);
        assert_eq!(computers.sync(1), SyncSummary::default());
    }

    /// The cloud drive keeps one version of each file, and the other one under another name if both
    /// changed it.
    #[test]
    fn a_world_synced_by_two_computers_at_the_same_time_is_kept_twice() {
        for both_changed_the_same_files in [true, false] {
            let mut computers = Computers::new("same-time");
            computers.play(0, &["level.dat", "region/a.mca"], "played on a", 100);
            computers.play(
                1,
                if both_changed_the_same_files {
                    &["level.dat", "region/a.mca"]
                } else {
                    &["region/b.mca"]
                },
                "played on b!",
                50,
            );
            let played = [computers.world(0, "World"), computers.world(1, "World")];
            computers.sync(0);
            computers.sync(1);

            // The list and region/a.mca of b, but level.dat of a.
            let cloud = computers.0[1].0.cloud();
            let copy = |file: &str, to: &str| {
                std::fs::copy(computers.0[0].0.cloud().join(file), cloud.join(to)).unwrap();
            };
            copy(".pandora_sync/saves/world.json", ".pandora_sync/saves/world-Mac.json");
            if both_changed_the_same_files {
                copy("saves/World/region/a.mca", "saves/World/region/a-Mac.mca");
            } else {
                computers.deliver(0, |path| path == "saves/World/region/a.mca");
            }
            computers.deliver(0, |path| path == "saves/World/level.dat");
            computers.deliver(1, |_| true);

            for computer in [0, 1] {
                assert_eq!(computers.sync(computer).waiting, ["saves/World"]);
                assert_eq!(computers.world(computer, "World"), played[computer]);
            }
            // b wrote the list, so it puts its version back.
            computers.wait(1, TAKE_AFTER_SECS);
            computers.wait(0, TAKE_AFTER_SECS);
            assert_eq!(computers.sync(0).waiting, ["saves/World"]);
            assert!(computers.sync(1).waiting.is_empty());
            assert_eq!(texts(&computers.0[1].0.cloud().join("saves/World")), played[1]);
            computers.deliver(1, |_| true);

            assert_eq!(computers.sync(0).conflicts.len(), 1);
            computers.deliver(0, |_| true);
            assert_eq!(computers.sync(1).conflicts, []);
            for computer in [0, 1] {
                assert_eq!(computers.world(computer, "World"), played[1]);
                assert_eq!(computers.world(computer, "World (2)"), played[0]);
                assert_eq!(computers.sync(computer), SyncSummary::default());
            }
        }
    }

    #[test]
    fn a_mixed_world_that_was_deleted_since_does_not_come_back_mixed() {
        let mut computers = Computers::new("deleted-mix");
        computers.play(1, &["level.dat"], "played on b", 50);
        computers.sync(1);
        std::fs::remove_dir_all(computers.0[1].0.local().join("saves/World")).unwrap();
        write(computers.0[1].0.local().join("options.txt"), "o", 10);
        // Another computer's version of one file.
        let cloud = computers.0[1].0.cloud();
        write(cloud.join("saves/World/region/a.mca"), "played on a", 100);
        write(cloud.join("saves/World/level-Mac.dat"), "played on a", 100);
        assert_eq!(computers.sync(1).waiting, ["saves/World"]);
        computers.wait(1, TAKE_AFTER_SECS);
        assert_eq!(computers.sync(1).deleted_in_cloud, 4);
        assert!(computers.world(1, "World").is_empty());
        assert_eq!(computers.0[1].0.trashed()["saves/World/region/a.mca"], "played on a");
    }

    /// A Pandora without lists, or somebody by hand.
    #[test]
    fn a_world_changed_without_its_list_is_taken_after_a_while() {
        let mut computers = Computers::new("no-list");
        write(computers.0[0].0.cloud().join("saves/World/level.dat"), "by hand", 10);
        assert_eq!(computers.sync(0).waiting, ["saves/World"]);
        computers.wait(0, TAKE_AFTER_SECS);
        assert_eq!(
            computers.sync(0),
            SyncSummary {
                copied_down: 1,
                ..Default::default()
            }
        );
        computers.deliver(0, |_| true);
        assert_eq!(
            computers.sync(1),
            SyncSummary {
                copied_down: 1,
                ..Default::default()
            }
        );
    }

    /// The instance sync folder can be inside the cloud folder.
    #[test]
    fn synced_instances_are_not_synced_files() {
        let dir = TempDir::new("nested");
        write(dir.cloud().join("Instances/One/.pandora_sync_id"), "id", 100);
        write(dir.cloud().join("Instances/One/.minecraft/mods/a.jar"), "jar", 100);
        write(dir.cloud().join("options.txt"), "o", 100);
        run(&dir, &mut SyncState::default());
        assert_eq!(texts(&dir.local()), map(&[("options.txt", "o")]));
    }

    #[cfg(unix)]
    #[test]
    fn odd_files_do_not_stop_the_sync() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("odd");
        // Mods that use Windows paths on a Mac make these.
        write(dir.local().join("config\\mod.toml"), "x", 100);
        write(dir.local().join("config/read-only.toml"), "r", 100);
        std::fs::set_permissions(dir.local().join("config/read-only.toml"), PermissionsExt::from_mode(0o444)).unwrap();
        assert_eq!(
            run(&dir, &mut SyncState::default()),
            SyncSummary {
                copied_up: 1,
                ..Default::default()
            }
        );
        assert!(
            !std::fs::metadata(dir.cloud().join("config/read-only.toml"))
                .unwrap()
                .permissions()
                .readonly()
        );
    }
}
