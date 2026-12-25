//! Reads packs made with packwiz, and turns them into the `.mrpack` that the rest of Pandora knows.
//!
//! Such a pack is a folder: `pack.toml` names the index, the index names every file with its hash,
//! and a `.pw.toml` file stands for a mod that is downloaded from somewhere else. The hash in
//! `pack.toml` changes with every change in the pack.

use std::{io::Write, path::PathBuf, sync::Arc};

use bridge::{
    modal_action::{ModalAction, ProgressTrackerFinishType},
    safe_path::SafePath,
};
use futures::stream::{self, StreamExt, TryStreamExt};
use indexmap::IndexMap;
use md5::Md5;
use reqwest::{Client, Url};
use rustc_hash::FxHashMap;
use schema::{
    curseforge::{CurseforgeFile, CurseforgeGetFilesRequest, CurseforgeHashAlgo},
    modification::ModrinthModpackFileDownload,
    modrinth::ModrinthHashes,
    mrpack::ModrinthIndexJson,
};
use serde::{Deserialize, de::DeserializeOwned};
use sha1::{Digest, Sha1};
use sha2::{Sha256, Sha512};
use zip::{ZipWriter, write::SimpleFileOptions};

use crate::{
    BackendState,
    metadata::items::{CurseforgeGetFilesMetadataItem, ModrinthVersionMetadataItem},
    shared_pack::{Fetched, TIMEOUT},
};

/// How many files are downloaded at once.
const AT_ONCE: usize = 8;

/// Where the files of a pack are.
#[derive(Debug, Clone)]
pub enum PackwizRoot {
    /// The link to `pack.toml`.
    Link(Url),
    Folder(PathBuf),
}

#[derive(Debug, Deserialize)]
struct PackToml {
    name: Option<Arc<str>>,
    version: Option<Arc<str>>,
    index: IndexLink,
    versions: FxHashMap<String, Arc<str>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct IndexLink {
    file: String,
    #[serde(default)]
    hash_format: String,
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Index {
    #[serde(default)]
    hash_format: String,
    #[serde(default)]
    files: Vec<IndexFile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct IndexFile {
    file: String,
    #[serde(default)]
    hash: String,
    hash_format: Option<String>,
    /// Another name for the file in the instance.
    alias: Option<String>,
    #[serde(default)]
    metafile: bool,
}

/// A `.pw.toml` file.
#[derive(Debug, Deserialize)]
struct Metafile {
    name: Option<String>,
    filename: String,
    #[serde(default)]
    side: Side,
    download: Download,
    #[serde(default)]
    update: Update,
    #[serde(default)]
    option: Choice,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Side {
    #[default]
    #[serde(alias = "")]
    Both,
    Client,
    Server,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Download {
    /// Missing for files on CurseForge, which only gives out links to those that ask it.
    url: Option<String>,
    #[serde(default)]
    hash_format: String,
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Default, Deserialize)]
struct Update {
    modrinth: Option<ModrinthUpdate>,
    curseforge: Option<CurseforgeUpdate>,
}

#[derive(Debug, Deserialize)]
struct ModrinthUpdate {
    version: Arc<str>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct CurseforgeUpdate {
    file_id: u32,
}

#[derive(Debug, Default, Deserialize)]
struct Choice {
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    default: bool,
}

impl Metafile {
    /// Where the file goes: next to the metafile. Optional files that aren't chosen by default are
    /// there too, turned off.
    fn target(&self, metafile: &SafePath) -> Result<SafePath, String> {
        let is_name = SafePath::new(&self.filename).is_some_and(|path| path.file_name() == Some(&*self.filename));
        let path = is_name
            .then(|| metafile.with_file_name(&self.filename))
            .flatten()
            .ok_or_else(|| format!("The pack has a file with a name that isn't allowed: {}", self.filename))?;
        Ok(if self.option.optional && !self.option.default {
            path.with_added_extension("disabled")
        } else {
            path
        })
    }
}

/// What ends up in the `.mrpack`.
enum PackFile {
    Download(ModrinthModpackFileDownload),
    Contents(SafePath, Vec<u8>),
}

fn parse<T: DeserializeOwned>(name: &str, bytes: &[u8]) -> Result<T, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| format!("{name} isn't text"))?;
    toml::from_str(text).map_err(|err| {
        format!(
            "{name} can't be read. A link has to lead to the file itself, not to a page that shows it. {}",
            err.message()
        )
    })
}

/// An empty hash is what packwiz writes if it's told not to keep hashes.
fn check(name: &str, bytes: &[u8], format: &str, hash: &str) -> Result<(), String> {
    if hash.is_empty() {
        return Ok(());
    }
    let actual = match format {
        "sha256" => hex::encode(Sha256::digest(bytes)),
        "sha512" => hex::encode(Sha512::digest(bytes)),
        "sha1" => hex::encode(Sha1::digest(bytes)),
        "md5" => hex::encode(Md5::digest(bytes)),
        "murmur2" => crate::fs::curseforge_hash(bytes).to_string(),
        _ => return Err(format!("{name} has an unknown kind of hash: {format}")),
    };
    if actual.eq_ignore_ascii_case(hash) {
        Ok(())
    } else {
        Err(format!("{name} isn't the file that the pack means, because its hash is different"))
    }
}

fn safe_path(path: &str) -> Result<SafePath, String> {
    SafePath::new(path).ok_or_else(|| format!("The pack has a path that isn't allowed: {path}"))
}

async fn download(client: &Client, url: Url) -> Result<Vec<u8>, String> {
    let name = url.path_segments().and_then(|mut path| path.next_back()).unwrap_or_default().to_string();
    let no_answer = |_| format!("The server doesn't answer when asked for {name}");
    let mut response = tokio::time::timeout(TIMEOUT, client.get(url).send())
        .await
        .map_err(no_answer)?
        .map_err(|_| format!("{name} can't be downloaded"))?;
    if !response.status().is_success() {
        return Err(format!("The server answered {} when asked for {name}", response.status()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = tokio::time::timeout(TIMEOUT, response.chunk())
        .await
        .map_err(no_answer)?
        .map_err(|err| err.without_url().to_string())?
    {
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

struct Reader<'a> {
    backend: &'a BackendState,
    root: PackwizRoot,
    /// For the pack itself.
    client: Client,
}

impl Reader<'_> {
    /// Reads a file of the pack. `path` is seen from the folder that `pack.toml` is in.
    async fn read(&self, path: &SafePath) -> Result<Vec<u8>, String> {
        match &self.root {
            PackwizRoot::Folder(folder) => tokio::fs::read(path.to_path(folder))
                .await
                .map_err(|err| format!("{} can't be read: {err}", path.as_str())),
            PackwizRoot::Link(url) => download(&self.client, link_to(url, path)).await,
        }
    }

    /// Reads the files in the index, and looks up the ones that are somewhere else.
    async fn files(
        &self,
        folder: Option<&SafePath>,
        index: Index,
        modal_action: &ModalAction,
    ) -> Result<Vec<PackFile>, String> {
        let tracker = modal_action.push_tracker("Reading the pack".into());
        tracker.set_total(index.files.len());
        let format = index.hash_format.as_str();
        let entries: Vec<_> = stream::iter(index.files.into_iter().map(|entry| {
            let tracker = &tracker;
            async move {
                let path = safe_path(&entry.file)?;
                let bytes = self.read(&folder.map_or(path.clone(), |folder| folder.join(&path))).await?;
                check(&entry.file, &bytes, entry.hash_format.as_deref().unwrap_or(format), &entry.hash)?;
                tracker.add_count(1);
                Ok::<_, String>((entry, path, bytes))
            }
        }))
        .buffered(AT_ONCE)
        .try_collect()
        .await?;
        tracker.set_finished(ProgressTrackerFinishType::Normal);

        let mut files = Vec::new();
        let mut elsewhere = Vec::new();
        for (entry, path, bytes) in entries {
            if entry.metafile {
                let metafile: Metafile = parse(&entry.file, &bytes)?;
                if metafile.side != Side::Server {
                    elsewhere.push((metafile.target(&path)?, metafile));
                }
            } else {
                files.push(PackFile::Contents(entry.alias.as_deref().map_or(Ok(path), safe_path)?, bytes));
            }
        }

        let curseforge = self.curseforge_files(&elsewhere).await?;
        let tracker = modal_action.push_tracker("Looking up the mods".into());
        tracker.set_total(elsewhere.len());
        let found: Vec<_> = stream::iter(elsewhere.into_iter().map(|(target, metafile)| {
            let (tracker, curseforge) = (&tracker, &curseforge);
            async move {
                let file = self.find(&target, &metafile, curseforge).await?;
                tracker.add_count(1);
                Ok::<_, String>(file.ok_or_else(|| metafile.name.unwrap_or(metafile.filename)))
            }
        }))
        .buffered(AT_ONCE)
        .try_collect()
        .await?;
        tracker.set_finished(ProgressTrackerFinishType::Normal);

        let mut blocked = Vec::new();
        for file in found {
            match file {
                Ok(file) => files.push(file),
                Err(name) => blocked.push(name),
            }
        }
        if !blocked.is_empty() {
            self.backend.send.send_warning(format!(
                "The pack also has {}, which can only be downloaded on CurseForge's website. Add it to the instance yourself.", blocked.join(", ")
            ));
        }
        Ok(files)
    }

    async fn curseforge_files(
        &self,
        metafiles: &[(SafePath, Metafile)],
    ) -> Result<FxHashMap<u32, CurseforgeFile>, String> {
        let file_ids: Vec<_> = metafiles
            .iter()
            .filter(|(_, metafile)| metafile.download.url.is_none())
            .filter_map(|(_, metafile)| Some(metafile.update.curseforge.as_ref()?.file_id))
            .collect();
        if file_ids.is_empty() {
            return Ok(FxHashMap::default());
        }
        let files = self
            .backend
            .meta
            .fetch(CurseforgeGetFilesMetadataItem(&CurseforgeGetFilesRequest { file_ids }))
            .await
            .map_err(|err| format!("CurseForge can't be asked for the mods: {err}"))?;
        Ok(files.data.iter().map(|file| (file.id, file.clone())).collect())
    }

    /// `None` if the author doesn't allow downloading the file outside of CurseForge's website.
    async fn find(
        &self,
        target: &SafePath,
        metafile: &Metafile,
        curseforge: &FxHashMap<u32, CurseforgeFile>,
    ) -> Result<Option<PackFile>, String> {
        let file = |url: &Arc<str>, sha1: &Arc<str>, size: usize| {
            PackFile::Download(ModrinthModpackFileDownload {
                path: target.as_str().into(),
                hashes: ModrinthHashes {
                    sha1: sha1.clone(),
                    sha512: None,
                },
                env: None,
                downloads: [url.clone()].into(),
                file_size: size,
            })
        };
        let name = &metafile.filename;
        let Some(url) = &metafile.download.url else {
            let id = metafile
                .update
                .curseforge
                .as_ref()
                .ok_or_else(|| format!("The pack doesn't say where {name} is"))?
                .file_id;
            let found = curseforge.get(&id).ok_or_else(|| format!("{name} isn't on CurseForge anymore"))?;
            let sha1 = found
                .hashes
                .iter()
                .find(|hash| hash.algo == CurseforgeHashAlgo::Sha1)
                .map(|hash| &hash.value);
            return Ok(found
                .download_url
                .as_ref()
                .zip(sha1)
                .map(|(url, sha1)| file(url, sha1, found.file_length as usize)));
        };

        // Modrinth knows the hash that Pandora keeps downloads under, so what's there isn't downloaded again.
        let Download { hash_format, hash, .. } = &metafile.download;
        if let Some(modrinth) = &metafile.update.modrinth
            && let Ok(version) = self.backend.meta.fetch(ModrinthVersionMetadataItem(modrinth.version.clone())).await
            && let Some(found) = version.files.iter().find(|file| match hash_format.as_str() {
                "sha1" => file.hashes.sha1.eq_ignore_ascii_case(hash),
                "sha512" => file.hashes.sha512.as_ref().is_some_and(|sha512| sha512.eq_ignore_ascii_case(hash)),
                _ => false,
            })
        {
            return Ok(Some(file(&found.url, &found.hashes.sha1, found.size)));
        }

        let url = Url::parse(url).map_err(|_| format!("The link to {name} isn't right"))?;
        // Mods are programs, so nobody on the way may change them. Only a pack on this computer may
        // use links without https, to files on this computer.
        let is_local = |url: &Url| matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
        let client = match &self.root {
            PackwizRoot::Link(root) if is_local(root) && is_local(&url) => &self.client,
            _ => &self.backend.http_client_provider.https_only(),
        };
        let bytes = download(client, url).await?;
        check(name, &bytes, hash_format, hash)?;
        Ok(Some(PackFile::Contents(target.clone(), bytes)))
    }
}

/// The link to a file next to `pack.toml`, or in a folder there.
fn link_to(pack: &Url, path: &SafePath) -> Url {
    let mut url = pack.clone();
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.pop().extend(path.as_str().split('/'));
    }
    url
}

/// The pack as the index of a `.mrpack`, without files.
fn mrpack_index(pack: &PackToml) -> Result<ModrinthIndexJson, String> {
    let mut dependencies = IndexMap::new();
    let minecraft = pack
        .versions
        .get("minecraft")
        .ok_or("The pack doesn't say which Minecraft version it's for")?;
    dependencies.insert("minecraft".into(), minecraft.clone());
    for (loader, version) in &pack.versions {
        match loader.as_str() {
            "fabric" => _ = dependencies.insert("fabric-loader".into(), version.clone()),
            "forge" | "neoforge" => _ = dependencies.insert(loader.as_str().into(), version.clone()),
            "quilt" | "liteloader" => return Err(format!("The pack is for {loader}, which Pandora doesn't have")),
            _ => {},
        }
    }
    Ok(ModrinthIndexJson {
        format_version: 1,
        game: "minecraft".into(),
        version_id: pack.version.clone().unwrap_or_default(),
        name: pack
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Shared pack".into()),
        summary: None,
        files: [].into(),
        dependencies,
        authors: None,
        author: None,
    })
}

fn write_mrpack(path: PathBuf, mut index: ModrinthIndexJson, files: Vec<PackFile>) -> Result<(), String> {
    let mut zip = ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(path).map_err(|err| err.to_string())?));
    let mut downloads = Vec::new();
    let mut write = |name: String, bytes: &[u8]| {
        zip.start_file(name, SimpleFileOptions::default()).map_err(|err| err.to_string())?;
        zip.write_all(bytes).map_err(|err| err.to_string())
    };
    for file in files {
        match file {
            PackFile::Download(download) => downloads.push(download),
            PackFile::Contents(path, bytes) => write(format!("overrides/{}", path.as_str()), &bytes)?,
        }
    }
    index.files = downloads.into();
    write("modrinth.index.json".into(), &serde_json::to_vec(&index).map_err(|err| err.to_string())?)?;
    zip.finish().map_err(|err| err.to_string())?.flush().map_err(|err| err.to_string())
}

/// Writes the pack to `fetched`, or gives `None` if it's still the `known` one.
pub async fn fetch(
    backend: &BackendState,
    root: PackwizRoot,
    mut fetched: Fetched,
    known: Option<&str>,
    modal_action: &ModalAction,
) -> Result<Option<Fetched>, String> {
    let clients = &backend.http_client_provider;
    let client = match &root {
        // Only this computer is allowed without https.
        PackwizRoot::Link(url) if url.scheme() == "http" => clients.redirecting(),
        _ => clients.https_only(),
    };
    let reader = Reader { backend, root, client };
    let bytes = reader.read(&safe_path("pack.toml")?).await?;
    fetched.sha1 = hex::encode(Sha1::digest(&bytes));
    if known == Some(&fetched.sha1) {
        return Ok(None);
    }
    let pack: PackToml = parse("pack.toml", &bytes)?;
    let mrpack = mrpack_index(&pack)?;

    let index_path = safe_path(&pack.index.file)?;
    let bytes = reader.read(&index_path).await?;
    check(&pack.index.file, &bytes, &pack.index.hash_format, &pack.index.hash)?;
    let index: Index = parse(&pack.index.file, &bytes)?;
    let folder = index_path.as_str().rsplit_once('/').and_then(|(folder, _)| SafePath::new(folder));
    let files = reader.files(folder.as_ref(), index, modal_action).await?;

    let path = fetched.path.clone();
    tokio::task::spawn_blocking(move || write_mrpack(path, mrpack, files))
        .await
        .map_err(|err| err.to_string())??;
    Ok(Some(fetched))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        for (format, hash) in [
            ("sha256", "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            ("sha1", "A9993E364706816ABA3E25717850C26C9CD0D89D"),
            ("md5", "900150983cd24fb0d6963f7d28e17f72"),
        ] {
            assert!(check("a", b"abc", format, hash).is_ok(), "{format}");
            assert!(check("a", b"abcd", format, hash).is_err(), "{format}");
        }
        assert!(check("a", b"a b\r\nc", "murmur2", "1621425345").is_ok());
        assert!(check("a", b"abc", "", "").is_ok());
        assert!(check("a", b"abc", "crc32", "1").is_err());
    }

    #[test]
    fn links_stay_next_to_the_pack() {
        let pack = Url::parse("https://example.com/a%20b/pack.toml?token=1").unwrap();
        let link = |path: &str| link_to(&pack, &SafePath::new(path).unwrap()).to_string();
        assert_eq!(link("mods/sodium.pw.toml"), "https://example.com/a%20b/mods/sodium.pw.toml?token=1");
        assert_eq!(link("config/what #1.json"), "https://example.com/a%20b/config/what%20%231.json?token=1");
    }

    #[test]
    fn metafiles() {
        let metafile = |text: &str| parse::<Metafile>("x", text.as_bytes()).unwrap();
        let sodium = metafile(
            r#"
name = "Sodium"
filename = "sodium.jar"
side = "client"
[download]
url = "https://cdn.modrinth.com/data/AANobbMI/versions/x/sodium.jar"
hash-format = "sha512"
hash = "12"
[update]
[update.modrinth]
mod-id = "AANobbMI"
version = "x"
"#,
        );
        let path = SafePath::new("mods/sodium.pw.toml").unwrap();
        assert_eq!(sodium.target(&path).unwrap().as_str(), "mods/sodium.jar");
        assert_eq!(&*sodium.update.modrinth.as_ref().unwrap().version, "x");

        let jei = |option: &str| {
            metafile(&format!(
                "filename = \"jei.jar\"\nside = \"\"\n[download]\nmode = \"metadata:curseforge\"\nhash-format = \"sha1\"\nhash = \"1\"\n[update.curseforge]\nfile-id = 5\nproject-id = 238222\n{option}"
            ))
        };
        assert_eq!(jei("").update.curseforge.as_ref().unwrap().file_id, 5);
        assert_eq!(jei("").side, Side::Both);
        assert_eq!(jei("[option]\noptional = true").target(&path).unwrap().as_str(), "mods/jei.jar.disabled");
        assert_eq!(
            jei("[option]\noptional = true\ndefault = true").target(&path).unwrap().as_str(),
            "mods/jei.jar"
        );
        for wrong in ["../evil.jar", "a/b.jar", ""] {
            assert!(
                Metafile {
                    filename: wrong.into(),
                    ..jei("")
                }
                .target(&path)
                .is_err(),
                "{wrong}"
            );
        }
    }

    #[test]
    fn versions() {
        let index = |versions: &str| {
            mrpack_index(
                &parse(
                    "x",
                    format!("name = \"A\"\n[index]\nfile = \"index.toml\"\n[versions]\n{versions}").as_bytes(),
                )
                .unwrap(),
            )
        };
        let fabric = index("minecraft = \"1.21.1\"\nfabric = \"0.16.0\"").unwrap();
        assert_eq!(&*fabric.dependencies["fabric-loader"], "0.16.0");
        assert_eq!(
            &*index("minecraft = \"1.21.1\"\nneoforge = \"21.1.1\"").unwrap().dependencies["neoforge"],
            "21.1.1"
        );
        assert!(index("minecraft = \"1.21.1\"\nquilt = \"0.1\"").is_err());
        assert!(index("fabric = \"0.16.0\"").is_err());
    }
}
