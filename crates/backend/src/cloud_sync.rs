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
    io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicUsize, Ordering}},
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};

use bridge::handle::FrontendHandle;
use parking_lot::{Mutex, RwLock};
use schema::backend_config::BackendConfig;

use crate::{
    BackendState, BackendStateInstances, directories::LauncherDirectories, instance::Instance, persistent::Persistent,
    recently_deleted::FileBatch,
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

/// Files the operating system leaves in folders someone looked at. Not worth syncing.
const SYSTEM_FILES: &[&str] = &[".DS_Store", "desktop.ini", "Thumbs.db"];

/// The end of the names of files that aren't complete yet.
const TEMP_SUFFIX: &str = ".pandora-sync-tmp";

/// OneDrive on a Mac stops syncing everything, and doesn't start anymore, when one path is too long.
/// It took 388 characters and refused 429. The sync folder's own path is longer on a Mac than on
/// other computers, which this leaves room for.
const MAX_CLOUD_PATH: usize = 350;

const STATE_FILE: &str = "cloud_sync_state.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    /// Seconds since the Unix epoch.
    pub modified: u64,
}

impl FileStamp {
    fn of(metadata: &std::fs::Metadata) -> Self {
        let modified = metadata.modified().ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        Self { size: metadata.len(), modified }
    }

    pub fn same_as(&self, other: &FileStamp) -> bool {
        self.size == other.size && self.modified.abs_diff(other.modified) <= TIME_TOLERANCE_SECS
    }
}

/// What both sides held after the last sync, by path relative to the synced folder.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SyncState {
    pub files: BTreeMap<String, FileStamp>,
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

    /// What to tell the user about `conflicts`.
    pub fn conflict_messages(&self) -> impl Iterator<Item = String> {
        self.conflicts.iter().map(|(name, older)| {
            format!("\"{name}\" was used on two computers since the last sync. The older one is kept as \"{older}\"")
        })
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
    /// Whether `relative` is a link, or is reached through one.
    fn is_behind_link(&self, relative: &str) -> bool {
        !self.links.is_empty() && (self.links.contains(relative)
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

pub fn scan(root: &Path) -> io::Result<Scan> {
    let normalizer = icu_normalizer::ComposingNormalizerBorrowed::new_nfc();
    let mut scan = Scan::default();
    // The instance sync folder can be inside the cloud folder. Those instances aren't synced files.
    let entries = walkdir::WalkDir::new(root).follow_links(false).into_iter().filter_entry(|entry| {
        entry.depth() == 0 || !entry.file_type().is_dir() || !entry.path().join(crate::instance_sync::ID_FILE).is_file()
    });
    for entry in entries {
        let entry = entry.map_err(io::Error::other)?;
        if entry.depth() == 0 || entry.file_name().to_str().is_some_and(|name| SYSTEM_FILES.contains(&name)) {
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
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, std::os::unix::fs::PermissionsExt::mode(&after.permissions()) | 0o200);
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
    *files = std::mem::take(files).into_iter().map(|(path, stamp)| match path.strip_prefix(from) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => (format!("{to}{rest}"), stamp),
        _ => (path, stamp),
    }).collect();
}

/// One of the two folders of a sync.
struct Side<'a> {
    root: &'a Path,
    scan: Scan,
}

impl<'a> Side<'a> {
    fn new(root: &'a Path) -> io::Result<Self> {
        Ok(Self { root, scan: scan(root)? })
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.scan.path(self.root, relative)
    }

    /// Gives the file or folder `relative` another name, in the same folder.
    fn rename(&mut self, relative: &str, name: &str) -> io::Result<()> {
        let path = self.path(relative);
        std::fs::rename(&path, path.with_file_name(name))?;
        self.scan = scan(self.root)?;
        Ok(())
    }

    /// Whether there is something called exactly `name` next to `relative`. On Macs and Windows a
    /// name that only differs in case also seems to exist, but it's the same file.
    fn has_next_to(&self, relative: &str, name: &str) -> io::Result<bool> {
        let path = self.path(relative);
        for entry in std::fs::read_dir(path.parent().unwrap_or(self.root))? {
            if entry?.file_name() == name {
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
}

/// What to do with a file.
enum Step {
    /// Nothing. This is what both sides had, for the next sync.
    Leave(Option<FileStamp>),
    CopyDown(FileStamp),
    /// With `keep_other`, the file that is replaced goes to Recently deleted.
    CopyUp { stamp: FileStamp, keep_other: bool },
    DeleteHere,
    DeleteInCloud,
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
            let only_there: BTreeMap<String, &String> = there.keys().filter(|path| !here.contains_key(*path))
                .map(|path| (path.to_lowercase(), path)).collect();
            let found = here.keys().filter(|path| !there.contains_key(*path) && !self.is_left_alone(path)).find_map(|here| {
                let there = *only_there.get(&here.to_lowercase())?;
                // The first folder on the way that has another name, or the file itself.
                let same = here.split('/').zip(there.split('/')).take_while(|(here, there)| here == there).count();
                let upto = |path: &str| path.split('/').take(same + 1).collect::<Vec<_>>().join("/");
                let names = (upto(here), upto(there));
                (!done.contains(&names) && !self.is_left_alone(there)).then(|| (names, self.before.contains_key(there)))
            });
            let Some((names, renamed_here)) = found else {
                return;
            };
            done.insert(names.clone());
            let (here, there) = names;
            let (side, old, new) = if renamed_here { (&mut self.there, there, here) } else { (&mut self.here, here, there) };
            let name = new.rsplit('/').next().unwrap_or(&new);
            match side.has_next_to(&old, name).and_then(|taken| if taken { Ok(false) } else { side.rename(&old, name).map(|()| true) }) {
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
        self.here.scan.files.keys().chain(self.there.scan.files.keys())
            .filter(|path| is_protected(path) && path.ends_with("/CURRENT")
                || path.ends_with(".sqlite") && path.split('/').any(|part| part == "Distant_Horizons_server_data"))
            .map(|path| folder_of(path).to_string()).collect()
    }

    /// Makes sure that worlds and databases are synced as a whole.
    fn keep_units_whole(&mut self, databases: &BTreeSet<String>) {
        let mut units: BTreeMap<String, [UnitChange; 2]> = BTreeMap::new();
        for (index, (side, other)) in [(&self.here, &self.there), (&self.there, &self.here)].into_iter().enumerate() {
            for (path, stamp) in &side.scan.files {
                let Some(unit) = unit_of(path, databases).filter(|_| !self.is_left_alone(path) && !self.is_blocked(path)) else {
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
            if here.exists && there.exists && here.changed && there.changed {
                let (folder, name) = unit.rsplit_once('/').unwrap_or(("", &unit));
                let older = (2..).map(|n| format!("{name} ({n})")).find(|new| {
                    [&self.here, &self.there].into_iter().all(|side| !side.path(&unit).with_file_name(new).exists())
                }).unwrap_or_default();
                let side = if here.newest <= there.newest { &mut self.here } else { &mut self.there };
                match side.rename(&unit, &older) {
                    Ok(()) => {
                        // Now each of the two is only on one side, and new.
                        self.before.retain(|path, _| !is_in(path, &unit));
                        let older = if folder.is_empty() { older } else { format!("{folder}/{older}") };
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

    fn step(&self, relative: &str, kept_folders: [&BTreeSet<&str>; 2]) -> Step {
        let here = self.here.scan.files.get(relative).copied();
        let there = self.there.scan.files.get(relative).copied();
        let before = self.before.get(relative).copied();
        let changed = |now: FileStamp| before.is_none_or(|before| !now.same_as(&before));
        let [folders_here, folders_there] = kept_folders;

        match (here, there) {
            (Some(here), Some(there)) if here.same_as(&there) => Step::Leave(Some(here)),
            (Some(here), Some(there)) => match (changed(here), changed(there)) {
                (false, true) => Step::CopyDown(there),
                (true, false) => Step::CopyUp { stamp: here, keep_other: false },
                // Changed on both sides, or never synced before: the newer one wins.
                _ if there.modified > here.modified => Step::CopyDown(there),
                _ => Step::CopyUp { stamp: here, keep_other: true },
            },
            (None, Some(there)) if changed(there) => Step::CopyDown(there),
            (None, Some(there)) if is_protected(relative) => {
                if folders_here.contains(folder_of(relative)) { Step::Leave(before) } else { Step::CopyDown(there) }
            },
            (None, Some(_)) => Step::DeleteInCloud,
            (Some(here), None) if changed(here) => Step::CopyUp { stamp: here, keep_other: false },
            (Some(here), None) if is_protected(relative) => {
                if folders_there.contains(folder_of(relative)) { Step::Leave(before) } else { Step::CopyUp { stamp: here, keep_other: false } }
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
            _ => Ok(None),
        }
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
            Step::DeleteInCloud => {
                std::fs::remove_file(&there)?;
                self.summary.deleted_in_cloud += 1;
            },
        }
        Ok(None)
    }

    fn run(&mut self) -> BTreeMap<String, FileStamp> {
        self.follow_case_renames();
        let databases = self.databases();
        self.keep_units_whole(&databases);

        // The files of a world or database together, and every other file by itself.
        let mut groups: BTreeMap<String, BTreeMap<String, Step>> = BTreeMap::new();
        let mut now = BTreeMap::new();
        {
            let (here, there) = (&self.here.scan.files, &self.there.scan.files);
            let kept = |files: &'_ BTreeMap<String, FileStamp>| -> BTreeSet<String> {
                files.keys().filter(|path| is_protected(path)).map(|path| folder_of(path).to_string()).collect()
            };
            let (kept_here, kept_there) = (kept(here), kept(there));
            let kept = [&kept_here.iter().map(String::as_str).collect(), &kept_there.iter().map(String::as_str).collect()];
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
                groups.entry(group).or_default().insert(path.clone(), self.step(path, kept));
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
            if let Err(err) = prepared {
                temps.values().for_each(|temp| _ = std::fs::remove_file(temp));
                self.block(&group, &err);
                now.extend(steps.into_keys().filter_map(|path| self.before.get(&path).map(|before| (path.clone(), *before))));
                continue;
            }
            for (path, step) in steps {
                let temp = temps.get(&path);
                match self.finish(&path, &step, temp.map(PathBuf::as_path)) {
                    Ok(stamp) => now.extend(stamp.map(|stamp| (path, stamp))),
                    Err(err) => {
                        temp.map(std::fs::remove_file);
                        self.block(&path, &err);
                        now.extend(self.before.get(&path).map(|before| (path.clone(), *before)));
                    },
                }
            }
        }
        now
    }
}

/// The folder of the world or database that `relative` is in.
fn unit_of<'a>(relative: &'a str, databases: &BTreeSet<String>) -> Option<&'a str> {
    let inner = relative.strip_prefix(".minecraft/").unwrap_or(relative);
    if let Some((world, _)) = inner.strip_prefix("saves/").and_then(|rest| rest.split_once('/')) {
        return Some(&relative[..relative.len() - inner.len() + "saves/".len() + world.len()]);
    }
    Some(folder_of(relative)).filter(|folder| databases.contains(*folder))
}

/// Syncs `local` and `cloud` both ways. Local files that are replaced or deleted go to `trash`.
/// Files that `skip` picks, and files behind a link on either side, are left alone.
pub fn two_way_sync(local: &Path, cloud: &Path, state: &mut SyncState, skip: &dyn Fn(&str) -> bool, trash: &FileBatch) -> io::Result<SyncSummary> {
    if !cloud.is_dir() {
        return Err(io::Error::other(format!("The cloud folder {cloud:?} isn't there")));
    }
    std::fs::create_dir_all(local)?;
    let (here, there) = (Side::new(local)?, Side::new(cloud)?);

    // An empty side that held files at the last sync is far more likely an unmounted or
    // unsynced folder than a deliberate delete of everything, so stop instead.
    if !state.files.is_empty() && (here.scan.files.is_empty() || there.scan.files.keys().all(|path| skip(path))) {
        return Err(io::Error::other("One side of the sync is empty although it had files before, so nothing was synced"));
    }

    let mut sync = TwoWaySync {
        here, there, skip, trash,
        before: std::mem::take(&mut state.files),
        summary: SyncSummary::default(),
        blocked: BTreeSet::new(),
    };
    state.files = sync.run();
    for (side, deleted) in [(&sync.here, sync.summary.deleted_here), (&sync.there, sync.summary.deleted_in_cloud)] {
        if deleted > 0 {
            remove_empty_worlds(side);
        }
    }
    Ok(sync.summary)
}

/// Removes the empty folders that deleted worlds leave behind, which would show up as broken worlds.
fn remove_empty_worlds(side: &Side) {
    for saves in ["saves", ".minecraft/saves"] {
        if side.scan.is_behind_link(saves) {
            continue;
        }
        for entry in std::fs::read_dir(side.root.join(saves)).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|file_type| file_type.is_dir())
                && walkdir::WalkDir::new(entry.path()).into_iter().all(|entry| entry.is_ok_and(|entry| entry.file_type().is_dir()))
            {
                _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn state_path(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join(STATE_FILE)
}

fn load_state(directories: &LauncherDirectories) -> SyncState {
    std::fs::read(state_path(directories)).ok()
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
        let target = if junction::exists(synced_dir).unwrap_or(false) { Some(junction::get_target(synced_dir)?) } else { None };

        let Some(target) = target else {
            return Ok(());
        };
        let target = if target.is_absolute() { target } else { synced_dir.parent().unwrap_or(Path::new(".")).join(target) };

        log::info!("The synced folder links to {target:?}; making it a local folder that syncs with {target:?} while no game runs");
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
        let result = tokio::task::spawn_blocking(move || {
            let synced_dir = directories.synced_dir.clone();
            let mut state = load_state(&directories);
            let trash = FileBatch::new(&directories, &synced_dir, "Synced files".to_string());
            let summary = two_way_sync(&synced_dir, &cloud, &mut state, &|_| false, &trash)?;
            save_state(&directories, &state)?;
            Ok::<_, io::Error>(summary)
        }).await;

        match result {
            Ok(Ok(summary)) => {
                log::info!("Synced with the cloud folder ({reason}): {summary:?}");
                if summary.deleted_here > 0 {
                    self.send.send_info(format!(
                        "{} synced files deleted on another computer were moved to Recently Deleted",
                        summary.deleted_here
                    ));
                }
                summary.conflict_messages().for_each(|message| self.send.send_warning(message));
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
                self.send.send_warning("The cloud folder and Pandora's own synced folder can't be inside each other");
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
            std::fs::read_dir(folder).into_iter().flatten().flatten().flat_map(|entry| texts(&entry.path())).collect()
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
        walkdir::WalkDir::new(root).into_iter().flatten().filter(|entry| entry.file_type().is_file())
            .map(|entry| (entry.path().strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/"), read(entry.path().into()).unwrap())).collect()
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
        assert_eq!(summary, SyncSummary { copied_down: 1, copied_up: 1, ..Default::default() });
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
        assert_eq!(run(&dir, &mut state), SyncSummary { copied_up: 1, ..Default::default() });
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
        assert_eq!(texts(&dir.local()), map(&[("options.txt", "cloud edit, newer"), ("servers.dat", "local edit, newer")]));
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
        for file in ["config/a.toml", "options.txt", "saves/World/level.dat", "saves/World/region/r.mca"] {
            write(dir.local().join(file), "old", 1000);
        }
        let mut state = SyncState::default();
        run(&dir, &mut state);
        for file in ["config/a.toml", "options.txt", "saves/World/level.dat", "saves/World/region/r.mca"] {
            write(dir.cloud().join(file), "newer", 100);
        }
        let blocks = [block_copy_to(dir.local().join("config/a.toml")), block_copy_to(dir.local().join("saves/World/region/r.mca"))];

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
        for (from, to, file) in [("config/mod.toml", "config/Mod.toml", ""), ("saves/new world", "saves/New World", "/level.dat")] {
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
            write(dir.cloud().join("saves/World/region/b.mca"), "there", 200);
            write(dir.cloud().join("saves/World/level.dat"), "there", 200);
            let summary = run(&dir, &mut state);
            assert_eq!(summary.conflicts, [("saves/World".to_string(), "saves/World (2)".to_string())]);

            let here = [("level.dat", "here"), ("region/a.mca", "here"), ("region/b.mca", "base")];
            let there = [("level.dat", "there"), ("region/a.mca", "base"), ("region/b.mca", "there")];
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
        write(dir.cloud().join("saves/World/level.dat"), "played", 10);
        run(&dir, &mut state);
        let world = map(&[("level.dat", "played"), ("region/a.mca", "base"), ("region/b.mca", "base")]);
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
        assert_eq!(run(&dir, &mut state), SyncSummary { copied_up: 1, ..Default::default() });
        assert!(!db(dir.local()).join("1.sst").exists());
        assert!(db(dir.cloud()).join("1.sst").exists());

        // Used by another computer only: no conflict, although 1.sst is still missing here.
        write(db(dir.cloud()).join("CURRENT"), "there", 400);
        assert_eq!(run(&dir, &mut state), SyncSummary { copied_down: 1, ..Default::default() });

        // Used on both.
        write(db(dir.local()).join("4.sst"), "here", 300);
        write(db(dir.cloud()).join("4.sst"), "there", 200);
        let summary = run(&dir, &mut state);
        assert_eq!(summary.conflicts.len(), 1);
        assert_eq!(read(db(dir.local()).join("4.sst")).as_deref(), Some("there"));
        assert_eq!(read(dir.local().join(".voxy/saves/server/storage (2)/4.sst")).as_deref(), Some("here"));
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
        assert_eq!(run(&dir, &mut SyncState::default()), SyncSummary { copied_up: 1, ..Default::default() });
        assert!(!std::fs::metadata(dir.cloud().join("config/read-only.toml")).unwrap().permissions().readonly());
    }
}
