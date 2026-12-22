//! Bedrock Edition on a Mac.
//!
//! Minecraft for Windows runs there with Blockintosh, a free app (AGPL-3.0) that has a command
//! for everything it does. Pandora downloads the app, or uses the one that's already in
//! Applications, and only runs those commands as another program. Blockintosh signs in to
//! Microsoft, keeps the credentials, and gets the license that Microsoft gives to owners.

use std::{
    fs::File, io::{BufRead, BufReader, Read}, path::{Path, PathBuf}, process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU32, Ordering}, time::Duration,
};

use bridge::{bedrock::{BedrockMac, BedrockMacStep, BedrockTask}, modal_action::{ModalAction, ProgressTracker, ProgressTrackerFinishType}};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::directories::LauncherDirectories;

/// The first build with all the commands that are used here, and the one that's downloaded.
const BUILD: u32 = 85;
const MIN_MACOS: u32 = 15;
/// Rosetta ends with macOS 27.
const FIRST_MACOS_WITHOUT_ROSETTA: u32 = 28;

struct Download {
    app: &'static str,
    url: &'static str,
    size: usize,
    sha256: &'static str,
}

const DOWNLOAD: Download = if cfg!(target_arch = "x86_64") {
    Download {
        app: "Blockintosh Intel.app",
        url: "https://github.com/multision/blockintosh-releases/releases/download/v0.7.1-beta.85/Blockintosh-Intel-0.7.1-build85.zip",
        size: 186068108,
        sha256: "418268767068f5eae71d250e22dceea0970a174a0a7349b2397b1ca62dab7f01",
    }
} else {
    Download {
        app: "Blockintosh.app",
        url: "https://github.com/multision/blockintosh-releases/releases/download/v0.7.1-beta.85/Blockintosh-0.7.1-build85.zip",
        size: 914248642,
        sha256: "008b1fad1f27a7963ae6e88f353b028c2ec34aa24a83f679dfc201a78c511da6",
    }
};

/// The command that starts the game, which runs until the game is closed. 0 if there's none.
static PLAYING: AtomicU32 = AtomicU32::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);
/// Whether another task is running. Blockintosh does one at a time.
static BUSY: AtomicBool = AtomicBool::new(false);

struct Blockintosh {
    app: PathBuf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Setup {
    store: Store,
    store_scope: String,
    xbox_linked: bool,
    xbox_prepared: bool,
    rosetta: Rosetta,
}

#[derive(Deserialize)]
struct Store {
    saved: bool,
    available: bool,
}

#[derive(Deserialize)]
struct Rosetta {
    ready: bool,
}

#[derive(Deserialize)]
struct Status {
    installed: Vec<Build>,
    running: bool,
    prefix: PathBuf,
    xbox: Xbox,
}

#[derive(Deserialize)]
struct Build {
    path: PathBuf,
    version: String,
    #[serde(default)]
    edition: String,
}

#[derive(Deserialize)]
struct Xbox {
    gamertag: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum Event {
    #[serde(rename_all = "camelCase")]
    DownloadProgress { phase: String, completed_bytes: usize, total_bytes: usize },
    Failure { message: String },
}

fn own_folder(directories: &LauncherDirectories) -> PathBuf {
    directories.root_launcher_dir.join("bedrock")
}

fn macos_version() -> u32 {
    match os_info::get().version() {
        os_info::Version::Semantic(major, ..) => *major as u32,
        _ => MIN_MACOS,
    }
}

impl Blockintosh {
    /// The one in Applications comes first, because it keeps itself up to date.
    fn find(directories: &LauncherDirectories) -> Option<Self> {
        let home = std::env::var_os("HOME").map(|home| Path::new(&home).join("Applications"));
        let folders = [Some(PathBuf::from("/Applications")), home, Some(own_folder(directories))];
        folders.into_iter().flatten().map(|folder| Self { app: folder.join(DOWNLOAD.app) }).find(|app| app.build().is_some_and(|build| build >= BUILD))
    }

    fn backend(&self) -> PathBuf {
        self.app.join("Contents/Resources/backend")
    }

    fn build(&self) -> Option<u32> {
        let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(self.backend().join("bundle.json")).ok()?).ok()?;
        manifest["build"].as_str()?.parse().ok()
    }

    /// Set up the way the app itself runs its commands.
    fn command(&self, arguments: &[&str]) -> Command {
        let backend = self.backend();
        let python = backend.join("python/Python.framework/Versions/Current");
        let runtime = if macos_version() >= FIRST_MACOS_WITHOUT_ROSETTA { "metalsharp-fex" } else { "mcsoda-x64" };

        let mut command = Command::new(python.join("bin/python3"));
        command.args(["-u", "-B"]).arg(backend.join("scripts/launcher_service.py"))
            .args(["--profile", "default", "--runtime", runtime]).args(arguments)
            .current_dir(&backend)
            .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", python.join("bin").display()))
            .env("PYTHONHOME", &python)
            .env("PYTHONNOUSERSITE", "1")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("SSL_CERT_FILE", backend.join("python/cert.pem"))
            .env_remove("PYTHONPATH")
            .env_remove("VIRTUAL_ENV")
            .env("BOM_CREDENTIAL_HELPER", self.app.join("Contents/MacOS/BedrockCredentials"))
            .env("BOM_UNIFIED_AUTH", "1")
            .env("BOM_SIGN_IN_MODE", "unified")
            .stdin(Stdio::null());
        command
    }

    /// Runs a command until it ends. Answers what it wrote.
    fn run(&self, arguments: &[&str], mut on_line: impl FnMut(&str)) -> Result<String, String> {
        let mut child = self.command(arguments).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|err| err.to_string())?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let errors = std::thread::spawn(move || {
            let mut errors = Vec::new();
            _ = stderr.map(|mut stderr| stderr.read_to_end(&mut errors));
            String::from_utf8_lossy(&errors).into_owned()
        });
        let mut output = String::new();
        let mut line = Vec::new();
        let mut stdout = stdout.map(BufReader::new);
        while let Some(stdout) = &mut stdout && stdout.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            let text = String::from_utf8_lossy(&line);
            on_line(&text);
            output.push_str(&text);
            line.clear();
        }
        let status = child.wait().map_err(|err| err.to_string())?;
        let errors = errors.join().unwrap_or_default();
        if status.success() { Ok(output) } else { Err(failure(arguments, &output, &errors)) }
    }

    fn ask<T: for<'a> Deserialize<'a>>(&self, arguments: &[&str]) -> Result<T, String> {
        serde_json::from_str(&self.run(arguments, |_| {})?).map_err(|err| format!("Blockintosh gave an unknown answer: {err}"))
    }

    fn status(&self) -> Result<Status, String> {
        let mut status: Status = self.ask(&["status"])?;
        status.installed.retain(|build| build.edition == "release");
        status.installed.sort_by_cached_key(|build| std::cmp::Reverse(numbers(&build.version)));
        Ok(status)
    }

    fn step(&self) -> Result<BedrockMac, String> {
        let app = Some(self.app.clone());
        let setup: Setup = self.ask(&["onboarding-status"])?;
        if !setup.rosetta.ready && macos_version() < FIRST_MACOS_WITHOUT_ROSETTA {
            return Ok(BedrockMac { app, step: BedrockMacStep::Rosetta, ..Default::default() });
        }
        let status = self.status()?;
        let signed_in = setup.store.available && setup.store.saved && setup.xbox_linked && setup.xbox_prepared;
        let step = match (signed_in, status.installed.is_empty()) {
            (false, _) => BedrockMacStep::SignIn,
            (true, true) => BedrockMacStep::Download,
            (true, false) => BedrockMacStep::Ready,
        };
        let mut versions = status.installed.into_iter().map(|build| (build.version.into(), build.path));
        Ok(BedrockMac {
            app,
            step,
            account: status.xbox.gamertag.map(Into::into),
            version: versions.next().map(|(version, _)| version),
            old_versions: versions.collect(),
            packs: packs_folder(&status.prefix),
            running: status.running,
            busy: false,
        })
    }
}

/// Why a command failed, in words for the user.
fn failure(arguments: &[&str], output: &str, errors: &str) -> String {
    let last = |text: &str| text.lines().rev().map(str::trim).find(|line| !line.is_empty()).map(str::to_string);
    let message = output.lines().rev().find_map(|line| match serde_json::from_str(line) {
        Ok(Event::Failure { message }) => Some(message),
        _ => None,
    });
    let lines: Vec<&str> = output.lines().chain(errors.lines()).collect();
    log::error!("Blockintosh failed to {}:\n{}", arguments[0], lines[lines.len().saturating_sub(30)..].join("\n"));
    message.or_else(|| last(errors)).or_else(|| last(output)).unwrap_or_else(|| "Blockintosh stopped without saying why".into())
}

fn numbers(version: &str) -> Vec<u32> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// The folder of Minecraft for Windows that has the packs, like the one on Windows. It's there
/// once the first version of the game is downloaded.
fn packs_folder(prefix: &Path) -> Option<PathBuf> {
    let users: Vec<PathBuf> = std::fs::read_dir(prefix.join("drive_c/users")).ok()?.flatten().filter(|user| {
        let name = user.file_name().to_string_lossy().to_lowercase();
        user.path().is_dir() && !["public", "default", "default user"].contains(&name.as_str())
    }).map(|user| user.path().join("AppData/Roaming/Minecraft Bedrock/Users/Shared/games/com.mojang")).collect();
    users.iter().find(|folder| folder.is_dir()).or(if let [only] = users.as_slice() { Some(only) } else { None }).cloned()
}

pub fn find(directories: &LauncherDirectories) -> BedrockMac {
    let Some(blockintosh) = Blockintosh::find(directories) else {
        return BedrockMac { busy: BUSY.load(Ordering::SeqCst), ..Default::default() };
    };
    let mut found = blockintosh.step().unwrap_or_else(|err| BedrockMac {
        app: Some(blockintosh.app.clone()),
        step: BedrockMacStep::Failed(err.into()),
        ..Default::default()
    });
    found.running |= PLAYING.load(Ordering::SeqCst) != 0;
    found.busy = BUSY.load(Ordering::SeqCst);
    found
}

/// The newest version, if it's newer than the ones on this Mac.
pub fn find_update(directories: &LauncherDirectories) -> Option<String> {
    let blockintosh = Blockintosh::find(directories)?;
    let versions: Vec<Build> = blockintosh.ask::<Vec<serde_json::Value>>(&["catalogue", "--edition", "release"]).ok()?.into_iter()
        .filter_map(|build| Some(Build { path: PathBuf::new(), version: build["version"].as_str()?.to_string(), edition: String::new() })).collect();
    let newest = versions.into_iter().map(|build| build.version).max_by_key(|version| numbers(version))?;
    let installed = blockintosh.status().ok()?.installed;
    installed.first().is_some_and(|build| numbers(&build.version) < numbers(&newest)).then_some(newest)
}

/// Adds worlds and other files that aren't packs.
pub fn import(files: &[PathBuf], directories: &LauncherDirectories) -> Result<(), String> {
    let blockintosh = Blockintosh::find(directories).ok_or("Set up Bedrock Edition first")?;
    let files: Vec<String> = files.iter().map(|file| file.to_string_lossy().into_owned()).collect();
    let mut arguments = vec!["import-content", "--edition", "release", "--files"];
    arguments.extend(files.iter().map(String::as_str));
    blockintosh.run(&arguments, |_| {}).map(|_| ())
}

/// Ends when the task does. For `Play` that's when the game is closed.
pub async fn run(task: BedrockTask, client: reqwest::Client, directories: std::sync::Arc<LauncherDirectories>, modal_action: ModalAction) -> Result<(), String> {
    if !matches!(task, BedrockTask::Stop) && BUSY.swap(true, Ordering::SeqCst) {
        return Err("Wait until the other Bedrock task is finished".into());
    }
    let _not_busy = scopeguard::guard(matches!(task, BedrockTask::Stop), |is_stop| if !is_stop { BUSY.store(false, Ordering::SeqCst) });
    if matches!(task, BedrockTask::SetUp) {
        return set_up(client, &directories, &modal_action).await;
    }
    tokio::task::spawn_blocking(move || {
        let blockintosh = Blockintosh::find(&directories).ok_or("Set up Bedrock Edition first")?;
        run_blocking(&blockintosh, task, &directories, &modal_action)
    }).await.map_err(|err| err.to_string())?
}

fn run_blocking(blockintosh: &Blockintosh, task: BedrockTask, directories: &LauncherDirectories, modal_action: &ModalAction) -> Result<(), String> {
    match task {
        BedrockTask::SetUp => Ok(()),
        BedrockTask::InstallRosetta => {
            let _tracker = modal_action.push_tracker("Installing Rosetta".into());
            blockintosh.run(&["install-rosetta", "--agree-to-license"], |_| {}).map(|_| ())
        },
        BedrockTask::SignIn => {
            let _tracker = modal_action.push_tracker("Sign in in the window that opens".into());
            let setup: Setup = blockintosh.ask(&["onboarding-status"])?;
            blockintosh.run(&["onboarding-login", "--expected-store-scope", &setup.store_scope], |_| {}).map(|_| ())
        },
        BedrockTask::Download { version } => {
            let tracker = modal_action.push_tracker("Asking Microsoft for Minecraft".into());
            let version = version.as_deref().unwrap_or("latest");
            blockintosh.run(&["download", "--edition", "release", "--version", version, "--side-by-side"], |line| show_progress(line, &tracker)).map(|_| ())
        },
        BedrockTask::DeleteVersion { folder } => {
            blockintosh.run(&["delete-build", "--game-dir", &folder.to_string_lossy()], |_| {}).map(|_| ())
        },
        BedrockTask::Play => play(blockintosh, directories),
        BedrockTask::Stop => stop(blockintosh),
    }
}

fn show_progress(line: &str, tracker: &ProgressTracker) {
    let Ok(Event::DownloadProgress { phase, completed_bytes, total_bytes }) = serde_json::from_str(line) else { return };
    match phase.as_str() {
        "downloading" => {
            tracker.set_title("Downloading Minecraft".into());
            tracker.set_total(total_bytes);
            tracker.set_count(completed_bytes);
        },
        "verifying" => tracker.set_title("Checking Minecraft".into()),
        "runtime" => tracker.set_title("Getting Minecraft ready".into()),
        _ => {},
    }
}

fn play(blockintosh: &Blockintosh, directories: &LauncherDirectories) -> Result<(), String> {
    let status = blockintosh.status()?;
    let build = status.installed.first().ok_or("Download Minecraft first")?;
    // A file and not a pipe, so that the game stays open when Pandora is closed.
    std::fs::create_dir_all(own_folder(directories)).map_err(|err| err.to_string())?;
    let path = own_folder(directories).join("play.log");
    let log = File::create(&path).and_then(|log| Ok((log.try_clone()?, log))).map_err(|err| err.to_string())?;

    let arguments = ["play", "--game-dir", &build.path.to_string_lossy()];
    STOPPING.store(false, Ordering::SeqCst);
    let mut child = blockintosh.command(&arguments).stdout(log.0).stderr(log.1).spawn().map_err(|err| err.to_string())?;
    PLAYING.store(child.id(), Ordering::SeqCst);
    let ended = child.wait();
    PLAYING.store(0, Ordering::SeqCst);
    if ended.map_err(|err| err.to_string())?.success() || STOPPING.load(Ordering::SeqCst) {
        return Ok(());
    }
    let output = std::fs::read(&path).unwrap_or_default();
    Err(failure(&arguments, &String::from_utf8_lossy(&output), ""))
}

/// Closes the game, or stops it from starting.
fn stop(blockintosh: &Blockintosh) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Stopped { stopped: Vec<String> }

    STOPPING.store(true, Ordering::SeqCst);
    let first: Result<Stopped, String> = blockintosh.ask(&["stop-game"]);
    if PLAYING.load(Ordering::SeqCst) == 0 {
        // Started by Blockintosh, or before Pandora was closed.
        return if first?.stopped.is_empty() { Err("The game was started in another profile of Blockintosh. Stop it there.".into()) } else { Ok(()) };
    }
    // The command cleans up after the game. It can also still be preparing the start.
    for second in 0..45 {
        std::thread::sleep(Duration::from_secs(1));
        let playing = PLAYING.load(Ordering::SeqCst);
        if playing == 0 {
            return Ok(());
        }
        if second == 5 {
            _ = Command::new("/bin/kill").args(["-INT", &playing.to_string()]).status();
        }
        _ = blockintosh.run(&["stop-game"], |_| {});
    }
    Err("The game doesn't stop".into())
}

/// Downloads Blockintosh to the folder of Pandora.
async fn set_up(client: reqwest::Client, directories: &LauncherDirectories, modal_action: &ModalAction) -> Result<(), String> {
    if macos_version() < MIN_MACOS {
        return Err(format!("Bedrock Edition needs macOS {MIN_MACOS} or newer"));
    }
    let temp = directories.temp_dir.join(format!("blockintosh-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp).map_err(|err| err.to_string())?;
    let _clean_up = scopeguard::guard(temp.clone(), |temp| _ = std::fs::remove_dir_all(temp));

    let archive = temp.join("download.zip");
    let tracker = modal_action.push_tracker("Downloading Blockintosh".into());
    download(client, &DOWNLOAD, &archive, &tracker).await?;
    tracker.set_finished(ProgressTrackerFinishType::Normal);

    let _tracker = modal_action.push_tracker("Unpacking Blockintosh".into());
    let folder = own_folder(directories);
    tokio::task::spawn_blocking(move || {
        // Unlike other programs, this one keeps the links and signatures in the app.
        let unpacked = Command::new("/usr/bin/ditto").args(["-x", "-k"]).args([&archive, &temp]).output().map_err(|err| err.to_string())?;
        if !unpacked.status.success() {
            return Err(format!("Unable to unpack Blockintosh: {}", String::from_utf8_lossy(&unpacked.stderr).trim()));
        }
        let to = folder.join(DOWNLOAD.app);
        std::fs::create_dir_all(&folder).map_err(|err| err.to_string())?;
        if to.exists() {
            std::fs::remove_dir_all(&to).map_err(|err| err.to_string())?;
        }
        crate::fs::rename_with_fallback_across_devices(&temp.join(DOWNLOAD.app), &to).map_err(|err| err.to_string())
    }).await.map_err(|err| err.to_string())?
}

async fn download(client: reqwest::Client, download: &Download, to: &Path, tracker: &ProgressTracker) -> Result<(), String> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    tracker.set_total(download.size);
    let response = client.get(download.url).send().await.and_then(|response| response.error_for_status()).map_err(|err| err.to_string())?;
    let mut file = tokio::fs::File::create(to).await.map_err(|err| err.to_string())?;
    let mut stream = response.bytes_stream();
    let mut hasher = Sha256::new();
    while let Some(bytes) = stream.next().await {
        let bytes = bytes.map_err(|err| err.to_string())?;
        hasher.update(&bytes);
        file.write_all(&bytes).await.map_err(|err| err.to_string())?;
        tracker.add_count(bytes.len());
    }
    file.flush().await.map_err(|err| err.to_string())?;
    if hex::encode(hasher.finalize()) == download.sha256 { Ok(()) } else { Err("The download is damaged. Try again.".into()) }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::world_scan::tests::TempDir;

    /// A stand-in that answers like Blockintosh, with the state of it in files.
    const STAND_IN: &str = r#"#!/bin/sh
state=$(dirname "$0")
shift 7
echo "$@" >> "$state/commands"
case "$1" in
onboarding-status)
    [ -e "$state/signed-in" ] && is=true || is=false
    echo '{"store": {"saved": '$is', "available": true}, "storeScope": "scope", "xodusAvailable": true, "xboxLinked": '$is', "xboxPrepared": '$is', "rosetta": {"ready": true, "message": null}}';;
onboarding-login) touch "$state/signed-in"; echo '{}';;
status)
    [ -e "$state/game" ] && builds='{"path": "/games/a", "version": "1.21.90.3", "edition": "release"}, {"path": "/games/b", "version": "1.21.120.4", "edition": "release"}, {"path": "/games/c", "version": "1.22.0.1", "edition": "preview"}'
    echo '{"installed": ['$builds'], "running": false, "prefix": "'$state'/prefix", "xbox": {"linked": true, "gamertag": "Steve"}, "worlds": []}';;
catalogue) echo '[{"version": "1.21.130.1", "urls": []}, {"version": "1.21.120.4", "urls": []}]';;
download)
    echo 'Downloading with up to 8 concurrent transfers.'
    echo '{"type": "download-progress", "phase": "downloading", "completedBytes": 50, "totalBytes": 200}'
    touch "$state/game";;
play)
    [ -e "$state/broken" ] && { echo '{"type": "failure", "class": "crash", "message": "It broke", "action": null, "detail": ""}'; echo 'more' >&2; exit 1; }
    while [ ! -e "$state/stopped" ]; do sleep 0.1; done
    exit 1;;
stop-game) touch "$state/stopped"; echo '{"stopped": ["mcsoda-x64"]}';;
*) echo "unknown" >&2; exit 2;;
esac
"#;

    fn stand_in(temp: &Path) -> (Blockintosh, PathBuf) {
        let blockintosh = Blockintosh { app: temp.join("Blockintosh.app") };
        let bin = blockintosh.backend().join("python/Python.framework/Versions/Current/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(blockintosh.backend().join("bundle.json"), r#"{"version": "0.7.1", "build": "85"}"#).unwrap();
        std::fs::write(bin.join("python3"), STAND_IN).unwrap();
        std::fs::set_permissions(bin.join("python3"), PermissionsExt::from_mode(0o755)).unwrap();
        (blockintosh, bin)
    }

    #[test]
    fn goes_through_the_steps() {
        let temp = TempDir::new(line!());
        let directories = LauncherDirectories::new(temp.path().join("pandora").into());
        let (blockintosh, state) = stand_in(temp.path());
        assert_eq!(blockintosh.build(), Some(85));
        let modal_action = ModalAction::default();
        let run = |task| run_blocking(&blockintosh, task, &directories, &modal_action);

        assert_eq!(blockintosh.step().unwrap().step, BedrockMacStep::SignIn);
        run(BedrockTask::SignIn).unwrap();
        assert_eq!(blockintosh.step().unwrap().step, BedrockMacStep::Download);
        assert!(run(BedrockTask::Play).is_err());
        run(BedrockTask::Download { version: None }).unwrap();
        modal_action.write_trackers(|trackers| assert_eq!(trackers.last().unwrap().get(), (50, 200)));

        let ready = blockintosh.step().unwrap();
        assert_eq!((ready.step, ready.version.as_deref(), ready.account.as_deref()), (BedrockMacStep::Ready, Some("1.21.120.4"), Some("Steve")));
        assert_eq!(ready.old_versions, [("1.21.90.3".into(), PathBuf::from("/games/a"))]);

        std::fs::write(state.join("broken"), "").unwrap();
        assert_eq!(run(BedrockTask::Play), Err("It broke".into()));
        std::fs::remove_file(state.join("broken")).unwrap();
        std::thread::scope(|scope| {
            let playing = scope.spawn(|| run(BedrockTask::Play));
            while PLAYING.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            run(BedrockTask::Stop).unwrap();
            assert_eq!(playing.join().unwrap(), Ok(()));
        });

        let commands = std::fs::read_to_string(state.join("commands")).unwrap();
        assert!(commands.contains("onboarding-login --expected-store-scope scope\n"));
        assert!(commands.contains("download --edition release --version latest --side-by-side\n"));
        assert!(commands.contains("play --game-dir /games/b\n"));
        assert_eq!(blockintosh.run(&["nonsense"], |_| {}), Err("unknown".into()));
    }

    #[test]
    fn finds_the_packs() {
        let temp = TempDir::new(line!());
        let users = temp.path().join("drive_c/users");
        assert_eq!(packs_folder(temp.path()), None);
        for user in ["Public", "steve"] {
            std::fs::create_dir_all(users.join(user)).unwrap();
        }
        let packs = |user: &str| users.join(user).join("AppData/Roaming/Minecraft Bedrock/Users/Shared/games/com.mojang");
        assert_eq!(packs_folder(temp.path()), Some(packs("steve")));
        std::fs::create_dir_all(users.join("other")).unwrap();
        assert_eq!(packs_folder(temp.path()), None);
        std::fs::create_dir_all(packs("other")).unwrap();
        assert_eq!(packs_folder(temp.path()), Some(packs("other")));
    }
}
