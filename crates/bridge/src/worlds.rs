use std::{path::PathBuf, sync::Arc};

/// Something to do with a world that changes files.
#[derive(Debug, Clone)]
pub enum WorldChange {
    BackUp,
    /// Puts a backup in place of the world.
    Restore {
        backup: Arc<str>,
    },
    DeleteBackup {
        backup: Arc<str>,
    },
    /// Backs up the world and removes the chunks where nobody spent time.
    Trim,
    AddDataPacks {
        files: Vec<PathBuf>,
    },
    /// Turns a data pack on if it's off, or else off.
    SwitchDataPack {
        name: Arc<str>,
    },
    DeleteDataPack {
        name: Arc<str>,
    },
}

#[derive(Debug, Clone)]
pub struct DataPack {
    /// The name of its file or folder.
    pub name: Arc<str>,
    pub state: DataPackState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataPackState {
    On,
    Off,
    /// Turned off with a command in the game, which is also the way to turn it on again.
    OffInGame,
}

/// What a world has besides the world itself.
#[derive(Debug, Clone, Default)]
pub struct WorldExtras {
    pub backups: Vec<WorldBackup>,
    pub data_packs: Vec<DataPack>,
}

#[derive(Debug, Clone)]
pub struct WorldBackup {
    pub filename: Arc<str>,
    pub date: String,
    pub size: u64,
}

/// What was found by reading all of a world's files.
#[derive(Debug, Clone, Default)]
pub struct WorldScan {
    pub size: u64,
    pub chunks: usize,
    /// Chunks where nobody spent time.
    pub unvisited: usize,
    pub unvisited_size: u64,
    /// The mods whose blocks, items and creatures are in the world, by id.
    pub mods: Vec<NeededMod>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NeededMod {
    pub id: String,
    /// Its name, if the instance has it.
    pub installed: Option<Arc<str>>,
}
