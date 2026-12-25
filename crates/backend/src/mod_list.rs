//! Looks up the mods, resource packs and shaders in a pasted list: links to Modrinth or CurseForge,
//! links to Modrinth collections, or Modrinth names such as `sodium`, one per line.

use std::sync::Arc;

use bridge::{
    install::ContentDownload,
    instance::{ContentFolder, InstanceID},
    mod_list::{FoundList, ListedContent, ListedState},
};
use futures::future::{join_all, try_join_all};
use rustc_hash::{FxHashMap, FxHashSet};
use schema::{
    content::ContentSource,
    curseforge::{CurseforgeClassId, CurseforgeGetModFilesRequest, CurseforgeSearchRequest, MINECRAFT_GAME_ID},
    loader::Loader,
    modrinth::{
        ModrinthLoader, ModrinthProjectResult, ModrinthProjectType, ModrinthProjectVersionsRequest,
        ModrinthProjectsRequest,
    },
};
use strum::IntoEnumIterator;
use ustr::Ustr;

use crate::{
    BackendState,
    instance::Instance,
    metadata::{
        items::{
            CurseforgeGetModFilesMetadataItem, CurseforgeProjectItem, CurseforgeSearchMetadataItem,
            ModrinthCollectionMetadataItem, ModrinthProjectVersionsMetadataItem, ModrinthProjectsMetadataItem,
        },
        manager::MetaLoadError,
    },
};

/// How many projects Modrinth is asked for at once, so the address doesn't get too long.
const PROJECTS_PER_REQUEST: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Link {
    /// An id or a slug.
    Modrinth(Arc<str>),
    ModrinthCollection(Arc<str>),
    Curseforge(u32),
    CurseforgeSlug(CurseforgeClassId, Arc<str>),
}

/// The parts of the path that follows `host` in a line.
fn path_after<'a>(line: &'a str, host: &str) -> Option<impl Iterator<Item = &'a str>> {
    let path = &line[line.find(host)? + host.len()..];
    let end = path.find(|c: char| c.is_whitespace() || "?#\"'<>[](),".contains(c)).unwrap_or(path.len());
    Some(path[..end].split('/').filter(|part| !part.is_empty()))
}

fn parse_link(line: &str) -> Option<Link> {
    if let Some(mut path) = path_after(line, "modrinth.com/") {
        return match (path.next()?, path.next()?) {
            ("collection", id) => Some(Link::ModrinthCollection(id.into())),
            // `data` is in links to files.
            ("mod" | "plugin" | "datapack" | "resourcepack" | "shader" | "modpack" | "project" | "data", id) => {
                Some(Link::Modrinth(id.into()))
            },
            _ => None,
        };
    }
    if let Some(mut path) = path_after(line, "curseforge.com/") {
        let mut kind = path.next()?;
        if kind == "minecraft" {
            kind = path.next()?;
        }
        let project = path.next()?;
        if let Ok(id) = project.parse() {
            return Some(Link::Curseforge(id));
        }
        let class = match kind {
            "mc-mods" => CurseforgeClassId::Mod,
            "texture-packs" => CurseforgeClassId::Resourcepack,
            "shaders" => CurseforgeClassId::Shader,
            _ => return None,
        };
        return Some(Link::CurseforgeSlug(class, project.into()));
    }
    let is_slug = line.len() >= 3 && line.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    is_slug.then(|| Link::Modrinth(line.into()))
}

/// Whether this is the first line of a CSV file, with the names of the columns.
fn is_csv_header(line: &str) -> bool {
    line.contains(',')
        && !line.contains("://")
        && line.split(',').any(|column| {
            matches!(column.trim_matches(['"', ' ']).to_ascii_lowercase().as_str(), "name" | "link" | "url")
        })
}

/// The lines of the list without empty ones and headings.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    // Excel puts an invisible character at the start of a CSV file.
    text.trim_start_matches('\u{feff}')
        .lines()
        .enumerate()
        .filter(|(index, line)| *index > 0 || !is_csv_header(line))
        .map(|(_, line)| line.trim())
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.trim_start_matches(['-', '*', '•']).trim_start())
        .filter(|line| !line.is_empty())
}

fn found<T>(result: Result<T, MetaLoadError>) -> Result<Option<T>, MetaLoadError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(MetaLoadError::NonOK(400 | 404)) => Ok(None),
        Err(err) => Err(err),
    }
}

#[derive(Default)]
struct Installed {
    modrinth: FxHashSet<Arc<str>>,
    curseforge: FxHashSet<u32>,
}

struct Finder {
    backend: Arc<BackendState>,
    loader: Loader,
    minecraft_version: Ustr,
    installed: Installed,
}

pub async fn find(backend: Arc<BackendState>, id: InstanceID, text: &str) -> Result<FoundList, MetaLoadError> {
    let Some((loader, minecraft_version)) = backend.instance_state.write().instances.get_mut(id).map(|instance| {
        let config = instance.configuration.get();
        (config.loader, config.minecraft_version)
    }) else {
        return Ok(FoundList::default());
    };
    let mut installed = Installed::default();
    let folders = ContentFolder::iter().map(|folder| Instance::load_content(backend.clone(), id, folder));
    for summary in join_all(folders).await.iter().flatten().flat_map(|content| content.iter()) {
        match &summary.content_source {
            ContentSource::ModrinthProject { project_id } => _ = installed.modrinth.insert(project_id.clone()),
            ContentSource::CurseforgeProject { project_id } => _ = installed.curseforge.insert(*project_id),
            ContentSource::Manual | ContentSource::ModrinthUnknown => {},
        }
    }
    Finder {
        backend,
        loader,
        minecraft_version,
        installed,
    }
    .find(text)
    .await
}

impl Finder {
    async fn find(&self, text: &str) -> Result<FoundList, MetaLoadError> {
        // A collection becomes a line for each project in it.
        let links = try_join_all(lines(text).map(async |line| {
            Ok::<_, MetaLoadError>(match parse_link(line) {
                Some(Link::ModrinthCollection(id)) => {
                    match found(self.backend.meta.fetch(ModrinthCollectionMetadataItem(id)).await)? {
                        Some(collection) => {
                            collection.projects.iter().map(|id| (line, Some(Link::Modrinth(id.clone())))).collect()
                        },
                        None => vec![(line, None)],
                    }
                },
                link => vec![(line, link)],
            })
        }))
        .await?
        .concat();

        let projects = self
            .modrinth_projects(
                links
                    .iter()
                    .filter_map(|(_, link)| match link {
                        Some(Link::Modrinth(id)) => Some(id.clone()),
                        _ => None,
                    })
                    .collect(),
            )
            .await?;

        let content = try_join_all(links.iter().map(async |(line, link)| {
            Ok::<_, MetaLoadError>((
                *line,
                match link {
                    Some(Link::Modrinth(id)) => match projects.get(&*id.to_lowercase()) {
                        Some(project) => Some(self.modrinth(project).await?),
                        None => None,
                    },
                    Some(Link::Curseforge(id)) => self.curseforge(*id).await?,
                    Some(Link::CurseforgeSlug(class, slug)) => match self.curseforge_id(*class, slug).await? {
                        Some(id) => self.curseforge(id).await?,
                        None => None,
                    },
                    Some(Link::ModrinthCollection(_)) | None => None,
                },
            ))
        }))
        .await?;

        let mut list = FoundList::default();
        let mut seen = FxHashSet::default();
        for (line, content) in content {
            match content {
                Some((key, content)) => {
                    if seen.insert(key) {
                        list.content.push(content);
                    }
                },
                None => list.unknown.push(line.to_string()),
            }
        }
        Ok(list)
    }

    /// The projects by their lowercase id and slug.
    async fn modrinth_projects(
        &self,
        ids: Vec<Arc<str>>,
    ) -> Result<FxHashMap<String, ModrinthProjectResult>, MetaLoadError> {
        let requests = ids.chunks(PROJECTS_PER_REQUEST).map(async |ids| {
            self.backend
                .meta
                .fetch(ModrinthProjectsMetadataItem(&ModrinthProjectsRequest { ids: ids.into() }))
                .await
        });
        let mut projects = FxHashMap::default();
        for project in try_join_all(requests).await?.iter().flat_map(|response| response.0.iter()) {
            projects.insert(project.id.to_lowercase(), project.clone());
            if let Some(slug) = &project.slug {
                projects.insert(slug.to_lowercase(), project.clone());
            }
        }
        Ok(projects)
    }

    async fn modrinth(&self, project: &ModrinthProjectResult) -> Result<(String, ListedContent), MetaLoadError> {
        let state = if self.installed.modrinth.contains(&project.id) {
            ListedState::Installed
        } else {
            let loader = self.loader.as_modrinth_loader();
            // Resource packs and shaders work with every loader.
            let any_loader = loader == ModrinthLoader::Unknown
                || matches!(project.project_type, ModrinthProjectType::Resourcepack | ModrinthProjectType::Shader);
            let _permit = self.backend.content_install_semaphore.acquire().await;
            let versions = found(
                self.backend
                    .meta
                    .fetch(ModrinthProjectVersionsMetadataItem(ModrinthProjectVersionsRequest {
                        project_id: project.id.clone(),
                        game_versions: Some(Arc::new([self.minecraft_version.into()])),
                        loaders: (!any_loader).then(|| Arc::from([loader])),
                    }))
                    .await,
            )?;
            if versions.is_some_and(|versions| !versions.0.is_empty()) {
                ListedState::Available(ContentDownload::Modrinth {
                    project_id: project.id.clone(),
                    version_id: None,
                    install_dependencies: true,
                })
            } else {
                ListedState::NoVersion
            }
        };
        let name = project
            .title
            .clone()
            .or_else(|| project.slug.clone())
            .unwrap_or_else(|| project.id.clone());
        Ok((project.id.to_string(), ListedContent { name, state }))
    }

    async fn curseforge_id(&self, class: CurseforgeClassId, slug: &str) -> Result<Option<u32>, MetaLoadError> {
        let result = self
            .backend
            .meta
            .fetch(CurseforgeSearchMetadataItem(&CurseforgeSearchRequest {
                game_id: MINECRAFT_GAME_ID,
                class_id: class as u32,
                category_ids: None,
                game_version: None,
                search_filter: Some(slug.replace('-', " ").into()),
                mod_loader_types: None,
                // Popularity.
                sort_field: 2,
                index: 0,
                page_size: 50,
            }))
            .await?;
        Ok(result.data.iter().find(|hit| &*hit.slug == slug).map(|hit| hit.id))
    }

    async fn curseforge(&self, id: u32) -> Result<Option<(String, ListedContent)>, MetaLoadError> {
        let Some(project) = found(self.backend.meta.fetch(CurseforgeProjectItem { project_id: id }).await)? else {
            return Ok(None);
        };
        let state = if self.installed.curseforge.contains(&id) {
            ListedState::Installed
        } else {
            let any_loader = self.loader == Loader::Vanilla || project.class_id != Some(CurseforgeClassId::Mod as u32);
            let _permit = self.backend.content_install_semaphore.acquire().await;
            let files = found(
                self.backend
                    .meta
                    .fetch(CurseforgeGetModFilesMetadataItem(&CurseforgeGetModFilesRequest {
                        mod_id: id,
                        game_version: Some(self.minecraft_version),
                        mod_loader_type: (!any_loader).then(|| self.loader.as_curseforge_loader() as u32),
                        release_types: None,
                        page_size: Some(1),
                    }))
                    .await,
            )?;
            match files.as_ref().and_then(|files| files.data.first()) {
                // Trying to add it would fail, and nothing else in the list would be added either.
                Some(file) if file.download_url.is_none() => ListedState::Blocked,
                Some(_) => ListedState::Available(ContentDownload::Curseforge {
                    project_id: id,
                    install_dependencies: true,
                }),
                None => ListedState::NoVersion,
            }
        };
        Ok(Some((
            format!("curseforge {id}"),
            ListedContent {
                name: project.name.clone(),
                state,
            },
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_links_and_names() {
        let modrinth = |id: &str| Some(Link::Modrinth(id.into()));
        for (line, link) in [
            ("Sodium 0.6.13: https://modrinth.com/mod/AANobbMI", modrinth("AANobbMI")),
            ("[Sodium](https://modrinth.com/mod/sodium/version/mc1.21-0.6)", modrinth("sodium")),
            (
                "https://modrinth.com/shader/complementary-reimagined?version=1.21#download",
                modrinth("complementary-reimagined"),
            ),
            ("https://cdn.modrinth.com/data/AANobbMI/versions/x/sodium.jar", modrinth("AANobbMI")),
            ("sodium", modrinth("sodium")),
            (
                "https://modrinth.com/collection/EjPeBj4o/mods",
                Some(Link::ModrinthCollection("EjPeBj4o".into())),
            ),
            ("JEI https://www.curseforge.com/projects/238222 (off)", Some(Link::Curseforge(238222))),
            (
                "<li><a href=\"https://www.curseforge.com/minecraft/mc-mods/238222\">238222</a></li>",
                Some(Link::Curseforge(238222)),
            ),
            (
                "https://www.curseforge.com/minecraft/mc-mods/jei/files",
                Some(Link::CurseforgeSlug(CurseforgeClassId::Mod, "jei".into())),
            ),
            ("https://modrinth.com/user/someone", None),
            ("My own mod 1.0 (mine.jar)", None),
            ("https://example.com/sodium", None),
        ] {
            assert_eq!(parse_link(line), link, "{line}");
        }
    }

    #[test]
    fn skips_headings_and_bullets() {
        let text = "# Survival (Fabric 1.21.11)\n\n- sodium\n * lithium \r\niris\n-\n";
        assert_eq!(lines(text).collect::<Vec<_>>(), ["sodium", "lithium", "iris"]);
    }

    #[test]
    fn reads_csv() {
        let text = "\u{feff}name,version,file,on,link\r\n\"Mod, the \"\"best\"\"\",1.0,a.jar,yes,https://modrinth.com/mod/AANobbMI\r\nJEI,2.0,b.jar,no,https://www.curseforge.com/projects/238222\r\n";
        assert_eq!(
            lines(text).map(parse_link).collect::<Vec<_>>(),
            [Some(Link::Modrinth("AANobbMI".into())), Some(Link::Curseforge(238222))]
        );
        // From Prism Launcher, without the names of the columns, and with the link in between.
        assert_eq!(
            lines("Sodium,\"https://modrinth.com/mod/sodium\",0.6")
                .map(parse_link)
                .collect::<Vec<_>>(),
            [Some(Link::Modrinth("sodium".into()))]
        );
    }
}
