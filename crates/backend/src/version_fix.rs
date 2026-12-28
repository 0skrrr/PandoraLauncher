//! Finds versions of mods that work together, when Fabric doesn't start the game because they don't.
//!
//! What a mod works with is in the `fabric.mod.json` in its file. For versions that aren't downloaded
//! yet, only that part of the file is fetched. Another version of one mod often needs other versions
//! of more mods, so this looks for the set with the fewest changes in which everything fits.

use std::{
    cell::Cell,
    cmp::Reverse,
    collections::{BinaryHeap, HashSet},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
    time::Duration,
};

use bridge::{
    crash::CrashCause,
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
    instance::{ContentFolder, ContentType, InstanceContentSummary, InstanceID, InstancePath},
    message::MessageToFrontend,
    modal_action::ModalAction,
    version_fix::{NewVersion, VersionChange, VersionDownload, VersionFix, VersionFixes, short_version},
};
use futures::StreamExt;
use reqwest::{StatusCode, header::RANGE};
use schema::{
    content::{ContentInstallReason, ContentSource},
    curseforge::{
        CURSEFORGE_API_KEY, CurseforgeGetModFilesRequest, CurseforgeHashAlgo, CurseforgeModLoaderType,
        CurseforgeReleaseType,
    },
    loader::Loader,
    modrinth::{ModrinthLoader, ModrinthProjectVersionsRequest, ModrinthVersionType},
};
use ustr::Ustr;
use zip::{ZipArchive, result::ZipError};

use crate::{
    BackendState,
    fabric_version::FabricVersion,
    instance::Instance,
    metadata::items::{CurseforgeGetModFilesMetadataItem, ModrinthProjectVersionsMetadataItem},
    mod_search::parse_fabric_json,
};

const FABRIC_JSON: &str = "fabric.mod.json";
/// Newer versions come first, so what's left out is old.
const MAX_VERSIONS: usize = 40;
const MAX_STEPS: usize = 5000;
const TIMEOUT: Duration = Duration::from_secs(45);
/// How much of a file is fetched at a time.
const CHUNK: u64 = 64 * 1024;

const COST_CHANGE: u32 = 100;
const COST_CHANGE_HAVE: u32 = 20;
/// More than changing another mod too, but less than turning one off.
const COST_TEST_VERSION: u32 = 300;
const COST_OFF: u32 = 500;

/// For each id, the versions it's about. One of them is enough.
type Rules = Vec<(String, Vec<String>)>;

/// One version of a mod, and what it works with.
#[derive(Debug, Clone)]
struct ModVersion {
    id: String,
    version: FabricVersion,
    provides: Vec<String>,
    /// The names of the files inside its file, which start with the id of a mod.
    inside: Vec<String>,
    depends: Rules,
    breaks: Rules,
    sha1: [u8; 20],
    is_test_version: bool,
    download: Option<VersionDownload>,
}

impl ModVersion {
    fn new(json: &serde_json::Value, sha1: [u8; 20], download: Option<VersionDownload>) -> Option<Self> {
        let strings = |value: &serde_json::Value| -> Vec<String> {
            match value {
                serde_json::Value::String(text) => vec![text.clone()],
                serde_json::Value::Array(all) => {
                    all.iter().filter_map(|text| text.as_str()).map(str::to_string).collect()
                },
                _ => Vec::new(),
            }
        };
        let rules = |key: &str| -> Rules {
            let rules = json[key].as_object().into_iter().flatten();
            rules
                .map(|(id, ranges)| (id.clone(), strings(ranges)))
                .filter(|(_, ranges)| !ranges.is_empty())
                .collect()
        };
        let version = FabricVersion::parse(json["version"].as_str()?);
        Some(Self {
            id: json["id"].as_str()?.to_string(),
            provides: strings(&json["provides"]),
            inside: json["jars"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|jar| Some(jar["file"].as_str()?.rsplit('/').next()?.to_string()))
                .collect(),
            depends: rules("depends"),
            breaks: rules("breaks"),
            sha1,
            is_test_version: version.is_test_version(),
            download,
            version,
        })
    }

    fn is(&self, id: &str) -> bool {
        self.id == id || self.provides.iter().any(|provided| provided == id)
    }

    fn is_in(&self, ranges: &[String]) -> bool {
        self.version.is_in(ranges.iter().map(String::as_str))
    }

    /// Whether the rules of this mod allow the other one.
    fn allows(&self, other: &Self) -> bool {
        self.depends.iter().all(|(id, ranges)| !other.is(id) || other.is_in(ranges))
            && self.breaks.iter().all(|(id, ranges)| !other.is(id) || !other.is_in(ranges))
    }

    fn fits(&self, other: &Self) -> bool {
        self.allows(other) && other.allows(self)
    }
}

struct Mod {
    name: Arc<str>,
    /// The one that is used comes first, then those the instance has too, then the ones online from
    /// new to old.
    versions: Vec<ModVersion>,
    /// Where to look for more versions, until that's done.
    look_in: Option<InstanceContentSummary>,
}

/// Which version of each mod is used.
type Choice = Vec<u16>;
const OFF: u16 = u16::MAX;

enum Problem {
    /// These don't work together.
    Pair(usize, usize),
    /// It doesn't work with this version of Minecraft or Fabric.
    Alone(usize),
    /// A mod it needs is gone.
    Missing(usize),
}

/// The versions of this mod are needed to go on.
struct NeedVersions(usize);

struct Finder {
    mods: Vec<Mod>,
    minecraft: FabricVersion,
    loader: Option<FabricVersion>,
}

impl Finder {
    fn find(&self, id: &str) -> Option<usize> {
        self.mods.iter().position(|candidate| candidate.versions[0].is(id))
    }

    fn get(&self, choice: &Choice, index: usize) -> Option<&ModVersion> {
        self.mods[index].versions.get(choice[index] as usize)
    }

    fn versions(&self, index: usize) -> Result<impl Iterator<Item = (u16, &ModVersion)>, NeedVersions> {
        if self.mods[index].look_in.is_some() {
            return Err(NeedVersions(index));
        }
        let versions = self.mods[index].versions.iter().enumerate().skip(1);
        Ok(versions
            .map(|(number, version)| (number as u16, version))
            .filter(|(_, version)| self.fits_game(version)))
    }

    /// Whether it works with this version of Minecraft and Fabric.
    fn fits_game(&self, version: &ModVersion) -> bool {
        let game = |id: &str| match id {
            "minecraft" => Some(&self.minecraft),
            "fabricloader" => self.loader.as_ref(),
            _ => None,
        };
        let is_in = |ranges: &[String], game: &FabricVersion| game.is_in(ranges.iter().map(String::as_str));
        version.depends.iter().all(|(id, ranges)| game(id).is_none_or(|game| is_in(ranges, game)))
            && version.breaks.iter().all(|(id, ranges)| game(id).is_none_or(|game| !is_in(ranges, game)))
    }

    fn problem(&self, choice: &Choice) -> Option<Problem> {
        let on = || (0..self.mods.len()).filter_map(|index| Some((index, self.get(choice, index)?)));
        for (index, version) in on() {
            if !self.fits_game(version) {
                return Some(Problem::Alone(index));
            }
            if let Some((other, _)) =
                on().find(|(other, other_version)| *other != index && !version.allows(other_version))
            {
                return Some(Problem::Pair(index, other));
            }
            for (id, _) in &version.depends {
                if matches!(&**id, "minecraft" | "fabricloader" | "java") || on().any(|(_, other)| other.is(id)) {
                    continue;
                }
                let before = &self.mods[index].versions[0];
                let was_there = self.find(id).is_some();
                // The mods inside of other mods are only known by the names of their files.
                let is_known = before.depends.iter().any(|(before, _)| before == id)
                    || on().any(|(_, other)| other.inside.iter().any(|file| file.starts_with(id.as_str())));
                if was_there || !is_known {
                    return Some(Problem::Missing(index));
                }
            }
        }
        None
    }

    fn cost(&self, choice: &Choice) -> u32 {
        let costs = choice.iter().enumerate().map(|(index, number)| match *number {
            0 => 0,
            OFF => COST_OFF,
            number => {
                let version = &self.mods[index].versions[number as usize];
                let change = if version.download.is_none() {
                    COST_CHANGE_HAVE
                } else {
                    COST_CHANGE + 2 * u32::from(number)
                };
                // Whoever uses a test version of a mod already is fine with another one.
                let is_worse = version.is_test_version && !self.mods[index].versions[0].is_test_version;
                change + if is_worse { COST_TEST_VERSION } else { 0 }
            },
        });
        costs.sum()
    }

    /// The best way to solve all problems from one of the choices in `start`, without changing `keep`.
    fn solve(&self, start: Vec<Choice>, keep: Option<usize>) -> Result<Option<Choice>, NeedVersions> {
        let mut seen: HashSet<Choice> = start.iter().cloned().collect();
        let mut todo: BinaryHeap<_> = start.into_iter().map(|choice| Reverse((self.cost(&choice), choice))).collect();
        for _ in 0..MAX_STEPS {
            let Some(Reverse((_, choice))) = todo.pop() else {
                break;
            };
            let Some(problem) = self.problem(&choice) else {
                return Ok(Some(choice));
            };
            let mut next = Vec::new();
            let mut change = |index: usize, other: Option<usize>, can_update: bool| {
                // What was changed already was changed for a reason.
                if choice[index] != 0 || keep == Some(index) {
                    return Ok(());
                }
                let mut add = |number: u16| {
                    let mut changed = choice.clone();
                    changed[index] = number;
                    next.push(changed);
                };
                if can_update {
                    let other = other.and_then(|other| self.get(&choice, other));
                    self.versions(index)?
                        .filter(|(_, version)| other.is_none_or(|other| version.fits(other)))
                        .for_each(|(number, _)| add(number));
                }
                add(OFF);
                Ok(())
            };
            match problem {
                Problem::Pair(a, b) => {
                    change(a, Some(b), true)?;
                    change(b, Some(a), true)?;
                },
                Problem::Alone(index) => change(index, None, true)?,
                Problem::Missing(index) => change(index, None, false)?,
            }
            for choice in next {
                if seen.insert(choice.clone()) {
                    todo.push(Reverse((self.cost(&choice), choice)));
                }
            }
        }
        Ok(None)
    }

    /// Every sensible way to solve the conflict between two mods, or between a mod and the game.
    fn solve_conflict(&self, a: usize, b: Option<usize>) -> Result<Vec<VersionFix>, NeedVersions> {
        let unchanged: Choice = vec![0; self.mods.len()];
        let with = |index: usize, number: u16| {
            let mut choice = unchanged.clone();
            choice[index] = number;
            choice
        };
        let mut found: Vec<(usize, Choice)> = Vec::new();

        // Another version of one of them, that works with the other one as it is.
        for (change, keep) in [(b, Some(a)), (Some(a), b)] {
            let Some(change) = change else {
                continue;
            };
            let start = self
                .versions(change)?
                .filter(|(_, version)| keep.is_none_or(|keep| version.fits(&self.mods[keep].versions[0])))
                .map(|(number, _)| with(change, number))
                .collect();
            found.extend(self.solve(start, keep)?.map(|choice| (change, choice)));
        }
        if found.is_empty()
            && let Some(b) = b
        {
            let mut start = Vec::new();
            for (a_number, a_version) in self.versions(a)? {
                for (b_number, _) in self.versions(b)?.filter(|(_, b_version)| b_version.fits(a_version)) {
                    let mut choice = with(a, a_number);
                    choice[b] = b_number;
                    start.push(choice);
                }
            }
            found.extend(self.solve(start, None)?.map(|choice| (a, choice)));
        }
        found.sort_by_key(|(_, choice)| self.cost(choice));

        let mut off: Vec<(usize, Choice)> = Vec::new();
        for index in [Some(a), b].into_iter().flatten() {
            off.extend(self.solve(vec![with(index, OFF)], None)?.map(|choice| (index, choice)));
        }
        off.sort_by_key(|(_, choice)| self.cost(choice));
        for (index, choice) in off {
            // Turning off more than another way does isn't of any use.
            let is_worse = found
                .iter()
                .any(|(_, other)| other.iter().zip(&choice).all(|(other, number)| *other == 0 || other == number));
            if !is_worse {
                found.push((index, choice));
            }
        }
        Ok(found.iter().map(|(main, choice)| self.describe(*main, choice)).collect())
    }

    fn describe(&self, main: usize, choice: &Choice) -> VersionFix {
        let mut changed: Vec<usize> = (0..self.mods.len()).filter(|index| choice[*index] != 0).collect();
        changed
            .sort_by_cached_key(|index| (*index != main, choice[*index] == OFF, self.mods[*index].name.to_lowercase()));
        let changes = changed.into_iter().map(|index| {
            let (versions, name) = (&self.mods[index].versions, self.mods[index].name.clone());
            let short = |version: &ModVersion| short_version(version.version.text()).into();
            VersionChange {
                id: versions[0].id.as_str().into(),
                name,
                from: short(&versions[0]),
                to: self.get(choice, index).map(|version| NewVersion {
                    version: short(version),
                    sha1: version.sha1,
                    download: version.download.clone(),
                }),
            }
        });
        VersionFix {
            changes: changes.collect(),
        }
    }

    /// The first conflict that can be solved is enough, because that solves the others too.
    fn fixes(&self, conflicts: &[(Arc<str>, Arc<str>)]) -> Result<Vec<VersionFix>, NeedVersions> {
        for (a, b) in conflicts {
            let is_game = matches!(&**b, "minecraft" | "fabricloader");
            let (a, b) = (self.find(a), self.find(b));
            let Some(a) = a.filter(|_| b.is_some() || is_game) else {
                continue;
            };
            let fixes = self.solve_conflict(a, b)?;
            if !fixes.is_empty() {
                return Ok(fixes);
            }
        }
        Ok(Vec::new())
    }
}

/// The mods in a crash that need another version of something.
pub fn conflicts(causes: &[CrashCause]) -> Vec<(Arc<str>, Arc<str>)> {
    causes
        .iter()
        .filter_map(|cause| match cause {
            CrashCause::Incompatible { a, b, .. } => Some((a.id.clone(), b.id.clone())),
            CrashCause::WrongVersion { by, needs, .. } => Some((by.id.clone(), needs.id.clone())),
            _ => None,
        })
        .collect()
}

/// Looks for versions that solve `conflicts`, and tells the frontend when it's done.
pub fn look(
    backend: Arc<BackendState>,
    id: InstanceID,
    conflicts: Vec<(Arc<str>, Arc<str>)>,
    loader_version: Option<String>,
) {
    tokio::spawn(async move {
        let found = tokio::time::timeout(TIMEOUT, find(&backend, id, &conflicts, loader_version)).await;
        let fixes = found.unwrap_or_else(|_| {
            log::warn!("Looking for versions that work together took too long");
            VersionFixes {
                fixes: Vec::new(),
                incomplete: true,
            }
        });
        log::info!("Versions that work together: {fixes:?}");
        backend.send.send(MessageToFrontend::VersionFixesFound { id, fixes });
    });
}

async fn find(
    backend: &Arc<BackendState>,
    id: InstanceID,
    conflicts: &[(Arc<str>, Arc<str>)],
    loader_version: Option<String>,
) -> VersionFixes {
    let content = Instance::load_content(backend.clone(), id, ContentFolder::Mods).await.unwrap_or_default();
    let Some((folder, minecraft_version)) = backend.instance_state.write().instances.get_mut(id).map(|instance| {
        let folder = instance.get_active_content_directories().content_folders[ContentFolder::Mods].clone();
        (folder, instance.configuration.get().minecraft_version)
    }) else {
        return VersionFixes::default();
    };
    let mods_folder = folder.clone();
    let mods = tokio::task::spawn_blocking(move || read_mods(&content, &mods_folder))
        .await
        .unwrap_or_default();
    let mut finder = Finder {
        mods,
        minecraft: FabricVersion::parse(minecraft_version.as_str()),
        loader: loader_version.as_deref().map(FabricVersion::parse),
    };
    let mut incomplete = false;
    loop {
        match finder.fixes(conflicts) {
            Ok(fixes) => return VersionFixes { fixes, incomplete },
            Err(NeedVersions(index)) => {
                let Some(summary) = finder.mods[index].look_in.take() else {
                    return VersionFixes::default();
                };
                let known = &mut finder.mods[index].versions;
                match online_versions(backend, &summary, &folder, minecraft_version).await {
                    Ok(versions) => {
                        for version in versions {
                            if version.id == known[0].id && !known.iter().any(|other| other.sha1 == version.sha1) {
                                known.push(version);
                            }
                        }
                    },
                    Err(err) => {
                        log::warn!("Unable to look up the versions of {}: {err}", finder.mods[index].name);
                        incomplete = true;
                    },
                }
            },
        }
    }
}

/// The mods that are on, with the versions of them that the instance has.
fn read_mods(content: &[InstanceContentSummary], folder: &Path) -> Vec<Mod> {
    let read = |summary: &InstanceContentSummary| {
        let file = std::fs::File::open(summary.relative_path.to_path(folder)).ok()?;
        let json = read_fabric_json(io::BufReader::new(file)).ok()??;
        ModVersion::new(&json, summary.content_summary.hash, None)
    };
    let is_fabric = |summary: &&InstanceContentSummary| matches!(summary.content_summary.extra, ContentType::Fabric);
    content
        .iter()
        .filter(is_fabric)
        .filter(|summary| summary.enabled && !summary.other_version)
        .filter_map(|summary| {
            let mut versions = vec![read(summary)?];
            if summary.version_count > 1 {
                let others = content.iter().filter(|other| other.other_version && other.is_same_mod(summary));
                versions.extend(others.filter_map(read));
            }
            Some(Mod {
                name: summary.content_summary.name.clone().unwrap_or_else(|| versions[0].id.as_str().into()),
                versions,
                look_in: Some(summary.clone()),
            })
        })
        .collect()
}

fn read_fabric_json<R: Read + Seek>(reader: R) -> Result<Option<serde_json::Value>, ZipError> {
    let mut archive = ZipArchive::new(reader)?;
    let mut bytes = Vec::new();
    match archive.by_name(FABRIC_JSON) {
        Ok(mut file) => _ = file.read_to_end(&mut bytes)?,
        Err(ZipError::FileNotFound) => return Ok(None),
        Err(err) => return Err(err),
    }
    Ok(parse_fabric_json(bytes))
}

/// The versions of a mod for this version of Minecraft, from new to old.
async fn online_versions(
    backend: &Arc<BackendState>,
    summary: &InstanceContentSummary,
    folder: &Path,
    minecraft_version: Ustr,
) -> anyhow::Result<Vec<ModVersion>> {
    let source = match &summary.content_source {
        // Files that came from another computer are like this.
        ContentSource::Manual | ContentSource::ModrinthUnknown => {
            let path = summary.relative_path.to_path(folder);
            let source = crate::online_match::source_of(backend, summary, path).await;
            source.map_err(anyhow::Error::msg)?.unwrap_or_default()
        },
        source => source.clone(),
    };
    let mut files: Vec<([u8; 20], VersionDownload, bool)> = Vec::new();
    let mut add = |sha1: &str, filename: &Arc<str>, url: &Arc<str>, size: usize, is_test_version: bool| {
        let mut hash = [0; 20];
        if hex::decode_to_slice(sha1, &mut hash).is_ok() {
            let download = VersionDownload {
                filename: filename.clone(),
                url: url.clone(),
                size,
                source: source.clone(),
            };
            files.push((hash, download, is_test_version));
        }
    };
    match &source {
        ContentSource::ModrinthProject { project_id } => {
            let request = ModrinthProjectVersionsRequest {
                project_id: project_id.clone(),
                game_versions: Some([Arc::from(minecraft_version.as_str())].into()),
                loaders: Some([ModrinthLoader::Fabric].into()),
            };
            let versions = backend.meta.fetch(ModrinthProjectVersionsMetadataItem(request)).await?;
            for version in versions.0.iter() {
                let Some(file) = version.files.iter().find(|file| file.primary).or_else(|| version.files.first())
                else {
                    continue;
                };
                let is_test_version = version.version_type != Some(ModrinthVersionType::Release);
                add(&file.hashes.sha1, &file.filename, &file.url, file.size, is_test_version);
            }
        },
        ContentSource::CurseforgeProject { project_id } => {
            let request = CurseforgeGetModFilesRequest {
                mod_id: *project_id,
                game_version: Some(minecraft_version),
                mod_loader_type: Some(CurseforgeModLoaderType::Fabric as u32),
                release_types: None,
                page_size: Some(MAX_VERSIONS as u32),
            };
            let found = backend.meta.fetch(CurseforgeGetModFilesMetadataItem(&request)).await?;
            for file in found.data.iter() {
                let sha1 = file.hashes.iter().find(|hash| hash.algo == CurseforgeHashAlgo::Sha1);
                // Without a link the author doesn't allow the download.
                if let (Some(sha1), Some(url)) = (sha1, &file.download_url) {
                    let is_test_version =
                        CurseforgeReleaseType::from_u32(file.release_type) != CurseforgeReleaseType::Release;
                    add(&sha1.value, &file.file_name, url, file.file_length as usize, is_test_version);
                }
            }
        },
        _ => {},
    }
    files.truncate(MAX_VERSIONS);

    let versions = files.into_iter().map(|(sha1, download, is_test_version)| async move {
        let json = online_json(backend, sha1, &download).await?;
        let version = json.and_then(|json| ModVersion::new(&json, sha1, Some(download)));
        anyhow::Ok(version.map(|version| ModVersion {
            is_test_version,
            ..version
        }))
    });
    let versions: Vec<_> = futures::stream::iter(versions).buffered(8).collect().await;
    versions.into_iter().filter_map(Result::transpose).collect()
}

async fn online_json(
    backend: &BackendState,
    sha1: [u8; 20],
    download: &VersionDownload,
) -> anyhow::Result<Option<serde_json::Value>> {
    let sha1 = hex::encode(sha1);
    let in_library = backend.directories.content_library_dir.join(&sha1[..2]).join(format!("{sha1}.jar"));
    if let Ok(file) = std::fs::File::open(in_library)
        && let Ok(json) = read_fabric_json(io::BufReader::new(file))
    {
        return Ok(json);
    }

    let size = download.size as u64;
    let is_curseforge = url::Url::parse(&download.url)?
        .host_str()
        .is_some_and(|host| host.ends_with("forgecdn.net"));
    let mut parts: Vec<(u64, Vec<u8>)> = Vec::new();
    // The list of what is in a zip file is at the end.
    let mut start = size.saturating_sub(CHUNK);
    for _ in 0..16 {
        let end = (start + CHUNK).min(size);
        let mut request = backend.http_client_provider.redirecting().get(&*download.url);
        request = request.header(RANGE, format!("bytes={start}-{}", end.saturating_sub(1)));
        if is_curseforge {
            request = request.header("x-api-key", CURSEFORGE_API_KEY);
        }
        let response = request.send().await?.error_for_status()?;
        let is_part = response.status() == StatusCode::PARTIAL_CONTENT;
        parts.push((if is_part { start } else { 0 }, response.bytes().await?.to_vec()));

        let missing = Cell::new(None);
        let file = PartialFile {
            size,
            parts: &parts,
            position: 0,
            missing: &missing,
        };
        match (read_fabric_json(file), missing.get()) {
            (Ok(json), _) => return Ok(json),
            (Err(_), Some(position)) if is_part => start = position,
            (Err(err), _) => return Err(err.into()),
        }
    }
    anyhow::bail!("{} has too many files in it", download.filename)
}

/// A file of which only some parts are there.
struct PartialFile<'a> {
    size: u64,
    parts: &'a [(u64, Vec<u8>)],
    position: u64,
    /// Where something was read that isn't there.
    missing: &'a Cell<Option<u64>>,
}

impl Read for PartialFile<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.size || buffer.is_empty() {
            return Ok(0);
        }
        let found = self.parts.iter().find_map(|(start, bytes)| {
            let offset = usize::try_from(self.position.checked_sub(*start)?).ok()?;
            bytes.get(offset..).filter(|bytes| !bytes.is_empty())
        });
        let Some(found) = found else {
            self.missing.set(Some(self.position));
            return Err(io::Error::other("This part of the file isn't there"));
        };
        let count = found.len().min(buffer.len());
        buffer[..count].copy_from_slice(&found[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for PartialFile<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => self.size.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

/// Downloads the versions of a fix next to the ones that are there, and uses them on this computer.
pub async fn apply(backend: &Arc<BackendState>, id: InstanceID, fix: VersionFix, modal_action: &ModalAction) {
    let load = || async {
        let mods = Instance::load_content(backend.clone(), id, ContentFolder::Mods).await;
        mods.unwrap_or_default()
    };
    let used = |mods: &[InstanceContentSummary], change: &VersionChange| {
        let is_used = |summary: &&InstanceContentSummary| {
            summary.content_summary.id.as_ref() == Some(&change.id) && summary.enabled && !summary.other_version
        };
        mods.iter().find(is_used).cloned()
    };
    let has = |mods: &[InstanceContentSummary], used: &InstanceContentSummary, sha1: [u8; 20]| {
        mods.iter()
            .find(|other| other.is_same_mod(used) && other.content_summary.hash == sha1)
            .map(|other| other.id)
    };

    let mods = load().await;
    let files: Vec<ContentInstallFile> = fix
        .changes
        .iter()
        .filter_map(|change| {
            let new = change.to.as_ref()?;
            let (download, used) = (new.download.as_ref()?, used(&mods, change)?);
            if has(&mods, &used, new.sha1).is_some() {
                return None;
            }
            let path = InstancePath::InContentFolder {
                folder: ContentFolder::Mods,
                path: used.relative_path.with_file_name(&download.filename)?,
            };
            Some(ContentInstallFile {
                replace_old: None,
                path: ContentInstallPath::from(path),
                download: ContentDownload::Url {
                    url: download.url.clone(),
                    sha1: new.sha1,
                    size: download.size,
                },
                content_source: download.source.clone(),
                reason: ContentInstallReason::Update,
            })
        })
        .collect();
    if !files.is_empty() {
        let minecraft_version = {
            let mut instance_state = backend.instance_state.write();
            let Some(instance) = instance_state.instances.get_mut(id) else {
                return;
            };
            instance.configuration.get().minecraft_version
        };
        let install = ContentInstall {
            target: InstallTarget::Instance(id),
            loader: Loader::Fabric,
            minecraft_version,
            files: files.into(),
        };
        // Everything is downloaded before the first file is changed.
        backend.install_content(install, modal_action.clone()).await;
        if modal_action.get_error_message().is_some() {
            return;
        }
    }

    let mods = load().await;
    let mut instance_state = backend.instance_state.write();
    let Some(instance) = instance_state.instances.get_mut(id) else {
        return;
    };
    for change in &fix.changes {
        let Some(used) = used(&mods, change) else {
            continue;
        };
        match &change.to {
            Some(new) => {
                if let Some(version) = has(&mods, &used, new.sha1) {
                    crate::mod_versions::use_version(backend, instance, version);
                }
            },
            None => crate::mod_versions::set_enabled(backend, instance, &[used.id], false),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn version(json: Value, is_online: bool) -> ModVersion {
        let sha1 = std::array::from_fn(|index| json.to_string().bytes().nth(index).unwrap_or(0));
        let download = is_online.then(|| VersionDownload {
            filename: "".into(),
            url: "".into(),
            size: 0,
            source: ContentSource::Manual,
        });
        ModVersion::new(&json, sha1, download).unwrap()
    }

    /// The first version is the one that is used.
    fn versions(json: Vec<Value>) -> Mod {
        Mod {
            name: json[0]["id"].as_str().unwrap().into(),
            versions: json.into_iter().enumerate().map(|(index, json)| version(json, index > 0)).collect(),
            look_in: None,
        }
    }

    fn sodium(version: &str, breaks_iris: &str) -> Value {
        json!({ "id": "sodium", "version": version, "provides": ["indium"], "breaks": { "iris": breaks_iris },
            "depends": { "minecraft": "26.3.x", "fabric-rendering-fluids-v1": ">=2.0.0" } })
    }

    fn iris(version: &str, sodium: &str) -> Value {
        json!({ "id": "iris", "version": version, "depends": { "sodium": [sodium], "fabricloader": ">=0.12.3" } })
    }

    fn voxy(version: &str, sodium: [&str; 2]) -> Value {
        json!({ "id": "voxy", "version": version, "depends": { "sodium": sodium }, "breaks": { "iris": ">=1.12-" } })
    }

    fn options(version: &str, sodium: &str) -> Value {
        json!({ "id": "reeses-sodium-options", "version": version, "depends": { "sodium": sodium } })
    }

    fn culling(version: &str, breaks_sodium: &str) -> Value {
        json!({ "id": "moreculling", "version": version, "breaks": { "sodium": breaks_sodium } })
    }

    fn finder(mods: Vec<Vec<Value>>) -> Finder {
        Finder {
            mods: mods.into_iter().map(versions).collect(),
            minecraft: FabricVersion::parse("26.3"),
            loader: Some(FabricVersion::parse("0.20.1")),
        }
    }

    /// The real rules of these mods for Minecraft 26.3.
    fn real_mods() -> Vec<Vec<Value>> {
        vec![
            vec![
                iris("1.11.7+mc26.3", "0.9.x"),
                iris("1.12.3+mc26.3", ">=0.9.3-"),
                iris("1.11.6+mc26.3", "0.9.x"),
            ],
            vec![
                sodium("0.9.4+mc26.3", "<=1.12.0"),
                sodium("0.9.4-beta.3+mc26.3", "<=1.12.0"),
                sodium("0.9.3+mc26.3", "<=1.12.0"),
                sodium("0.9.3-beta.4+mc26.3", "<=1.11.7"),
                sodium("0.9.3-beta.3+mc26.3", "<=1.11.2"),
                sodium("0.9.2+mc26.3", "<=1.11.2"),
            ],
            vec![
                voxy("0.2.21-beta", ["=0.9.3", ">=0.9.4- <=0.9.4"]),
                voxy("0.2.20-beta", ["=0.9.2", ">=0.9.3- <=0.9.3"]),
            ],
            vec![
                options("2.2.9+mc26.3", "=0.9.4+mc26.3"),
                options("2.2.7+mc26.3", "=0.9.4+mc26.3"),
                options("2.2.6+mc26.3", "=0.9.3+mc26.3"),
                options("2.2.6-beta.2+mc26.3", "=0.9.3-beta.3+mc26.3"),
                options("2.2.5+mc26.3", "=0.9.2+mc26.3"),
                options("2.2.4+mc26.3", "=0.9.2+mc26.3"),
            ],
            vec![culling("1.9.2", "<=0.9.3-beta.1"), culling("1.9.1", "<=0.6.6")],
        ]
    }

    fn solve(mods: Vec<Vec<Value>>, a: &str, b: &str) -> Vec<String> {
        let Ok(fixes) = finder(mods).fixes(&[(a.into(), b.into())]) else {
            panic!("all versions are there");
        };
        let describe = |change: &VersionChange| match &change.to {
            Some(new) => format!("{} {}", change.name, new.version),
            None => format!("{} off", change.name),
        };
        let describe = |fix: &VersionFix| fix.changes.iter().map(describe).collect::<Vec<_>>().join(", ");
        fixes.iter().map(describe).collect()
    }

    #[test]
    fn everything_that_needs_the_other_version_changes_too() {
        assert_eq!(
            solve(real_mods(), "sodium", "iris"),
            [
                "sodium 0.9.2, moreculling 1.9.1, reeses-sodium-options 2.2.5, voxy 0.2.20-beta",
                "iris 1.12.3, voxy off",
                "iris off",
            ]
        );
    }

    #[test]
    fn versions_that_are_there_are_better_than_new_ones() {
        let mut mods = real_mods();
        mods.truncate(2);
        assert_eq!(solve(mods, "sodium", "iris"), ["iris 1.12.3", "sodium 0.9.2", "iris off"]);

        let mut have = finder(real_mods()[..2].to_vec());
        have.mods[1].versions[5].download = None;
        let Ok(fixes) = have.fixes(&[("sodium".into(), "iris".into())]) else {
            panic!("all versions are there");
        };
        assert_eq!(&*fixes[0].changes[0].to.as_ref().unwrap().version, "0.9.2");
    }

    #[test]
    fn a_mod_for_another_version_of_the_game() {
        let old = |version: &str, minecraft: &str| json!({ "id": "old", "version": version, "depends": { "minecraft": minecraft, "java": ">=99" } });
        let mods = vec![vec![old("1.0", "1.20.1"), old("3.0", "26.4"), old("2.0", "~26.3")]];
        assert_eq!(solve(mods, "old", "minecraft"), ["old 2.0", "old off"]);
    }

    #[test]
    fn versions_that_need_something_new_are_left_out() {
        let mut mods = real_mods();
        mods.truncate(2);
        mods[0][1]["depends"]["new-library"] = "*".into();
        assert_eq!(solve(mods.clone(), "sodium", "iris"), ["sodium 0.9.2", "iris off"]);
        // It brings the library itself.
        mods[0][1]["jars"] = json!([{ "file": "META-INF/jars/new-library-1.0.jar" }]);
        assert_eq!(solve(mods, "sodium", "iris"), ["iris 1.12.3", "sodium 0.9.2", "iris off"]);
    }

    #[test]
    fn both_can_need_another_version() {
        let mods = vec![
            vec![iris("1.0", "1.0"), iris("2.0", "3.0")],
            vec![sodium("2.0", "9"), sodium("3.0", "9")],
        ];
        assert_eq!(solve(mods, "iris", "sodium"), ["iris 2.0, sodium 3.0", "iris off"]);
    }

    #[test]
    fn asks_for_versions_only_when_needed() {
        let mut finder = finder(real_mods());
        assert!(finder.fixes(&[("nothing".into(), "iris".into())]).is_ok_and(|fixes| fixes.is_empty()));
        let summary = InstanceContentSummary {
            content_summary: bridge::instance::UNKNOWN_CONTENT_SUMMARY.clone(),
            id: bridge::instance::InstanceContentID::dangling(),
            filename: "".into(),
            lowercase_search_keys: Arc::new([]),
            filename_hash: 0,
            modified_unix_ms: 0,
            content_folder: ContentFolder::Mods,
            relative_path: bridge::safe_path::SafePath::new("mod.jar").unwrap(),
            can_toggle: true,
            enabled: true,
            content_source: ContentSource::Manual,
            linked: false,
            update: bridge::instance::ContentUpdateContext::new(
                bridge::instance::ContentUpdateStatus::Unknown,
                Loader::Fabric,
                "",
            ),
            disabled_children: Default::default(),
            version_count: 1,
            other_version: false,
        };
        finder.mods[3].look_in = Some(summary);
        assert!(matches!(finder.fixes(&[("sodium".into(), "iris".into())]), Err(NeedVersions(3))));
    }

    #[test]
    fn reads_a_file_of_which_only_parts_are_there() {
        use std::io::{Cursor, Write};

        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.start_file(FABRIC_JSON, stored).unwrap();
        writer.write_all(br#"{"id":"a","version":"1"}"#).unwrap();
        writer.start_file("big", stored).unwrap();
        writer.write_all(&[7; 5000]).unwrap();
        let bytes = writer.finish().unwrap().into_inner();

        let size = bytes.len();
        let read = |parts: &[(u64, Vec<u8>)]| {
            let missing = Cell::new(None);
            let file = PartialFile {
                size: size as u64,
                parts,
                position: 0,
                missing: &missing,
            };
            (read_fabric_json(file).ok().flatten(), missing.get())
        };
        let mut parts = vec![(size as u64 - 50, bytes[size - 50..].to_vec())];
        let json = loop {
            match read(&parts) {
                (Some(json), _) => break json,
                (None, missing) => {
                    let start = missing.unwrap();
                    let end = (start as usize + 1000).min(size);
                    parts.push((start, bytes[start as usize..end].to_vec()));
                },
            }
        };
        assert_eq!(json["id"], "a");
        // The big file in the middle isn't needed.
        assert!(parts.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() < size);
    }
}
