use std::{path::PathBuf, sync::Arc};

use schema::unique_bytes::UniqueBytes;

use crate::worlds::WorldBackup;

/// The Bedrock Edition of this computer.
#[derive(Debug, Clone, Default)]
pub struct Bedrock {
    pub game: BedrockGame,
    pub packs: Vec<BedrockPack>,
    /// The one that was played last comes first.
    pub worlds: Vec<BedrockWorld>,
    /// The folder with the worlds of the player who played last, or else the one with the packs.
    pub folder: Option<PathBuf>,
    /// The folder that worlds and packs are synced with, such as one in OneDrive.
    pub sync_folder: Option<PathBuf>,
    /// Whether Pandora knows a folder for that itself.
    pub can_sync_automatically: bool,
    /// How long it was played from Pandora.
    pub seconds_played: u64,
}

/// What worlds and packs are synced with.
#[derive(Debug, Clone)]
pub enum BedrockSyncWith {
    /// A folder next to the cloud folder of Java Edition, if there is one. That's the default.
    Automatic,
    Folder(PathBuf),
    Nothing,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BedrockGame {
    /// Minecraft for Windows, with the folder that its packs are in.
    Windows {
        folder: PathBuf,
        running: bool,
    },
    /// A Mac, where Blockintosh runs Minecraft for Windows.
    Mac(BedrockMac),
    /// It's not on this computer, but could be.
    Missing,
    /// There's no Bedrock Edition for this system.
    #[default]
    Unavailable,
}

impl BedrockGame {
    /// Whether the game is starting or open.
    pub fn is_running(&self) -> bool {
        match self {
            Self::Windows { running, .. } => *running,
            Self::Mac(mac) => mac.running,
            Self::Missing | Self::Unavailable => false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BedrockMac {
    /// Blockintosh, which does the work.
    pub app: Option<PathBuf>,
    pub step: BedrockMacStep,
    /// The name of the player.
    pub account: Option<Arc<str>>,
    /// The version that Play starts.
    pub version: Option<Arc<str>>,
    /// Other versions on this Mac, and the folders that they're in.
    pub other_versions: Vec<(Arc<str>, PathBuf)>,
    /// Every setup has its own worlds, packs and options.
    pub setups: Vec<BedrockSetup>,
    /// The id of the setup that's used.
    pub setup: Arc<str>,
    /// The folder with the packs, once there is one.
    pub packs: Option<PathBuf>,
    /// Whether the game is starting or open.
    pub running: bool,
    /// Whether a `BedrockTask` is running.
    pub busy: bool,
}

/// Like an instance of Java Edition. Blockintosh calls it a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockSetup {
    pub id: Arc<str>,
    pub name: Arc<str>,
}

impl BedrockSetup {
    /// The first one, which can't be renamed or removed. It's the one that is synced.
    pub const DEFAULT: &str = "default";
}

/// What has to be done next until the game can start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BedrockMacStep {
    #[default]
    SetUp,
    Rosetta,
    SignIn,
    Download,
    Ready,
    /// Blockintosh doesn't work, with the reason.
    Failed(Arc<str>),
}

/// Something that takes a while. On Windows there's only `Play`, on a Mac Blockintosh does all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BedrockTask {
    /// Downloads Blockintosh.
    SetUp,
    /// Also agrees to the license of Rosetta.
    InstallRosetta,
    SignIn,
    /// The newest version if there's no `version`.
    Download {
        version: Option<Arc<str>>,
    },
    DeleteVersion {
        folder: PathBuf,
    },
    /// Makes Play start this version in the setup that's used.
    UseVersion {
        version: Arc<str>,
    },
    /// Makes a setup, and uses it.
    NewSetup {
        name: Arc<str>,
    },
    /// Copies the setup that's used with its worlds and packs, and uses the copy.
    CopySetup {
        name: Arc<str>,
    },
    UseSetup {
        id: Arc<str>,
    },
    /// These are about the setup that's used.
    RenameSetup {
        name: Arc<str>,
    },
    RemoveSetup,
    /// Also syncs before the game starts and after it closes.
    Play,
    Stop,
}

/// The versions that can be downloaded on a Mac, the newest first.
#[derive(Debug, Clone, Default)]
pub struct BedrockVersions {
    pub all: Vec<Arc<str>>,
    /// The newest one, if it isn't on this Mac.
    pub update: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
pub struct BedrockWorld {
    /// Where it is in the folder of the game.
    pub path: Arc<str>,
    pub name: Arc<str>,
    pub icon: Option<UniqueBytes>,
    /// When it was played last, in seconds since the Unix epoch.
    pub played: i64,
    pub size: u64,
    pub backups: Vec<WorldBackup>,
}

/// Something to do with a world.
#[derive(Debug, Clone)]
pub enum BedrockWorldChange {
    BackUp,
    /// Puts a backup in place of the world.
    Restore {
        backup: Arc<str>,
    },
    DeleteBackup {
        backup: Arc<str>,
    },
    Rename {
        name: Arc<str>,
    },
    Copy,
    /// Writes a `.mcworld` file, which the game can open on every device.
    Export {
        to: PathBuf,
    },
    /// Moves it to Recently deleted.
    Delete,
}

#[derive(Debug, Clone)]
pub struct BedrockPack {
    /// Where it is in the folder of the game.
    pub path: Arc<str>,
    pub kind: BedrockPackKind,
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub icon: Option<UniqueBytes>,
    pub size: u64,
}

/// What became of files that were added.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BedrockInstalled {
    /// How many packs were added.
    pub packs: usize,
    /// How many worlds and other files were added.
    pub others: usize,
    /// The files that the game has to open itself.
    pub to_open: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BedrockPackKind {
    Behavior,
    Resources,
    Skins,
}

impl BedrockPackKind {
    pub const ALL: [Self; 3] = [Self::Behavior, Self::Resources, Self::Skins];

    pub fn folder(self) -> &'static str {
        match self {
            Self::Behavior => "behavior_packs",
            Self::Resources => "resource_packs",
            Self::Skins => "skin_packs",
        }
    }
}
