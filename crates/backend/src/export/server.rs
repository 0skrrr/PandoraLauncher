//! The mods that a server needs and their settings, to unzip into the folder of the server.

use std::{
    collections::BTreeSet,
    io::{Read, Seek},
};

use bridge::instance::ContentFolder;
use zip::ZipArchive;

use super::*;
use crate::instance::Instance;

/// What a server uses. The rest of `.minecraft` belongs to the player.
const FOLDERS: &[&str] = &["mods", "config", "defaultconfigs", "kubejs"];

pub(super) async fn export_server_pack(
    backend: &Arc<BackendState>,
    id: InstanceID,
    instance: &ExportInstanceData,
    options: &ExportOptions,
    output: &Path,
    modal_action: &ModalAction,
) -> Result<(), ExportError> {
    let content = Instance::load_content(backend.clone(), id, ContentFolder::Mods).await.unwrap_or_default();
    crate::shared_pack::no_modpacks(content.iter().filter(|summary| summary.enabled))?;

    let options = ExportOptions {
        include_mods: true,
        include_configs: true,
        include_resourcepacks: false,
        include_shaders: false,
        include_logs: false,
        include_cache: false,
        include_synced: true,
        only_folders: Some(FOLDERS),
        ..options.clone()
    };
    let collect_tracker = modal_action.push_tracker("Collecting files...".into());
    let dot_minecraft = &instance.dot_minecraft_path;
    let mut files = collect_files(
        dot_minecraft,
        dot_minecraft,
        &options,
        &instance.sync_targets,
        &backend.directories.synced_dir,
        modal_action,
    )?;
    files.retain(|file| file.enabled);
    collect_tracker.set_finished(ProgressTrackerFinishType::Normal);

    let mods: Vec<ExportFile> = files.iter().filter(|file| is_mod_file(&file.rel)).cloned().collect();
    let mut left_out: BTreeSet<SafePath> = mods
        .iter()
        .filter(|file| File::open(&file.abs).is_ok_and(is_client_only))
        .map(|file| file.rel.clone())
        .collect();
    let side_tracker = modal_action.push_tracker("Finding out which mods a server needs".into());
    let resolved = resolve_modrinth_files(backend, instance, &options, &mods, modal_action, &side_tracker).await;
    side_tracker.set_finished(ProgressTrackerFinishType::from_err(resolved.is_err()));
    match resolved {
        Ok(resolved) => left_out.extend(
            resolved
                .into_iter()
                .filter(|file| file.env.is_some_and(|env| env.server == ModrinthSideRequirement::Unsupported))
                .map(|file| file.source),
        ),
        Err(ExportError::Cancelled) => return Err(ExportError::Cancelled),
        // The mods themselves often say it too.
        Err(ExportError::Other(err)) => backend.send.send_warning(format!(
            "The server pack may have mods in it that a server can't run, because Modrinth can't be reached. {err}"
        )),
    }

    let loader_version = instance.determine_loader_version(backend).await;
    let readme = readme(&instance.configuration, loader_version, &left_out);
    let write_tracker = modal_action.push_tracker("Writing zip".into());
    write_tracker.set_total(files.len());
    let exclude = left_out.iter().cloned().collect();
    write_zip(
        output,
        &files,
        &[("README.txt".to_string(), readme.into_bytes())],
        &exclude,
        None,
        modal_action,
        &write_tracker,
    )?;
    write_tracker.set_finished(ProgressTrackerFinishType::Normal);

    let message = format!(
        "Mods in the server pack: {}. Left out, because only the game uses them: {}.",
        mods.len() - left_out.len(),
        left_out.len()
    );
    backend.send.send_success(message);
    Ok(())
}

fn readme(
    configuration: &InstanceConfiguration,
    loader_version: Option<Ustr>,
    left_out: &BTreeSet<SafePath>,
) -> String {
    let server = match configuration.loader {
        Loader::Vanilla => String::new(),
        loader => format!(" with {} {}", loader.pretty_name(), loader_version.as_deref().unwrap_or_default()),
    };
    let mut readme = format!(
        "Unzip this into the folder of a Minecraft {} server{}.\n",
        configuration.minecraft_version,
        server.trim_end()
    );
    if !left_out.is_empty() {
        readme += "\nThese mods aren't in it, because only the game uses them:\n";
        readme.extend(left_out.iter().filter_map(|path| path.file_name()).map(|name| format!("- {name}\n")));
    }
    readme
}

/// Whether the mod says that it does nothing on a server.
fn is_client_only(jar: impl Read + Seek) -> bool {
    let Ok(mut jar) = ZipArchive::new(jar) else {
        return false;
    };
    let mut read = |name: &str| {
        let mut bytes = Vec::new();
        jar.by_name(name).ok()?.read_to_end(&mut bytes).ok()?;
        Some(bytes)
    };
    let json = crate::mod_search::parse_fabric_json;
    if let Some(fabric) = read("fabric.mod.json").and_then(json) {
        return fabric["environment"] == "client";
    }
    if let Some(quilt) = read("quilt.mod.json").and_then(json) {
        return quilt["minecraft"]["environment"] == "client";
    }
    let forge = read("META-INF/neoforge.mods.toml").or_else(|| read("META-INF/mods.toml"));
    forge
        .and_then(|text| toml::from_slice::<toml::Table>(&text).ok())
        .is_some_and(|forge| forge.get("clientSideOnly").and_then(toml::Value::as_bool) == Some(true))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn jar(name: &str, text: &str) -> Cursor<Vec<u8>> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
        zip.finish().unwrap()
    }

    #[test]
    fn mods_say_that_they_are_for_the_client() {
        assert!(is_client_only(jar("fabric.mod.json", r#"{"id": "a", "environment": "client"}"#)));
        assert!(is_client_only(jar(
            "fabric.mod.json",
            "{\"id\": \"a\", \"description\": \"two\nlines\", \"environment\": \"client\"}"
        )));
        assert!(is_client_only(jar("quilt.mod.json", r#"{"minecraft": {"environment": "client"}}"#)));
        assert!(is_client_only(jar(
            "META-INF/mods.toml",
            "modLoader=\"javafml\"\nclientSideOnly=true\n[[mods]]\nmodId=\"a\""
        )));
        for (name, text) in [
            ("fabric.mod.json", r#"{"id": "a", "environment": "*"}"#),
            ("fabric.mod.json", r#"{"id": "a", "environment": "server"}"#),
            ("fabric.mod.json", r#"{"id": "a"}"#),
            ("fabric.mod.json", "broken"),
            ("META-INF/neoforge.mods.toml", "[[mods]]\nmodId=\"a\""),
            ("other.txt", ""),
        ] {
            assert!(!is_client_only(jar(name, text)), "{name}: {text}");
        }
        assert!(!is_client_only(Cursor::new(b"not a zip")));
    }

    #[test]
    fn readme_lists_what_is_left_out() {
        let configuration = InstanceConfiguration::new("1.21.4".into(), Loader::Fabric);
        assert_eq!(
            readme(&configuration, Some("0.17.2".into()), &BTreeSet::new()),
            "Unzip this into the folder of a Minecraft 1.21.4 server with Fabric 0.17.2.\n"
        );
        let left_out = BTreeSet::from([SafePath::new("mods/iris.jar").unwrap()]);
        assert!(readme(&configuration, None, &left_out).ends_with(
            "server with Fabric.\n\nThese mods aren't in it, because only the game uses them:\n- iris.jar\n"
        ));
    }
}
