//! Finds what files that were added by hand are on Modrinth or CurseForge: the same file if a site
//! has it, or else something with a similar name. Also tells whether a site has a newer version of
//! a linked file, which can be a file that the site doesn't know.

use std::{cmp::Ordering, path::PathBuf, sync::Arc};

use bridge::{
    instance::{ContentFolder, InstanceContentID, InstanceContentSummary, InstanceID},
    online_match::{Certainty, ContentLink, FoundMatches, LocalFile, OnlineMatch},
};
use futures::future::join_all;
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use schema::{
    content::ContentSource,
    curseforge::{
        CurseforgeClassId, CurseforgeFingerprintRequest, CurseforgeHit, CurseforgeSearchRequest, MINECRAFT_GAME_ID,
    },
    instance::UpdateChannel,
    modrinth::{
        ModrinthHit, ModrinthLoader, ModrinthProjectType, ModrinthProjectVersionsRequest, ModrinthProjectsRequest,
        ModrinthSearchIndex, ModrinthSearchRequest, ModrinthVersionsFromHashesRequest,
    },
};
use strum::IntoEnumIterator;
use tokio::sync::Semaphore;
use ustr::Ustr;

use crate::{
    BackendState,
    local_file::{normalise, words_in_filename},
    metadata::{
        items::{
            CurseforgeFingerprintMetadataItem, CurseforgeProjectItem, CurseforgeSearchMetadataItem,
            MinecraftVersionManifestMetadataItem, ModrinthProjectVersionsMetadataItem, ModrinthProjectsMetadataItem,
            ModrinthSearchMetadataItem, ModrinthVersionsFromHashesMetadataItem,
        },
        manager::{MetaLoadError, MetadataManager},
    },
    mod_metadata::ContentUpdateAction,
};

const MODRINTH: &str = "Modrinth";
const CURSEFORGE: &str = "CurseForge";

/// How many results to ask each site for.
const RESULTS: usize = 10;
/// How alike names have to be, from 0 to 1.
const SIMILAR: f32 = 0.5;

fn project_type(content: &InstanceContentSummary) -> (ModrinthProjectType, CurseforgeClassId) {
    match content.content_folder {
        ContentFolder::Mods if content.content_summary.extra.modpack_files().is_some() => {
            (ModrinthProjectType::Modpack, CurseforgeClassId::Modpack)
        },
        ContentFolder::Mods => (ModrinthProjectType::Mod, CurseforgeClassId::Mod),
        ContentFolder::ResourcePacks => (ModrinthProjectType::Resourcepack, CurseforgeClassId::Resourcepack),
        ContentFolder::Shaders => (ModrinthProjectType::Shader, CurseforgeClassId::Shader),
    }
}

/// How alike two names are, from 0 to 1: the share of pairs of letters that both have.
fn likeness(a: &str, b: &str) -> f32 {
    let (a, b) = (normalise(a), normalise(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let pairs = |name: &str| name.chars().zip(name.chars().skip(1)).collect::<Vec<_>>();
    let (a, mut b) = (pairs(&a), pairs(&b));
    let total = a.len() + b.len();
    let shared = a
        .iter()
        .filter(|pair| {
            let found = b.iter().position(|other| other == *pair);
            found.map(|index| b.swap_remove(index)).is_some()
        })
        .count();
    if total == 0 {
        0.0
    } else {
        (2 * shared) as f32 / total as f32
    }
}

/// What a file says about itself.
struct Names {
    /// The id of the mod, which is often in the address of its page.
    id: Option<Arc<str>>,
    /// Its name, and the one in its file name.
    names: Vec<String>,
    authors: String,
}

impl Names {
    fn of(content: &InstanceContentSummary) -> Self {
        let summary = &content.content_summary;
        let from_filename = words_in_filename(&content.filename).join(" ");
        let names = summary.name.iter().map(|name| name.to_string()).chain([from_filename]);
        Self {
            id: summary.id.clone(),
            names: names.filter(|name| !normalise(name).is_empty()).collect(),
            authors: normalise(&summary.authors),
        }
    }

    /// What to search for, best first.
    fn queries(&self) -> Vec<&str> {
        let mut seen = FxHashSet::default();
        self.names
            .iter()
            .map(String::as_str)
            .chain(self.id.as_deref())
            .filter(|query| seen.insert(query.to_lowercase()))
            .collect()
    }

    /// How sure it is that this is `name`, whose page has `slug` in its address, and how alike the names are.
    fn compare(&self, name: &str, slug: &str) -> (Certainty, f32) {
        let likeness = self.names.iter().map(|own| likeness(own, name)).fold(0.0, f32::max);
        let same_id = self.id.as_ref().is_some_and(|id| normalise(id) == normalise(slug));
        let certainty = if likeness == 1.0 || (same_id && likeness >= SIMILAR) {
            Certainty::SameName
        } else if same_id || likeness >= SIMILAR {
            Certainty::SimilarName
        } else {
            Certainty::Different
        };
        (certainty, likeness)
    }

    fn is_by(&self, author: &str) -> bool {
        let author = normalise(author);
        author.chars().count() >= 3 && self.authors.contains(&author)
    }
}

/// A match with the address of its page, which is only for comparing.
struct Hit {
    slug: Arc<str>,
    online: OnlineMatch,
}

/// Best first. What the names don't settle stays in the order of the sites.
fn rank(names: &Names, hits: Vec<Hit>, keep_different: bool) -> Vec<OnlineMatch> {
    let mut ranked: Vec<_> = hits
        .into_iter()
        .map(|Hit { slug, mut online }| {
            let (certainty, likeness) = names.compare(&online.name, &slug);
            online.certainty = certainty;
            ((certainty, names.is_by(&online.author), likeness), online)
        })
        .filter(|((certainty, ..), _)| keep_different || *certainty > Certainty::Different)
        .collect();
    ranked.sort_by(|(a, _), (b, _)| b.partial_cmp(a).unwrap_or(Ordering::Equal));
    ranked.into_iter().map(|(_, online)| online).collect()
}

fn from_modrinth(hit: &ModrinthHit) -> Hit {
    let slug = hit.slug.clone().unwrap_or_else(|| hit.project_id.clone());
    Hit {
        online: OnlineMatch {
            source: ContentSource::ModrinthProject {
                project_id: hit.project_id.clone(),
            },
            certainty: Certainty::Different,
            name: hit.title.clone().unwrap_or_else(|| slug.clone()),
            author: hit.author.clone(),
            description: hit.description.clone().unwrap_or_default(),
            icon_url: hit.icon_url.clone().filter(|url| !url.is_empty()),
            url: format!("https://modrinth.com/{}/{slug}", hit.project_type.as_str()).into(),
        },
        slug,
    }
}

fn curseforge_url(id: u32) -> Arc<str> {
    format!("https://www.curseforge.com/projects/{id}").into()
}

fn from_curseforge(hit: &CurseforgeHit) -> Hit {
    Hit {
        online: OnlineMatch {
            source: ContentSource::CurseforgeProject { project_id: hit.id },
            certainty: Certainty::Different,
            name: hit.name.clone(),
            author: hit.authors.first().map(|author| author.name.clone()).unwrap_or_default(),
            description: hit.summary.clone(),
            icon_url: hit.logo.as_ref().map(|logo| logo.thumbnail_url.clone()).filter(|url| !url.is_empty()),
            url: hit
                .links
                .as_ref()
                .map_or_else(|| curseforge_url(hit.id), |links| links.website_url.clone()),
        },
        slug: hit.slug.clone(),
    }
}

struct Finder {
    meta: Arc<MetadataManager>,
    requests: Semaphore,
    failed: Mutex<Vec<(&'static str, String)>>,
}

/// Looks for what `content` is online. With a `query`, looks for that instead of its name.
pub async fn find(
    backend: Arc<BackendState>,
    id: InstanceID,
    content: Vec<InstanceContentID>,
    query: Option<Arc<str>>,
) -> FoundMatches {
    let mut files = Vec::with_capacity(content.len());
    if let Some(instance) = backend.instance_state.write().instances.get_mut(id) {
        let directories = instance.get_active_content_directories();
        for content in content {
            if let Some((content, _)) = instance.try_get_content(content) {
                files.push((content.clone(), directories.resolve(content.instance_path())));
            }
        }
    }

    let finder = Finder {
        meta: backend.meta.clone(),
        requests: Semaphore::new(4),
        failed: Default::default(),
    };
    let mut same = match query {
        Some(_) => FxHashMap::default(),
        None => finder.same_files(&files).await,
    };
    let files = join_all(files.iter().map(|(content, _)| {
        let same = same.remove(&content.content_summary.hash);
        let (finder, query) = (&finder, query.as_deref());
        async move {
            LocalFile {
                hash: content.content_summary.hash,
                name: content.content_summary.name.clone().unwrap_or_else(|| content.filename.clone()),
                matches: match same {
                    Some(same) => same,
                    None => finder.similar_names(content, query).await,
                },
            }
        }
    }))
    .await;
    FoundMatches {
        files,
        failed: finder.failed.into_inner(),
    }
}

/// Where a file is from that wasn't downloaded with Pandora, or was on another computer. `None` if no
/// site has it.
pub async fn source_of(
    backend: &BackendState,
    content: &InstanceContentSummary,
    path: PathBuf,
) -> Result<Option<ContentSource>, String> {
    let finder = Finder {
        meta: backend.meta.clone(),
        requests: Semaphore::new(4),
        failed: Default::default(),
    };
    let same = finder.same_files(&[(content.clone(), path)]).await;
    if let Some(online) = same.into_values().flatten().next() {
        return Ok(Some(online.source));
    }
    match finder.failed.into_inner().pop() {
        Some((site, error)) => Err(format!("{site} didn't answer: {error}")),
        None => Ok(None),
    }
}

impl Finder {
    /// The answer of a site, or `None` if it didn't give one, which the user is told once.
    fn answer<T>(&self, site: &'static str, result: Result<T, MetaLoadError>) -> Option<T> {
        result
            .map_err(|error| {
                log::warn!("{site} didn't answer: {error}");
                let mut failed = self.failed.lock();
                if !failed.iter().any(|(other, _)| *other == site) {
                    failed.push((site, error.to_string()));
                }
            })
            .ok()
    }

    /// The files that a site has, by their hash.
    async fn same_files(&self, files: &[(InstanceContentSummary, PathBuf)]) -> FxHashMap<[u8; 20], Vec<OnlineMatch>> {
        let mut same: FxHashMap<[u8; 20], Vec<OnlineMatch>> = FxHashMap::default();
        let (modrinth, curseforge) = futures::join!(self.same_on_modrinth(files), self.same_on_curseforge(files));
        for (hash, online) in modrinth.into_iter().flatten().chain(curseforge.into_iter().flatten()) {
            same.entry(hash).or_default().push(online);
        }
        same
    }

    async fn same_on_modrinth(
        &self,
        files: &[(InstanceContentSummary, PathBuf)],
    ) -> Option<Vec<([u8; 20], OnlineMatch)>> {
        let versions = self.answer(
            MODRINTH,
            self.meta
                .fetch(ModrinthVersionsFromHashesMetadataItem(&ModrinthVersionsFromHashesRequest {
                    hashes: files
                        .iter()
                        .map(|(content, _)| hex::encode(content.content_summary.hash).into())
                        .collect(),
                    algorithm: "sha1".into(),
                }))
                .await,
        )?;
        let project_of = |content: &InstanceContentSummary| {
            Some(versions.0.get(&*hex::encode(content.content_summary.hash))?.as_ref()?.project_id.clone())
        };
        let ids: FxHashSet<Arc<str>> = files.iter().filter_map(|(content, _)| project_of(content)).collect();
        if ids.is_empty() {
            return None;
        }
        let projects = self.answer(
            MODRINTH,
            self.meta
                .fetch(ModrinthProjectsMetadataItem(&ModrinthProjectsRequest {
                    ids: ids.into_iter().collect(),
                }))
                .await,
        )?;
        Some(
            files
                .iter()
                .filter_map(|(content, _)| {
                    let id = project_of(content)?;
                    let project = projects.0.iter().find(|project| project.id == id)?;
                    let slug = project.slug.clone().unwrap_or_else(|| id.clone());
                    Some((
                        content.content_summary.hash,
                        OnlineMatch {
                            certainty: Certainty::SameFile,
                            name: project.title.clone().unwrap_or_else(|| slug.clone()),
                            author: Default::default(),
                            description: project.description.clone().unwrap_or_default(),
                            icon_url: project.icon_url.clone().filter(|url| !url.is_empty()),
                            url: format!("https://modrinth.com/{}/{slug}", project.project_type.as_str()).into(),
                            source: ContentSource::ModrinthProject { project_id: id },
                        },
                    ))
                })
                .collect(),
        )
    }

    async fn same_on_curseforge(
        &self,
        files: &[(InstanceContentSummary, PathBuf)],
    ) -> Option<Vec<([u8; 20], OnlineMatch)>> {
        let paths: Vec<_> = files.iter().map(|(content, path)| (content.content_summary.hash, path.clone())).collect();
        let fingerprints: FxHashMap<u32, [u8; 20]> = tokio::task::spawn_blocking(move || {
            paths
                .into_iter()
                .filter_map(|(hash, path)| Some((crate::fs::get_curseforge_hash(&path).ok()?, hash)))
                .collect()
        })
        .await
        .ok()?;
        if fingerprints.is_empty() {
            return None;
        }
        let found = self.answer(
            CURSEFORGE,
            self.meta
                .fetch(CurseforgeFingerprintMetadataItem(&CurseforgeFingerprintRequest {
                    fingerprints: fingerprints.keys().copied().collect(),
                }))
                .await,
        )?;
        let matches = join_all(found.data.exact_matches.iter().map(async |found| {
            let hash = *fingerprints.get(&found.file.file_fingerprint)?;
            let id = found.file.mod_id;
            let project = {
                let _permit = self.requests.acquire().await;
                self.answer(CURSEFORGE, self.meta.fetch(CurseforgeProjectItem { project_id: id }).await)?
            };
            Some((
                hash,
                OnlineMatch {
                    source: ContentSource::CurseforgeProject { project_id: id },
                    certainty: Certainty::SameFile,
                    name: project.name.clone(),
                    author: Default::default(),
                    description: Default::default(),
                    icon_url: None,
                    url: project.links.website_url.clone(),
                },
            ))
        }))
        .await;
        Some(matches.into_iter().flatten().collect())
    }

    async fn similar_names(&self, content: &InstanceContentSummary, query: Option<&str>) -> Vec<OnlineMatch> {
        let names = Names::of(content);
        if let Some(query) = query {
            return rank(&names, self.search(content, query).await, true);
        }
        let mut best = Vec::new();
        for query in names.queries() {
            let found = rank(&names, self.search(content, query).await, false);
            let certainty = |matches: &[OnlineMatch]| matches.first().map(|online| online.certainty);
            if certainty(&found) > certainty(&best) {
                best = found;
            }
            if certainty(&best) == Some(Certainty::SameName) {
                break;
            }
        }
        best
    }

    async fn search(&self, content: &InstanceContentSummary, query: &str) -> Vec<Hit> {
        let (project_type, class) = project_type(content);
        let modrinth = async {
            let _permit = self.requests.acquire().await;
            self.answer(
                MODRINTH,
                self.meta
                    .fetch(ModrinthSearchMetadataItem(&ModrinthSearchRequest {
                        query: Some(query.into()),
                        facets: Some(format!("[[\"project_type={}\"]]", project_type.as_str()).into()),
                        index: ModrinthSearchIndex::Relevance,
                        offset: 0,
                        limit: RESULTS,
                    }))
                    .await,
            )
        };
        let curseforge = async {
            let _permit = self.requests.acquire().await;
            self.answer(
                CURSEFORGE,
                self.meta
                    .fetch(CurseforgeSearchMetadataItem(&CurseforgeSearchRequest {
                        game_id: MINECRAFT_GAME_ID,
                        class_id: class as u32,
                        category_ids: None,
                        game_version: None,
                        search_filter: Some(query.into()),
                        mod_loader_types: None,
                        // Popularity.
                        sort_field: 2,
                        index: 0,
                        page_size: RESULTS as u32,
                    }))
                    .await,
            )
        };
        let (modrinth, curseforge) = futures::join!(modrinth, curseforge);
        let mut hits: Vec<Hit> = modrinth.iter().flat_map(|result| result.hits.iter().map(from_modrinth)).collect();
        hits.extend(curseforge.iter().flat_map(|result| result.data.iter().map(from_curseforge)));
        hits
    }
}

/// Links files to what the user picked, or undoes that.
pub fn link(backend: &Arc<BackendState>, links: Vec<ContentLink>) {
    {
        let mut updates = backend.mod_metadata_manager.updates.write();
        updates.retain(|key, _| !links.iter().any(|link| link.hash == key.hash));
    }
    for ContentLink { hash, to } in links {
        match to {
            // The site has this file, so it's as good as downloaded from there.
            Some(online) if online.certainty == Certainty::SameFile => {
                backend.mod_metadata_manager.set_content_source(hash, online.source)
            },
            Some(online) => backend.mod_metadata_manager.link_content(hash, Some(online.source)),
            None => backend.mod_metadata_manager.link_content(hash, None),
        }
    }
    for instance in backend.instance_state.write().instances.iter_mut() {
        for folder in ContentFolder::iter() {
            instance.mark_content_dirty(backend, folder, crate::fs::FolderChanges::all_dirty(), true);
        }
    }
}

/// The version of the mod in a text such as `mc1.21.4-0.6.13-fabric`, without that of the game.
fn mod_version(text: &str, is_game_version: &impl Fn(&str) -> bool) -> Option<Vec<u32>> {
    let text = text.to_lowercase();
    let mut versions: Vec<(&str, Vec<u32>)> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter_map(|part| {
            let part = part.trim_matches('.');
            let part = part.strip_prefix(['v', 'r']).unwrap_or(part);
            Some((part, part.split('.').map(|number| number.parse().ok()).collect::<Option<_>>()?))
        })
        .collect();
    if versions.iter().any(|(_, numbers)| numbers.len() > 1) {
        versions.retain(|(_, numbers)| numbers.len() > 1);
    }
    // Mods can have the same version as an old Minecraft, such as 1.2.1.
    let index = match &*versions {
        [(version, _)] if text.trim_start_matches(['v', 'r']).starts_with(version) => 0,
        _ => versions.iter().position(|(version, _)| !is_game_version(version))?,
    };
    let mut numbers = versions.swap_remove(index).1;
    while numbers.last() == Some(&0) {
        numbers.pop();
    }
    Some(numbers)
}

/// Compares the version online with the one of a file. `None` if that can't be told.
fn compare_versions(online: &str, local: &str, is_game_version: impl Fn(&str) -> bool) -> Option<Ordering> {
    let order = mod_version(online, &is_game_version)?.cmp(&mod_version(local, &is_game_version)?);
    let same_text = normalise(online.trim_start_matches('v')) == normalise(local.trim_start_matches('v'));
    let is_test_version = |text: &str| {
        let text = text.to_lowercase();
        ["alpha", "beta", "rc", "pre", "snapshot"].iter().any(|word| text.contains(word))
    };
    // 1.0-beta.2 comes before 1.0.
    let unclear = order == Ordering::Equal && !same_text && (is_test_version(online) || is_test_version(local));
    (!unclear).then_some(order)
}

fn without_extension(filename: &str) -> &str {
    let filename = filename.trim_end_matches(".disabled");
    filename.rsplit_once('.').map_or(filename, |(stem, _)| stem)
}

/// `update`, if the version it has is newer than a file that the site doesn't know.
pub async fn if_newer(
    meta: &Arc<MetadataManager>,
    content: &InstanceContentSummary,
    online_version: &str,
    update: ContentUpdateAction,
) -> ContentUpdateAction {
    // Without the versions of the game, one could be taken for the version of the mod.
    let Ok(manifest) = meta.fetch(MinecraftVersionManifestMetadataItem).await else {
        return ContentUpdateAction::ManualInstall;
    };
    let local = match &*content.content_summary.version_str {
        "" => without_extension(&content.filename),
        version => version,
    };
    match compare_versions(online_version, local, |version| manifest.versions.iter().any(|game| game.id == version)) {
        Some(Ordering::Greater) => update,
        Some(_) => ContentUpdateAction::AlreadyUpToDate,
        // The user can still pick a version.
        None => ContentUpdateAction::ManualInstall,
    }
}

/// Like [`if_newer`], for a file of CurseForge.
pub async fn if_newer_file(
    meta: &Arc<MetadataManager>,
    content: &InstanceContentSummary,
    filename: &str,
    update: ContentUpdateAction,
) -> ContentUpdateAction {
    if_newer(meta, content, without_extension(filename), update).await
}

/// Looks for an update of a file that Modrinth doesn't know, but whose project is known.
pub async fn modrinth_update(
    meta: &Arc<MetadataManager>,
    content: &InstanceContentSummary,
    source: &ContentSource,
    instance_loader: ModrinthLoader,
    minecraft_version: Ustr,
    update_channel: UpdateChannel,
) -> Result<ContentUpdateAction, MetaLoadError> {
    let ContentSource::ModrinthProject { project_id } = source else {
        return Ok(ContentUpdateAction::ErrorNotFound);
    };
    let versions = match meta
        .fetch(ModrinthProjectVersionsMetadataItem(ModrinthProjectVersionsRequest {
            project_id: project_id.clone(),
            game_versions: Some([Arc::from(minecraft_version.as_str())].into()),
            loaders: Some(content.content_summary.extra.modrinth_loaders(instance_loader)),
        }))
        .await
    {
        Err(MetaLoadError::NonOK(404)) => return Ok(ContentUpdateAction::ErrorNotFound),
        versions => versions?,
    };
    // The newest is first.
    let newest = update_channel.modrinth_version_types_with_fallback().iter().find_map(|types| {
        versions
            .0
            .iter()
            .find(|version| version.version_type.is_some_and(|version_type| types.contains(&version_type)))
    });
    let Some(newest) = newest else {
        return Ok(ContentUpdateAction::ErrorNotFound);
    };
    let Some(file) = newest.files.iter().find(|file| file.primary).or_else(|| newest.files.first()) else {
        return Ok(ContentUpdateAction::ErrorNotFound);
    };
    let update = ContentUpdateAction::Modrinth {
        file: file.clone(),
        project_id: project_id.clone(),
    };
    let version = newest.version_number.as_deref().unwrap_or_else(|| without_extension(&file.filename));
    Ok(if_newer(meta, content, version, update).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(id: Option<&str>, name: &str, authors: &str) -> Names {
        Names {
            id: id.map(Into::into),
            names: vec![name.to_string()],
            authors: normalise(authors),
        }
    }

    fn hit(name: &str, slug: &str, author: &str) -> Hit {
        Hit {
            slug: slug.into(),
            online: OnlineMatch {
                source: ContentSource::Manual,
                certainty: Certainty::Different,
                name: name.into(),
                author: author.into(),
                description: "".into(),
                icon_url: None,
                url: "".into(),
            },
        }
    }

    #[test]
    fn compares_names() {
        for (id, own, name, slug, certainty) in [
            (Some("sodium"), "Sodium", "Sodium", "sodium", Certainty::SameName),
            (Some("sodium"), "Sodium", "Sodium Extra", "sodium-extra", Certainty::SimilarName),
            (Some("sodium"), "Sodium", "Lithium", "lithium", Certainty::Different),
            (Some("jei"), "Just Enough Items", "Just Enough Items (JEI)", "jei", Certainty::SameName),
            (
                Some("xaerominimap"),
                "Xaero's Minimap",
                "Xaero's Minimap (Fair-Play)",
                "xaeros-minimap-fair",
                Certainty::SimilarName,
            ),
            (
                None,
                "Complementary Reimagined",
                "Complementary Shaders - Reimagined",
                "complementary-reimagined",
                Certainty::SimilarName,
            ),
            // Many mods have an id like this, so it says little by itself.
            (Some("core"), "My Library", "Core", "core", Certainty::SimilarName),
            (None, "", "Sodium", "sodium", Certainty::Different),
        ] {
            assert_eq!(names(id, own, "").compare(name, slug).0, certainty, "{own} and {name}");
        }
    }

    #[test]
    fn puts_the_same_name_and_author_first() {
        let hits = || {
            vec![
                hit("Mouse Tweaks Fix", "fix", "someone"),
                hit("Mouse Tweaks", "copy", "copycat"),
                hit("Mouse Tweaks", "mouse-tweaks", "YaLTeR"),
                hit("Lithium", "lithium", "someone"),
            ]
        };
        let order = |keep_different| {
            rank(&names(None, "Mouse Tweaks", "By YaLTeR"), hits(), keep_different)
                .iter()
                .map(|online| format!("{} by {}", online.name, online.author))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            order(false),
            [
                "Mouse Tweaks by YaLTeR",
                "Mouse Tweaks by copycat",
                "Mouse Tweaks Fix by someone"
            ]
        );
        assert_eq!(order(true).len(), 4);
    }

    #[test]
    fn tells_which_version_is_newer() {
        let is_game_version = |version: &str| {
            [
                "1.0", "1.1", "1.2.1", "1.21", "1.21.1", "1.21.4", "26.3", "26.4", "26.4.1",
            ]
            .contains(&version)
        };
        for (online, local, order) in [
            ("mc1.21.4-0.6.13-fabric", "v0.6.9+mc1.21.4", Some(Ordering::Greater)),
            ("mc1.21.4-0.6.13-fabric", "v0.6.13+mc1.21.1", Some(Ordering::Equal)),
            ("0.170.1+26.4.1", "v0.171.0+26.4.1", Some(Ordering::Less)),
            ("fabric-26.4-26.6.4", "v26.6.3", Some(Ordering::Greater)),
            ("jei-26.4.1-fabric-32.5.0.18", "v32.5.0.17", Some(Ordering::Greater)),
            ("r5.10.1", "ComplementaryReimagined_r5.9.3", Some(Ordering::Greater)),
            // A version of the mod that Minecraft had too.
            ("1.2.2", "v1.2.1", Some(Ordering::Greater)),
            ("1.2", "v1.2.0", Some(Ordering::Equal)),
            ("2.0", "Faithful 32x - 1.21", None),
            ("1.0", "v1.0-beta.2", None),
            ("0.2.21-beta", "v0.2.21-beta", Some(Ordering::Equal)),
            ("0.2.21-beta", "v0.2.20-beta", Some(Ordering::Greater)),
            ("Summer update", "v1.0", None),
            ("1.1-1.21", "v3.0", None),
        ] {
            assert_eq!(compare_versions(online, local, is_game_version), order, "{online} and {local}");
        }
    }
}
