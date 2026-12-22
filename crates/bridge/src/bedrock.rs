use std::{path::PathBuf, sync::Arc};

use schema::unique_bytes::UniqueBytes;

/// The Bedrock Edition of this computer.
#[derive(Debug, Clone, Default)]
pub struct Bedrock {
    pub game: BedrockGame,
    pub packs: Vec<BedrockPack>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum BedrockGame {
    /// Minecraft for Windows, with the folder that its packs are in.
    Windows { folder: PathBuf },
    /// A Mac, where Blockintosh runs Minecraft for Windows.
    Mac(BedrockMac),
    /// It's not on this computer, but could be.
    Missing,
    /// There's no Bedrock Edition for this system.
    #[default]
    Unavailable,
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
    /// Other versions, and the folders that they're in.
    pub old_versions: Vec<(Arc<str>, PathBuf)>,
    /// The folder with the packs, once there is one.
    pub packs: Option<PathBuf>,
    /// Whether the game is starting or open.
    pub running: bool,
    /// Whether a `BedrockTask` is running.
    pub busy: bool,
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

/// Something that Blockintosh does on a Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BedrockTask {
    /// Downloads Blockintosh.
    SetUp,
    /// Also agrees to the license of Rosetta.
    InstallRosetta,
    SignIn,
    /// The newest version if there's no `version`.
    Download { version: Option<Arc<str>> },
    DeleteVersion { folder: PathBuf },
    Play,
    Stop,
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
