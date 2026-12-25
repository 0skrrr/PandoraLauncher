//! Bedrock Edition on a Mac.
//!
//! Minecraft for Windows runs there with Blockintosh, a free app (AGPL-3.0) that has a command
//! for everything it does. Pandora downloads the app, or uses the one that's already in
//! Applications, and only runs those commands as another program. Blockintosh signs in to
//! Microsoft, keeps the credentials, and gets the license that Microsoft gives to owners.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    time::Duration,
};

use bridge::{
    bedrock::{BedrockMac, BedrockMacStep, BedrockSetup, BedrockTask, BedrockVersions},
    modal_action::{ModalAction, ProgressTracker, ProgressTrackerFinishType},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{
    bedrock::{Settings, own_folder},
    bedrock_sync::{self, BedrockSync},
    directories::LauncherDirectories,
};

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
    /// The profile that's used, which Pandora calls a setup.
    setup: String,
    /// The version that Play starts, if it isn't the newest one.
    version: Option<String>,
}

#[derive(Deserialize)]
struct Profile {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Setup {
    store: Store,
    store_scope: String,
    /// Its tokens can be too old, but Play gets new ones.
    xbox_linked: bool,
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
    /// The folder of the player who played last.
    #[serde(rename = "contentPath")]
    content_path: Option<PathBuf>,
    xbox: Xbox,
    profiles: Vec<Profile>,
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
    DownloadProgress {
        phase: String,
        completed_bytes: usize,
        total_bytes: usize,
    },
    Failure {
        message: String,
    },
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
        let folders = [
            Some(PathBuf::from("/Applications")),
            home,
            Some(own_folder(directories)),
        ];
        folders
            .into_iter()
            .flatten()
            .map(|folder| Self::new(folder.join(DOWNLOAD.app), directories))
            .find(|app| app.build().is_some_and(|build| build >= BUILD))
    }

    fn new(app: PathBuf, directories: &LauncherDirectories) -> Self {
        let mut settings = Settings::load(directories);
        let setup = settings.setup.unwrap_or_else(|| BedrockSetup::DEFAULT.into());
        Self {
            app,
            version: settings.versions.remove(&setup),
            setup,
        }
    }

    fn backend(&self) -> PathBuf {
        self.app.join("Contents/Resources/backend")
    }

    fn build(&self) -> Option<u32> {
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(self.backend().join("bundle.json")).ok()?).ok()?;
        manifest["build"].as_str()?.parse().ok()
    }

    /// Set up the way the app itself runs its commands.
    fn command(&self, arguments: &[&str]) -> Command {
        let backend = self.backend();
        let python = backend.join("python/Python.framework/Versions/Current");
        let runtime = if macos_version() >= FIRST_MACOS_WITHOUT_ROSETTA {
            "metalsharp-fex"
        } else {
            "mcsoda-x64"
        };

        let mut command = Command::new(python.join("bin/python3"));
        command
            .args(["-u", "-B"])
            .arg(backend.join("scripts/launcher_service.py"))
            .args(["--profile", &self.setup, "--runtime", runtime])
            .args(arguments)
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
        let mut child = self
            .command(arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| err.to_string())?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let errors = std::thread::spawn(move || {
            let mut errors = Vec::new();
            _ = stderr.map(|mut stderr| stderr.read_to_end(&mut errors));
            String::from_utf8_lossy(&errors).into_owned()
        });
        let mut output = String::new();
        let mut line = Vec::new();
        let mut stdout = stdout.map(BufReader::new);
        while let Some(stdout) = &mut stdout
            && stdout.read_until(b'\n', &mut line).is_ok_and(|read| read > 0)
        {
            let text = String::from_utf8_lossy(&line);
            on_line(&text);
            output.push_str(&text);
            line.clear();
        }
        let status = child.wait().map_err(|err| err.to_string())?;
        let errors = errors.join().unwrap_or_default();
        if status.success() {
            Ok(output)
        } else {
            Err(failure(arguments, &output, &errors))
        }
    }

    fn ask<T: for<'a> Deserialize<'a>>(&self, arguments: &[&str]) -> Result<T, String> {
        serde_json::from_str(&self.run(arguments, |_| {})?)
            .map_err(|err| format!("Blockintosh gave an unknown answer: {err}"))
    }

    fn status(&self) -> Result<Status, String> {
        let mut status: Status = self.ask(&["status"])?;
        status.installed.retain(|build| build.edition == "release");
        // The one that's played comes first.
        status.installed.sort_by_cached_key(|build| {
            (self.version.as_ref() != Some(&build.version), std::cmp::Reverse(numbers(&build.version)))
        });
        Ok(status)
    }

    fn versions(&self) -> Result<BedrockVersions, String> {
        #[derive(Deserialize)]
        struct Known {
            version: String,
        }

        // The same version can be there more than once.
        let known: BTreeMap<_, _> = self
            .ask::<Vec<Known>>(&["catalogue", "--edition", "release"])?
            .into_iter()
            .map(|build| (std::cmp::Reverse(numbers(&build.version)), build.version.into()))
            .collect();
        let newest_here = self.status()?.installed.iter().map(|build| numbers(&build.version)).max();
        let update = known
            .first_key_value()
            .filter(|(version, _)| newest_here.is_some_and(|here| here < version.0))
            .map(|(_, version)| std::sync::Arc::clone(version));
        Ok(BedrockVersions {
            all: known.into_values().collect(),
            update,
        })
    }

    fn step(&self) -> Result<BedrockMac, String> {
        let app = Some(self.app.clone());
        let setup: Setup = self.ask(&["onboarding-status"])?;
        if !setup.rosetta.ready && macos_version() < FIRST_MACOS_WITHOUT_ROSETTA {
            return Ok(BedrockMac {
                app,
                step: BedrockMacStep::Rosetta,
                ..Default::default()
            });
        }
        let status = self.status()?;
        let signed_in = setup.store.available && setup.store.saved && setup.xbox_linked;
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
            other_versions: versions.collect(),
            setups: status
                .profiles
                .into_iter()
                .map(|profile| BedrockSetup {
                    id: profile.id.into(),
                    name: profile.name.into(),
                })
                .collect(),
            setup: self.setup.as_str().into(),
            packs: status.content_path.as_deref().and_then(packs_folder),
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
    log::error!(
        "Blockintosh failed to {}:\n{}",
        arguments[0],
        lines[lines.len().saturating_sub(30)..].join("\n")
    );
    message
        .or_else(|| last(errors))
        .or_else(|| last(output))
        .unwrap_or_else(|| "Blockintosh stopped without saying why".into())
}

fn numbers(version: &str) -> Vec<u32> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

/// The folder that has the packs, like the one on Windows. `player` is the folder of a player next to it.
fn packs_folder(player: &Path) -> Option<PathBuf> {
    Some(player.ancestors().nth(3)?.join("Shared/games/com.mojang"))
}

pub fn find(directories: &LauncherDirectories) -> BedrockMac {
    let Some(blockintosh) = Blockintosh::find(directories) else {
        return BedrockMac {
            busy: BUSY.load(Ordering::SeqCst),
            ..Default::default()
        };
    };
    let mut found = blockintosh
        .step()
        .or_else(|err| {
            // The setup can be removed in Blockintosh.
            if blockintosh.setup == BedrockSetup::DEFAULT {
                return Err(err);
            }
            let default = Blockintosh {
                app: blockintosh.app.clone(),
                setup: BedrockSetup::DEFAULT.into(),
                version: None,
            };
            let found = default.step()?;
            if found.setups.is_empty() || found.setups.iter().any(|setup| *setup.id == blockintosh.setup) {
                return Err(err);
            }
            _ = Settings::change(directories, |settings| settings.setup = None);
            Ok(found)
        })
        .unwrap_or_else(|err| BedrockMac {
            app: Some(blockintosh.app.clone()),
            step: BedrockMacStep::Failed(err.into()),
            ..Default::default()
        });
    found.running |= bedrock_sync::PLAYING.load(Ordering::SeqCst);
    found.busy = BUSY.load(Ordering::SeqCst);
    found
}

/// The folders with the packs of the setups that aren't used, by the names of the setups.
pub fn other_packs(found: &BedrockMac) -> Vec<(String, Result<Option<PathBuf>, String>)> {
    let Some(app) = &found.app else { return Vec::new() };
    found
        .setups
        .iter()
        .filter(|setup| setup.id != found.setup)
        .map(|setup| {
            let status = Blockintosh {
                app: app.clone(),
                setup: setup.id.to_string(),
                version: None,
            }
            .status();
            (
                setup.name.to_string(),
                status.map(|status| status.content_path.as_deref().and_then(packs_folder)),
            )
        })
        .collect()
}

/// The versions that can be downloaded.
pub fn find_versions(directories: &LauncherDirectories) -> BedrockVersions {
    Blockintosh::find(directories)
        .and_then(|blockintosh| blockintosh.versions().ok())
        .unwrap_or_default()
}

/// Adds worlds and other files that aren't packs.
pub fn import(files: &[PathBuf], directories: &LauncherDirectories) -> Result<(), String> {
    let blockintosh = Blockintosh::find(directories).ok_or("Set up Bedrock Edition first")?;
    let files: Vec<String> = files.iter().map(|file| file.to_string_lossy().into_owned()).collect();
    let mut arguments = vec!["import-content", "--edition", "release", "--files"];
    arguments.extend(files.iter().map(String::as_str));
    blockintosh.run(&arguments, |_| {}).map(|_| ())
}

/// Does everything except for `Play`.
pub async fn run(
    task: BedrockTask,
    client: reqwest::Client,
    directories: std::sync::Arc<LauncherDirectories>,
    modal_action: ModalAction,
) -> Result<(), String> {
    if matches!(task, BedrockTask::Stop) {
        let blockintosh = Blockintosh::find(&directories).ok_or("Set up Bedrock Edition first")?;
        return tokio::task::spawn_blocking(move || stop(&blockintosh))
            .await
            .map_err(|err| err.to_string())?;
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("Wait until the other Bedrock task is finished".into());
    }
    let _not_busy = scopeguard::guard((), |()| BUSY.store(false, Ordering::SeqCst));
    if matches!(task, BedrockTask::SetUp) {
        return set_up(client, &directories, &modal_action).await;
    }
    tokio::task::spawn_blocking(move || {
        let blockintosh = Blockintosh::find(&directories).ok_or("Set up Bedrock Edition first")?;
        run_blocking(&blockintosh, task, &directories, &modal_action)
    })
    .await
    .map_err(|err| err.to_string())?
}

fn run_blocking(
    blockintosh: &Blockintosh,
    task: BedrockTask,
    directories: &LauncherDirectories,
    modal_action: &ModalAction,
) -> Result<(), String> {
    match task {
        BedrockTask::SetUp | BedrockTask::Play | BedrockTask::Stop => Ok(()),
        BedrockTask::InstallRosetta => {
            let _tracker = modal_action.push_tracker("Installing Rosetta".into());
            blockintosh.run(&["install-rosetta", "--agree-to-license"], |_| {}).map(|_| ())
        },
        BedrockTask::SignIn => {
            let _tracker = modal_action.push_tracker("Sign in with the window that opens".into());
            let setup: Setup = blockintosh.ask(&["onboarding-status"])?;
            blockintosh
                .run(&["onboarding-login", "--expected-store-scope", &setup.store_scope], |_| {})
                .map(|_| ())
        },
        BedrockTask::Download { version } => {
            let tracker = modal_action.push_tracker("Asking Microsoft for Minecraft".into());
            let id = version.as_deref().unwrap_or("latest");
            blockintosh.run(&["download", "--edition", "release", "--version", id, "--side-by-side"], |line| {
                show_progress(line, &tracker)
            })?;
            // Whoever downloads a version wants to play it.
            use_version(version.as_deref(), blockintosh, directories)
        },
        BedrockTask::UseVersion { version } => use_version(Some(&version), blockintosh, directories),
        BedrockTask::NewSetup { name } => {
            let made: Profile = blockintosh.ask(&["profile-create", "--name", name.trim()])?;
            use_setup(made.id, directories)
        },
        BedrockTask::CopySetup { name } => {
            let _tracker = modal_action.push_tracker("Copying the worlds and add-ons".into());
            let file = directories.temp_dir.join(format!("{}.bomprofile", uuid::Uuid::new_v4()));
            let _clean_up = scopeguard::guard(&file, |file| _ = std::fs::remove_file(file));
            let path = file.to_string_lossy();
            blockintosh.run(&["profile-archive", "--destination", &path], |_| {})?;
            let made: Profile = blockintosh.ask(&["profile-restore", "--source", &path, "--name", name.trim()])?;
            if let Some(version) = &blockintosh.version {
                Settings::change(directories, |settings| {
                    _ = settings.versions.insert(made.id.clone(), version.clone())
                })
                .map_err(|err| err.to_string())?;
            }
            use_setup(made.id, directories)
        },
        BedrockTask::UseSetup { id } => use_setup(id.to_string(), directories),
        BedrockTask::RenameSetup { name } => {
            blockintosh.run(&["profile-rename", "--name", name.trim()], |_| {}).map(|_| ())
        },
        BedrockTask::RemoveSetup => {
            blockintosh.run(&["profile-remove"], |_| {})?;
            use_setup(BedrockSetup::DEFAULT.into(), directories)
        },
        BedrockTask::DeleteVersion { folder } => blockintosh
            .run(&["delete-build", "--game-dir", &folder.to_string_lossy()], |_| {})
            .map(|_| ()),
    }
}

fn use_setup(id: String, directories: &LauncherDirectories) -> Result<(), String> {
    Settings::change(directories, |settings| settings.setup = Some(id).filter(|id| id != BedrockSetup::DEFAULT))
        .map_err(|err| err.to_string())
}

/// Makes the setup start `version`, or the newest one.
fn use_version(
    version: Option<&str>,
    blockintosh: &Blockintosh,
    directories: &LauncherDirectories,
) -> Result<(), String> {
    let newest = blockintosh
        .status()?
        .installed
        .into_iter()
        .map(|build| build.version)
        .max_by_key(|version| numbers(version));
    Settings::change(directories, |settings| {
        match version.filter(|version| Some(*version) != newest.as_deref()) {
            Some(version) => _ = settings.versions.insert(blockintosh.setup.clone(), version.into()),
            None => _ = settings.versions.remove(&blockintosh.setup),
        }
    })
    .map_err(|err| err.to_string())
}

fn show_progress(line: &str, tracker: &ProgressTracker) {
    let Ok(Event::DownloadProgress {
        phase,
        completed_bytes,
        total_bytes,
    }) = serde_json::from_str(line)
    else {
        return;
    };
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

/// Ends when the game is closed.
pub async fn play(sync: BedrockSync, directories: std::sync::Arc<LauncherDirectories>) -> Result<(), String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("Wait until the other Bedrock task is finished".into());
    }
    let _not_busy = scopeguard::guard((), |()| BUSY.store(false, Ordering::SeqCst));
    STOPPING.store(false, Ordering::SeqCst);
    sync.play(move || {
        let blockintosh = Blockintosh::find(&directories).ok_or("Set up Bedrock Edition first")?;
        run_game(&blockintosh, &directories)
    })
    .await
}

fn run_game(blockintosh: &Blockintosh, directories: &LauncherDirectories) -> Result<(), String> {
    let status = blockintosh.status()?;
    let build = status.installed.first().ok_or("Download Minecraft first")?;
    // A file and not a pipe, so that the game stays open when Pandora is closed.
    std::fs::create_dir_all(own_folder(directories)).map_err(|err| err.to_string())?;
    let path = own_folder(directories).join("play.log");
    let log = File::create(&path)
        .and_then(|log| Ok((log.try_clone()?, log)))
        .map_err(|err| err.to_string())?;

    let arguments = ["play", "--game-dir", &build.path.to_string_lossy()];
    if STOPPING.load(Ordering::SeqCst) {
        return Ok(());
    }
    let mut child = blockintosh
        .command(&arguments)
        .stdout(log.0)
        .stderr(log.1)
        .spawn()
        .map_err(|err| err.to_string())?;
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
    struct Stopped {
        stopped: Vec<String>,
    }

    STOPPING.store(true, Ordering::SeqCst);
    let first: Result<Stopped, String> = blockintosh.ask(&["stop-game"]);
    if PLAYING.load(Ordering::SeqCst) == 0 && bedrock_sync::PLAYING.load(Ordering::SeqCst) {
        // It's still syncing, and doesn't start after that.
        return Ok(());
    }
    if PLAYING.load(Ordering::SeqCst) == 0 {
        // Started by Blockintosh, or before Pandora was closed.
        return if first?.stopped.is_empty() {
            Err("The game was started in another profile of Blockintosh. Stop it there.".into())
        } else {
            Ok(())
        };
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
async fn set_up(
    client: reqwest::Client,
    directories: &LauncherDirectories,
    modal_action: &ModalAction,
) -> Result<(), String> {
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
        let unpacked = Command::new("/usr/bin/ditto")
            .args(["-x", "-k"])
            .args([&archive, &temp])
            .output()
            .map_err(|err| err.to_string())?;
        if !unpacked.status.success() {
            return Err(format!(
                "Unable to unpack Blockintosh: {}",
                String::from_utf8_lossy(&unpacked.stderr).trim()
            ));
        }
        let to = folder.join(DOWNLOAD.app);
        std::fs::create_dir_all(&folder).map_err(|err| err.to_string())?;
        if to.exists() {
            std::fs::remove_dir_all(&to).map_err(|err| err.to_string())?;
        }
        crate::fs::rename_with_fallback_across_devices(&temp.join(DOWNLOAD.app), &to).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| err.to_string())?
}

async fn download(
    client: reqwest::Client,
    download: &Download,
    to: &Path,
    tracker: &ProgressTracker,
) -> Result<(), String> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    tracker.set_total(download.size);
    let response = client
        .get(download.url)
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|err| err.to_string())?;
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
    if hex::encode(hasher.finalize()) == download.sha256 {
        Ok(())
    } else {
        Err("The download is damaged. Try again.".into())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::world_scan::tests::TempDir;

    /// A stand-in that answers like Blockintosh, with the state of it in files.
    const STAND_IN: &str = r#"#!/bin/sh
state=$(dirname "$0")
setup=$5
shift 7
echo "$setup $@" >> "$state/commands"
case "$1" in
onboarding-status)
    [ -e "$state/signed-in" ] && is=true || is=false
    echo '{"store": {"saved": '$is', "available": true}, "storeScope": "scope", "xodusAvailable": true, "xboxLinked": '$is', "xboxPrepared": false, "rosetta": {"ready": true, "message": null}}';;
onboarding-login) touch "$state/signed-in"; echo '{}';;
status)
    [ -e "$state/game" ] && builds='{"path": "/games/a", "version": "1.21.90.3", "edition": "release"}, {"path": "/games/b", "version": "1.21.120.4", "edition": "release"}, {"path": "/games/c", "version": "1.22.0.1", "edition": "preview"}'
    echo '{"installed": ['$builds'], "running": false, "contentPath": "'$state'/Users/1/games/com.mojang", "profiles": [{"id": "default", "name": "Default"}, {"id": "new", "name": "New"}], "xbox": {"linked": true, "gamertag": "Steve"}, "worlds": []}';;
catalogue) echo '[{"version": "1.21.130.1", "urls": []}, {"version": "1.21.120.4", "urls": []}]';;
download)
    echo 'Downloading with up to 8 concurrent transfers.'
    echo '{"type": "download-progress", "phase": "downloading", "completedBytes": 50, "totalBytes": 200}'
    touch "$state/game";;
play)
    [ -e "$state/broken" ] && { echo '{"type": "failure", "class": "crash", "message": "It broke", "action": null, "detail": ""}'; echo 'more' >&2; exit 1; }
    while [ ! -e "$state/stopped" ]; do sleep 0.1; done
    exit 1;;
profile-create) echo '{"id": "new", "name": "'$3'", "prefixes": {}, "managed": true}';;
profile-remove) echo '{"id": "new", "name": "New"}';;
stop-game) touch "$state/stopped"; echo '{"stopped": ["mcsoda-x64"]}';;
*) echo "unknown" >&2; exit 2;;
esac
"#;

    fn stand_in(temp: &Path) -> (Blockintosh, PathBuf) {
        let blockintosh =
            Blockintosh::new(temp.join("Blockintosh.app"), &LauncherDirectories::new(temp.join("pandora").into()));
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
        let run = |task| {
            run_blocking(
                &Blockintosh::new(blockintosh.app.clone(), &directories),
                task,
                &directories,
                &modal_action,
            )
        };
        let play = || run_game(&Blockintosh::new(blockintosh.app.clone(), &directories), &directories);

        assert_eq!(blockintosh.step().unwrap().step, BedrockMacStep::SignIn);
        run(BedrockTask::SignIn).unwrap();
        assert_eq!(blockintosh.step().unwrap().step, BedrockMacStep::Download);
        assert!(play().is_err());
        run(BedrockTask::Download { version: None }).unwrap();
        modal_action.write_trackers(|trackers| assert_eq!(trackers.last().unwrap().get(), (50, 200)));

        let ready = blockintosh.step().unwrap();
        assert_eq!(
            (ready.step, ready.version.as_deref(), ready.account.as_deref()),
            (BedrockMacStep::Ready, Some("1.21.120.4"), Some("Steve"))
        );
        assert_eq!(ready.other_versions, [("1.21.90.3".into(), PathBuf::from("/games/a"))]);
        assert_eq!(ready.packs, Some(state.join("Users/Shared/games/com.mojang")));
        assert_eq!(blockintosh.versions().unwrap().update, Some("1.21.130.1".into()));

        std::fs::write(state.join("broken"), "").unwrap();
        assert_eq!(play(), Err("It broke".into()));
        std::fs::remove_file(state.join("broken")).unwrap();
        std::thread::scope(|scope| {
            let playing = scope.spawn(play);
            while PLAYING.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
            stop(&blockintosh).unwrap();
            assert_eq!(playing.join().unwrap(), Ok(()));
        });

        run(BedrockTask::NewSetup { name: "New".into() }).unwrap();
        run(BedrockTask::UseVersion {
            version: "1.21.90.3".into(),
        })
        .unwrap();
        let step = || Blockintosh::new(blockintosh.app.clone(), &directories).step().unwrap();
        assert_eq!((&*step().setup, step().version.as_deref()), ("new", Some("1.21.90.3")));
        run(BedrockTask::UseVersion {
            version: "1.21.120.4".into(),
        })
        .unwrap();
        assert_eq!(step().version.as_deref(), Some("1.21.120.4"));
        run(BedrockTask::RemoveSetup).unwrap();
        assert_eq!(&*step().setup, "default");

        let commands = std::fs::read_to_string(state.join("commands")).unwrap();
        assert!(commands.contains("new profile-remove\n"));
        assert!(commands.contains("default onboarding-login --expected-store-scope scope\n"));
        assert!(commands.contains("download --edition release --version latest --side-by-side\n"));
        assert!(commands.contains("play --game-dir /games/b\n"));
        assert_eq!(blockintosh.run(&["nonsense"], |_| {}), Err("unknown".into()));
    }
}
