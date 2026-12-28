//! What the crash helper found out about a game that crashed.

use std::{path::Path, sync::Arc};

/// A mod as named in a log. The name is missing when the log only has the mod's id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashMod {
    pub id: Arc<str>,
    pub name: Option<Arc<str>>,
}

/// Something that likely caused the crash, most certain first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrashCause {
    OutOfMemory,
    /// The game or a mod needs a newer Java than the one it ran with.
    JavaTooOld {
        needs: u32,
        has: u32,
    },
    MissingMod {
        by: CrashMod,
        needs: CrashMod,
    },
    /// `by` needs another version of `needs`, which can also be Minecraft, Java or the mod loader.
    /// `range` is the version it needs, in the mod loader's words.
    WrongVersion {
        by: CrashMod,
        needs: CrashMod,
        range: Arc<str>,
        has: Arc<str>,
    },
    /// `a` doesn't work with `b` in the versions in `range`, in the mod loader's words. The versions
    /// that are installed are empty if the log doesn't have them.
    Incompatible {
        a: CrashMod,
        b: CrashMod,
        a_version: Arc<str>,
        b_version: Arc<str>,
        range: Arc<str>,
    },
    /// The same mod is in more than one file.
    Duplicate {
        id: Arc<str>,
        files: Vec<Arc<str>>,
    },
    BrokenFile {
        file: Arc<str>,
    },
    /// The mod crashed while it was starting.
    ModFailed(CrashMod),
    /// The mod shows up in the crash, which doesn't prove it caused it.
    ModInvolved(CrashMod),
    GraphicsDriver,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeakGraphics {
    pub used: Arc<str>,
    pub better: Arc<str>,
}

#[derive(Debug, Clone)]
pub struct CrashReport {
    /// Empty if no known cause was found.
    pub causes: Vec<CrashCause>,
    /// What the game was doing, and the error, from the crash report.
    pub description: Option<Arc<str>>,
    /// The most useful file to look at: the crash report if there is one, or else the log.
    pub file: Option<Arc<Path>>,
    /// The most memory the game could use, in MB, if that is set.
    pub memory_max: Option<u32>,
    /// Set if the game ran on the graphics chip in the processor of a computer that has a graphics card.
    pub weak_graphics: Option<WeakGraphics>,
    /// Whether Pandora looks for versions of the mods that work together. The result comes later.
    pub finds_versions: bool,
}
