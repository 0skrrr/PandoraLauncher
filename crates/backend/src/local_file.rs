//! Finds out whether a file from this computer is a new version of a mod, resource pack or
//! shader that the instance already has.

use std::sync::Arc;

use bridge::{
    install::{ContentDownload, ContentInstall, ContentInstallFile, ContentInstallPath, InstallTarget},
    instance::{ContentFolder, ContentSummary, InstanceContentSummary},
    local_file::OldVersion,
    message::MessageToFrontend,
    safe_path::SafePath,
};
use schema::content::{ContentInstallReason, ContentSource};

use crate::{BackendState, instance::Instance};

/// Mod loaders in file names, which can differ between versions.
const LOADERS: [&str; 4] = ["fabric", "forge", "neoforge", "quilt"];

pub fn normalise(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The words of a file name before the version: `Better-Leaves-fabric-1.2.jar` gives `better` and `leaves`.
pub fn words_in_filename(filename: &str) -> Vec<String> {
    let filename = filename.trim_end_matches(".disabled");
    let stem = filename.rsplit_once('.').map_or(filename, |(stem, _)| stem);
    let is_version = |part: &str| {
        part.trim_start_matches("mc")
            .trim_start_matches('v')
            .starts_with(|c: char| c.is_ascii_digit())
    };
    stem.split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .take_while(|part| !is_version(&part.to_lowercase()))
        .filter(|part| !LOADERS.contains(&&*part.to_lowercase()))
        .flat_map(split_capitals)
        .collect()
}

/// `BetterLeaves` gives `better` and `leaves`.
fn split_capitals(text: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut after_lowercase = false;
    for c in text.chars() {
        if after_lowercase && c.is_uppercase() {
            words.push(String::new());
        }
        after_lowercase = c.is_lowercase();
        words.last_mut().unwrap().extend(c.to_lowercase());
    }
    words
}

/// The part of a file name before the version: `sodium-fabric-0.6.13+mc1.21.jar` gives `sodium`.
fn name_in_filename(filename: &str) -> Option<String> {
    let name = words_in_filename(filename).concat();
    // Very short names match too easily.
    (name.chars().count() >= 3).then_some(name)
}

/// How sure it is that a new file is another version of an installed one. Higher is better.
fn similarity(new: &ContentSummary, new_filename: &str, installed: &ContentSummary, installed_filename: &str) -> u8 {
    if new.hash == installed.hash {
        return 0;
    }
    if let (Some(new_id), Some(id)) = (&new.id, &installed.id)
        && new_id == id
    {
        return 3;
    }
    let same_name = new.name.as_deref().zip(installed.name.as_deref()).is_some_and(|(new_name, name)| {
        let name = normalise(name);
        !name.is_empty() && normalise(new_name) == name
    });
    if same_name {
        return 2;
    }
    let name = name_in_filename(new_filename);
    (name.is_some() && name == name_in_filename(installed_filename)) as u8
}

fn find_old_version<'a>(
    new: &ContentSummary,
    new_filename: &str,
    installed: &'a [InstanceContentSummary],
) -> Option<&'a InstanceContentSummary> {
    installed
        .iter()
        .map(|old| (similarity(new, new_filename, &old.content_summary, &old.filename), old))
        .filter(|(similarity, _)| *similarity > 0)
        // The one that is on, if there are more versions already.
        .max_by_key(|(similarity, old)| (*similarity, old.enabled))
        .map(|(_, old)| old)
}

fn replace(old: &InstanceContentSummary, file: &ContentInstallFile, filename: &str) -> Option<ContentInstallFile> {
    let mut path = old.relative_path.with_file_name(filename)?;
    if !old.enabled {
        path = path.with_added_extension("disabled");
    }
    Some(ContentInstallFile {
        replace_old: Some(old.instance_path()),
        path: ContentInstallPath::InContentFolder {
            folder: Some(old.content_folder),
            path: Some(path),
        },
        download: file.download.clone(),
        content_source: match &old.content_source {
            source @ (ContentSource::ModrinthProject { .. } | ContentSource::ModrinthUnknown) => source.clone(),
            // CurseForge isn't asked whether it knows the file, so it would offer its own latest
            // version as an update, even if that is older.
            ContentSource::CurseforgeProject { .. } | ContentSource::Manual => ContentSource::Manual,
        },
        reason: ContentInstallReason::Update,
    })
}

/// The new file under a name that no installed file has, whether that is on or off.
fn add_next_to(
    installed: &[InstanceContentSummary],
    file: &ContentInstallFile,
    folder: ContentFolder,
    path: &SafePath,
) -> Option<ContentInstallFile> {
    let taken: Vec<String> = installed
        .iter()
        .map(|old| old.filename.trim_end_matches(".disabled").to_lowercase())
        .collect();
    let path = path.with_file_name(&free_name(path.file_name()?, &taken))?;
    Some(ContentInstallFile {
        path: ContentInstallPath::InContentFolder {
            folder: Some(folder),
            path: Some(path),
        },
        ..file.clone()
    })
}

/// `filename`, or `name (1).jar` and so on if it's taken. `taken` is in lowercase.
fn free_name(filename: &str, taken: &[String]) -> String {
    let (stem, extension) = filename.rsplit_once('.').unwrap_or((filename, ""));
    let numbered = (1..).map(|number| format!("{stem} ({number}).{extension}"));
    std::iter::once(filename.to_string())
        .chain(numbered)
        .find(|name| !taken.contains(&name.to_lowercase()))
        .unwrap()
}

/// Tells the frontend, for each file in `content`, which old version it could replace.
pub async fn find_old_versions(backend: Arc<BackendState>, content: ContentInstall) {
    let mut old_versions = Vec::with_capacity(content.files.len());
    for file in content.files.iter() {
        let old_version = async {
            let InstallTarget::Instance(id) = content.target else {
                return None;
            };
            let ContentInstallPath::InContentFolder {
                folder: Some(folder),
                path: Some(path),
            } = &file.path
            else {
                return None;
            };
            let ContentDownload::File { path: local_path } = &file.download else {
                return None;
            };

            let installed = Instance::load_content(backend.clone(), id, *folder).await?;
            let (metadata, local_path) = (backend.mod_metadata_manager.clone(), local_path.clone());
            let new = tokio::task::spawn_blocking(move || metadata.get_path(&local_path)).await.ok()?;

            let filename = path.file_name()?;
            let old = find_old_version(&new, filename, &installed)?;
            Some(OldVersion {
                name: old.content_summary.name.clone().unwrap_or_else(|| old.filename.clone()),
                version: old.content_summary.version_str.clone(),
                filename: old.filename.clone(),
                replacement: replace(old, file, filename)?,
                addition: add_next_to(&installed, file, *folder, path)?,
            })
        }
        .await;
        old_versions.push(old_version);
    }
    backend.send.send(MessageToFrontend::OldVersionsFound { content, old_versions });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(id: Option<&str>, name: Option<&str>, hash: u8) -> ContentSummary {
        ContentSummary {
            id: id.map(Into::into),
            name: name.map(Into::into),
            hash: [hash; 20],
            ..(*bridge::instance::UNKNOWN_CONTENT_SUMMARY.clone()).clone()
        }
    }

    #[test]
    fn reads_names_from_file_names() {
        for (filename, name) in [
            ("sodium-fabric-0.6.13+mc1.21.jar", Some("sodium")),
            ("sodium-0.5.0.jar.disabled", Some("sodium")),
            ("Xaeros_Minimap_25.1.0_Fabric_1.21.jar", Some("xaerosminimap")),
            ("ComplementaryReimagined_r5.3.zip", Some("complementaryreimaginedr5")),
            ("Faithful 32x - 1.21.zip", Some("faithful")),
            ("mc1.21-v3.jar", None),
            ("ae-2.jar", None),
            ("lithium.jar", Some("lithium")),
        ] {
            assert_eq!(name_in_filename(filename).as_deref(), name, "{filename}");
        }
    }

    #[test]
    fn splits_file_names_into_words() {
        for (filename, words) in [
            ("ComplementaryReimagined_r5.3.zip", "complementary reimagined r5"),
            ("Better-Leaves-fabric-1.2.jar.disabled", "better leaves"),
            ("BetterLeaves-NeoForge-MC1.21.jar", "better leaves"),
            ("lithium.jar", "lithium"),
        ] {
            assert_eq!(words_in_filename(filename).join(" "), words, "{filename}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let taken = ["sodium.jar".to_string(), "sodium (1).jar".to_string()];
        assert_eq!(free_name("Sodium.jar", &taken), "Sodium (2).jar");
        assert_eq!(free_name("sodium-0.6.jar", &taken), "sodium-0.6.jar");
    }

    #[test]
    fn compares_id_then_name_then_file_name() {
        let sodium = summary(Some("sodium"), Some("Sodium"), 1);
        let similar = |new: &ContentSummary, filename: &str| similarity(new, filename, &sodium, "sodium-0.5.0.jar");
        assert_eq!(similar(&summary(Some("sodium"), Some("Renamed"), 2), "x.jar"), 3);
        assert_eq!(similar(&summary(Some("sodium2"), Some("SODIUM!"), 2), "x.jar"), 2);
        assert_eq!(similar(&summary(None, None, 2), "sodium-fabric-0.6.jar"), 1);
        assert_eq!(
            similar(&summary(Some("sodium-extra"), Some("Sodium Extra"), 2), "sodium-extra-0.6.jar"),
            0
        );
        assert_eq!(similar(&summary(None, None, 2), "1.jar"), 0);
        // The very same file isn't a new version.
        assert_eq!(similar(&sodium, "sodium-0.5.0.jar"), 0);
    }
}
