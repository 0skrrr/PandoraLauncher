use std::{
    ffi::{OsStr, OsString},
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::Engine;
use bridge::{handle::FrontendHandle, message::MessageToFrontend, modal_action::ModalAction};
use parking_lot::Mutex;
use rand::RngCore;
use reqwest::StatusCode;
use schema::{
    backend_config::BackendConfig,
    pandora_update::{UpdateInstallType, UpdateManifest, UpdatePrompt},
};
use sha1::{Digest, Sha1};

use crate::{backend::HttpClientProvider, directories::LauncherDirectories, persistent::Persistent};

const CHECK_INTERVAL: Duration = Duration::from_hours(6);

/// Whether an update was installed since Pandora started. Held while one is being installed.
static INSTALLED: tokio::sync::Mutex<bool> = tokio::sync::Mutex::const_new(false);

/// Looks for a newer release at the start and every few hours after that.
/// It's installed right away, unless the user wants to be asked first.
pub async fn keep_up_to_date(
    http_client_provider: HttpClientProvider,
    dirs: Arc<LauncherDirectories>,
    send: FrontendHandle,
    config: Arc<Mutex<Persistent<BackendConfig>>>,
) {
    #[cfg(windows)]
    remove_replaced_exe();

    if !schema::pandora_update::SUPPORTED {
        return;
    }

    let mut offered = None;
    loop {
        match find_update(http_client_provider.redirecting()).await {
            Ok(Some(update)) if offered.as_ref() != Some(&update.new_version) && !*INSTALLED.lock().await => {
                offered = Some(update.new_version.clone());

                let ask_first = config.lock().get().ask_before_updating;
                if ask_first {
                    send.send(MessageToFrontend::UpdateAvailable { update });
                } else if let Err(err) =
                    install(http_client_provider.redirecting(), &dirs, &send, &update, &ModalAction::default(), false)
                        .await
                {
                    log::error!("Unable to install Pandora {}: {err}", update.new_version);
                    send.send(MessageToFrontend::UpdateAvailable { update });
                }
            },
            Ok(_) => {},
            Err(err) => log::warn!("Unable to check for a new version of Pandora: {err}"),
        }

        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

async fn find_update(http_client: reqwest::Client) -> Result<Option<UpdatePrompt>, String> {
    let version = option_env!("PANDORA_RELEASE_VERSION").ok_or("missing PANDORA_RELEASE_VERSION")?;
    let repository_url = option_env!("GITHUB_REPOSITORY_URL").ok_or("missing GITHUB_REPOSITORY_URL")?;

    let current_version = schema::forge::VersionFragment::string_to_parts(version);

    let url = format!("{repository_url}/releases/latest/download/update_manifest_{}.json", std::env::consts::OS);
    let response = http_client.get(url).send().await.map_err(|err| err.to_string())?;
    let response = response.error_for_status().map_err(|err| err.to_string())?;
    let manifest_bytes = response.bytes().await.map_err(|err| err.to_string())?;
    let manifest = serde_json::from_slice::<UpdateManifest>(&manifest_bytes).map_err(|err| err.to_string())?;

    let update_version = schema::forge::VersionFragment::string_to_parts(&manifest.version);

    if current_version >= update_version {
        log::info!("Pandora is up-to-date");
        return Ok(None);
    }

    let archs = &manifest.downloads.archs;
    let exes = archs
        .get("universal")
        .or_else(|| archs.get(std::env::consts::ARCH))
        .ok_or_else(|| format!("can't find arch \"{}\" in {:?}", std::env::consts::ARCH, archs.keys()))?;

    let install_type = determine_update_install_type().ok_or("can't determine installation type")?;
    let install_type_key = install_type.key();
    let exe = exes
        .exes
        .get(install_type_key)
        .ok_or_else(|| format!("installation type \"{install_type_key}\" not in {:?}", exes.exes.keys()))?;

    Ok(Some(UpdatePrompt {
        old_version: version.into(),
        new_version: manifest.version.clone(),
        install_type,
        exe: exe.clone(),
    }))
}

fn determine_update_install_type() -> Option<UpdateInstallType> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Some(UpdateInstallType::AppImage(appimage.into()));
    }

    let current_exe = std::env::current_exe().ok()?;

    if cfg!(target_os = "macos")
        && let Some(app) = determine_macos_app_path(&current_exe)
    {
        return Some(UpdateInstallType::App(app.to_path_buf()));
    }

    return Some(UpdateInstallType::Executable);
}

fn determine_macos_app_path(current_exe: &Path) -> Option<&Path> {
    let parent = current_exe.parent()?;

    if parent.file_name()? != OsStr::new("MacOS") {
        return None;
    }

    let parent2 = parent.parent()?;

    if parent2.file_name()? != OsStr::new("Contents") {
        return None;
    }

    let parent3 = parent2.parent()?;

    if parent3.extension()? != OsStr::new("app") {
        return None;
    }

    Some(parent3)
}

pub async fn install_update(
    http_client: reqwest::Client,
    dirs: Arc<LauncherDirectories>,
    send: FrontendHandle,
    update: UpdatePrompt,
    modal_action: ModalAction,
) {
    if let Err(error) = install(http_client, &dirs, &send, &update, &modal_action, true).await {
        modal_action.set_finished_with_error(error);
    }

    modal_action.set_finished();
    send.send(MessageToFrontend::Refresh);
}

/// `may_elevate`: ask for an administrator's password if Pandora can't be replaced without it.
async fn install(
    http_client: reqwest::Client,
    dirs: &LauncherDirectories,
    send: &FrontendHandle,
    update: &UpdatePrompt,
    modal_action: &ModalAction,
    may_elevate: bool,
) -> Result<(), Arc<str>> {
    let mut installed = INSTALLED.lock().await;
    if *installed {
        return Ok(());
    }

    let title = format!("Downloading Pandora {}", update.new_version);
    let tracker = modal_action.push_tracker(title.into());

    let mut expected_hash = [0u8; 20];
    let Ok(_) = hex::decode_to_slice(&*update.exe.sha1, &mut expected_hash) else {
        return Err("Unable to decode sha1 hash".into());
    };

    let Ok(response) = http_client.get(&*update.exe.download).send().await else {
        return Err("Error making download request".into());
    };

    if response.status() != StatusCode::OK {
        return Err("Download URL returned non-200 status code".into());
    }

    tracker.set_total(update.exe.size);

    use futures::StreamExt;
    let mut stream = response.bytes_stream();

    let mut bytes = Vec::new();

    while let Some(item) = stream.next().await {
        let Ok(item) = item else {
            return Err("Error while downloading update".into());
        };

        bytes.extend_from_slice(&*item);
        tracker.add_count(item.len());
    }

    let mut hasher = Sha1::new();
    hasher.update(&bytes);
    let actual_hash = hasher.finalize();

    if expected_hash != *actual_hash {
        return Err("Hash of downloaded file does not match".into());
    }

    let Some(pubkey) = option_env!("PANDORA_UPDATE_PUBKEY") else {
        return Err("Unable to update, missing PANDORA_UPDATE_PUBKEY at compile time".into());
    };
    verify_signature(pubkey, &update.exe.sig, &bytes)?;

    let path = match &update.install_type {
        UpdateInstallType::AppImage(appimage) => {
            replace_exe(appimage, &bytes, dirs, may_elevate)?;
            appimage.clone()
        },
        UpdateInstallType::Executable => {
            let Ok(current_exe) = std::env::current_exe() else {
                return Err("Unable to determine current exe path".into());
            };

            replace_exe(&current_exe, &bytes, dirs, may_elevate)?;
            current_exe
        },
        UpdateInstallType::App(current_app_folder) => {
            let mut temp_extract = dirs.temp_dir.join(format!("app_unpack_{}", rand::thread_rng().next_u64()));
            while temp_extract.exists() {
                log::warn!(
                    "Randomly generated app_unpack folder exists... what are the chances? ({:?})",
                    temp_extract
                );
                temp_extract = dirs.temp_dir.join(format!("app_unpack_{}", rand::thread_rng().next_u64()));
            }

            let mut temp_backup = dirs.temp_dir.join(format!("app_backup_{}", rand::thread_rng().next_u64()));
            while temp_backup.exists() {
                log::warn!("Randomly generated app_backup folder exists... what are the chances? ({:?})", temp_backup);
                temp_backup = dirs.temp_dir.join(format!("app_backup_{}", rand::thread_rng().next_u64()));
            }

            let result = install_app_update(current_app_folder, &bytes, &temp_extract, &temp_backup, may_elevate);

            _ = std::fs::remove_dir_all(temp_backup);
            _ = std::fs::remove_dir_all(temp_extract);

            result?;
            current_app_folder.clone()
        },
    };

    *installed = true;
    log::info!("Installed Pandora {}, it starts with the next restart", update.new_version);
    send.send(MessageToFrontend::UpdateInstalled { path });

    Ok(())
}

fn verify_signature(pubkey: &str, sig: &str, bytes: &[u8]) -> Result<(), Arc<str>> {
    let decode = |text: &str| {
        let decoded = base64::engine::general_purpose::STANDARD.decode(text.trim()).ok()?;
        String::from_utf8(decoded).ok()
    };

    let pubkey = decode(pubkey).and_then(|key| minisign_verify::PublicKey::decode(&key).ok());
    let pubkey = pubkey.ok_or("Unable to read the key that updates are signed with")?;
    let sig = decode(sig).and_then(|sig| minisign_verify::Signature::decode(&sig).ok());
    let sig = sig.ok_or("Unable to read the signature of the update")?;

    pubkey.verify(bytes, &sig, false).map_err(|err| match err {
        minisign_verify::Error::InvalidSignature => "Invalid signature, file was not properly signed".into(),
        err => format!("Error while validating signature: {err:?}").into(),
    })
}

fn add_new_extension(path: &Path) -> PathBuf {
    let mut new_exe_data = path.with_added_extension(format!("{}.new", rand::thread_rng().next_u64()));
    while new_exe_data.exists() {
        log::warn!(
            "Randomly generated new_exe_data file exists... what are the chances? ({:?})",
            new_exe_data
        );
        new_exe_data = path.with_added_extension(format!("{}.new", rand::thread_rng().next_u64()));
    }
    return new_exe_data;
}

fn write_new_exe_temp(new_exe: &Path, data: &[u8], dirs: &LauncherDirectories) -> Result<PathBuf, String> {
    let new_exe_data = add_new_extension(new_exe);

    let Err(err) = std::fs::write(&new_exe_data, data) else {
        return Ok(new_exe_data);
    };

    if err.kind() != std::io::ErrorKind::PermissionDenied {
        log::error!("Error while writing new executable: {}", err);
        return Err("Error while writing new executable, see logs for more details".into());
    }

    let new_exe_data = add_new_extension(&dirs.temp_dir.join("new_exe_data"));

    if let Err(err) = std::fs::write(&new_exe_data, data) {
        log::error!("Error while writing new executable: {}", err);
        return Err("Error while writing new executable, see logs for more details".into());
    }

    Ok(new_exe_data)
}

fn replace_exe(exe: &Path, data: &[u8], dirs: &LauncherDirectories, may_elevate: bool) -> Result<(), String> {
    let new_exe_temp = write_new_exe_temp(exe, data, dirs)?;

    #[cfg(unix)]
    let result = move_new_exe_into(exe, &new_exe_temp, may_elevate);
    #[cfg(windows)]
    let result = {
        _ = may_elevate;
        swap_running_exe(exe, &new_exe_temp)
    };

    _ = std::fs::remove_file(new_exe_temp);
    result
}

/// Windows doesn't let a running executable be overwritten or deleted, but it can be renamed.
/// The old one is deleted when Pandora starts again.
#[cfg(windows)]
fn swap_running_exe(exe: &Path, new_exe_data: &Path) -> Result<(), String> {
    let old_exe = replaced_exe(exe);
    _ = std::fs::remove_file(&old_exe);

    if let Err(err) = std::fs::rename(exe, &old_exe) {
        return Err(format!("Error while moving the old executable away: {err}"));
    }
    if let Err(err) = std::fs::rename(new_exe_data, exe) {
        _ = std::fs::rename(&old_exe, exe);
        return Err(format!("Error while updating executable file: {err}"));
    }
    Ok(())
}

#[cfg(windows)]
fn replaced_exe(exe: &Path) -> PathBuf {
    exe.with_added_extension("replaced")
}

#[cfg(windows)]
fn remove_replaced_exe() {
    if let Ok(exe) = std::env::current_exe() {
        _ = std::fs::remove_file(replaced_exe(&exe));
    }
}

#[cfg(unix)]
fn move_new_exe_into(exe: &Path, new_exe_data: &Path, may_elevate: bool) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    let exe = exe.canonicalize().unwrap_or(exe.to_path_buf());

    // Before the move, so there's never one that can't be started
    _ = std::fs::set_permissions(new_exe_data, std::fs::Permissions::from_mode(0o755));

    if let Err(err) = std::fs::rename(new_exe_data, &exe) {
        if err.kind() == std::io::ErrorKind::PermissionDenied && may_elevate {
            log::info!("Permission denied while trying to update executable, need to elevate");

            let mut command = OsString::new();
            command.push("mv -f '");
            command.push(new_exe_data.as_os_str());
            command.push("' '");
            command.push(exe.as_os_str());
            command.push("' && chmod +x '");
            command.push(exe.as_os_str());
            command.push("'");

            // todo: replace runas with workspace command crate
            let result = if cfg!(target_os = "linux") {
                log::info!("Running with pkexec: {}", command.to_string_lossy());
                std::process::Command::new("pkexec").arg("sh").arg("-c").arg(command).status()
            } else {
                log::info!("Running with runas: {}", command.to_string_lossy());
                runas::Command::new("sh").arg("-c").arg(command).gui(true).status()
            };

            match result {
                Ok(status) if status.success() => return Ok(()),
                Ok(status) => {
                    log::error!("Error completing elevated executable install: {}", status);
                    return Err("Error completing elevated executable installation, see logs for more details".into());
                },
                Err(err) => {
                    log::error!("Error completing elevated executable install: {}", err);
                    return Err("Error completing elevated executable installation, see logs for more details".into());
                },
            }
        }

        return Err(format!("Error while updating executable file: {err:?}"));
    }

    Ok(())
}

fn install_app_update(
    current_app_folder: &Path,
    bytes: &[u8],
    temp_extract: &Path,
    temp_backup: &Path,
    may_elevate: bool,
) -> Result<(), Arc<str>> {
    let gz_decoder = flate2::bufread::GzDecoder::new(Cursor::new(bytes));
    let mut archive = tar::Archive::new(gz_decoder);

    if let Err(err) = archive.unpack(&temp_extract) {
        log::error!("Unable to unpack .app.tar.gz: {}", err);
        return Err("Error while unpacking .app.tar.gz archive, see logs for more details".into());
    }

    let app_dir = match find_child_with_extension(&temp_extract, OsStr::new("app")) {
        Ok(None) => {
            return Err("Unable to find .app folder in extracted archive".into());
        },
        Err(err) => {
            log::error!("Unable to find .app folder: {}", err);
            return Err("I/O error while finding .app folder, see logs for more details".into());
        },
        Ok(Some(app_dir)) => app_dir,
    };

    // Backup current .app folder
    let needs_authorization = match std::fs::rename(current_app_folder, temp_backup) {
        Ok(_) => false,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied && may_elevate => true,
        Err(err) => {
            log::error!("Unable to backup current .app: {}", err);
            return Err("I/O error while backing up current .app, see logs for more details".into());
        },
    };

    if needs_authorization && temp_backup.exists() {
        _ = std::fs::rename(temp_backup, current_app_folder);
        return Err("Rename from current .app to temp backup errored, but then succeeded".into());
    }

    if needs_authorization {
        // Move current -> backup, then app -> current in single elevated command
        let mut command = OsString::new();
        command.push("mv -f '");
        command.push(current_app_folder.as_os_str());
        command.push("' '");
        command.push(temp_backup.as_os_str());
        command.push("' && mv -f '");
        command.push(app_dir.as_os_str());
        command.push("' '");
        command.push(current_app_folder.as_os_str());
        command.push("'");

        let result = runas::Command::new("sh").arg("-c").arg(command).gui(true).status();

        let success = match result {
            Ok(status) if status.success() => true,
            Ok(status) => {
                log::error!("Error completing elevated .app install: {}", status);
                false
            },
            Err(err) => {
                log::error!("Error completing elevated .app install: {}", err);
                false
            },
        };

        if !success {
            if temp_backup.exists() {
                let mut command = OsString::new();
                command.push("mv -f '");
                command.push(temp_backup.as_os_str());
                command.push("' '");
                command.push(current_app_folder.as_os_str());
                command.push("'");

                _ = runas::Command::new("sh").arg("-c").arg(command).gui(true).status();
            }

            return Err("Error completing elevated .app installation, see logs for more details".into());
        }
    } else {
        if let Err(err) = std::fs::rename(&app_dir, current_app_folder) {
            _ = std::fs::rename(temp_backup, current_app_folder);
            log::error!("Error renaming new .app to old .app: {}", err);
            return Err("Error completing elevated .app installation, see logs for more details".into());
        }
    }

    Ok(())
}

fn find_child_with_extension(folder: &Path, extension: &OsStr) -> std::io::Result<Option<PathBuf>> {
    let read_dir = std::fs::read_dir(folder)?;

    for entry in read_dir {
        let entry = entry?;
        let path = entry.path();
        if path.extension() == Some(extension) {
            return Ok(Some(path));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made for this test, its private key wasn't kept.
    const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkgMUNFQjA4RkIxMTgxNTQ0RApSV1JOVklFUit3anJITHQ1Slg2ZjJDaVRablhXU2VoSmNieDh1WnEzWDF1OURkd3ZxS0hnUnNCNwo=";
    /// Of "new version"
    const SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIG1pbmlzaWduIHNlY3JldCBrZXkKUlVSTlZJRVIrd2pySEpLUHR0cWs3WVBRUHJra1YxeEhGSzFPVUl2NGpDT3RXVzc4M3hudERlL2UyYjNHYjBmOEU2d3hHcFN0VWcxVEFmMjRMTlg5cEZhZXl4cXR6WjdzT1FnPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MjczMDExCWZpbGU6ZGF0YQloYXNoZWQKYm0zUmxJOUwzM0ZPeThNOEhkK3lVYTlNSERNV2lUZU9Kc1VTbHRKdnlrc0wvMThmQnQyTE5wRjRIRjBoWUt0WXJGZTV5VXY0bS9UYi9TWkxlYmlnQnc9PQo=";

    #[test]
    fn only_signed_updates_are_accepted() {
        assert_eq!(verify_signature(PUBKEY, SIGNATURE, b"new version"), Ok(()));
        assert!(verify_signature(PUBKEY, SIGNATURE, b"other version").is_err());
        assert!(verify_signature(PUBKEY, "", b"new version").is_err());
        assert!(verify_signature("", SIGNATURE, b"new version").is_err());
    }

    #[test]
    fn replaces_itself_while_running() {
        let folder = std::env::temp_dir().join(format!("pandora-update-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let dirs = LauncherDirectories::new(folder.clone().into());

        let (program, arguments) = if cfg!(windows) {
            (r"C:\Windows\System32\PING.EXE", ["-n", "60", "127.0.0.1"].as_slice())
        } else {
            ("/bin/sleep", ["60"].as_slice())
        };
        let exe = folder.join("launcher.exe");

        // The second update finds what the first one left behind
        for version in ["6.2.0", "6.3.0"] {
            std::fs::copy(program, &exe).unwrap();
            let mut running = std::process::Command::new(&exe).args(arguments).spawn().unwrap();
            let result = replace_exe(&exe, version.as_bytes(), &dirs, false);
            let still_running = running.try_wait().unwrap().is_none();
            running.kill().unwrap();
            running.wait().unwrap();

            assert_eq!(result, Ok(()));
            assert!(still_running);
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), version);
        }

        std::fs::remove_dir_all(&folder).unwrap();
    }
}
