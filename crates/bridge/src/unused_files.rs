//! Files that Pandora downloaded and that no instance uses.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnusedKind {
    /// Mods, resource packs and shaders from Modrinth and CurseForge.
    Downloads,
    /// Sounds, languages and the game itself, of Minecraft versions without an instance.
    Game,
    /// Java for Minecraft versions without an instance.
    Java,
    /// What was left behind by something that ended halfway.
    Temporary,
}

#[derive(Debug, Default, Clone)]
pub struct UnusedFiles {
    /// How many bytes there are of each kind, without the kinds that have none.
    pub sizes: Vec<(UnusedKind, u64)>,
    /// What the instances' Minecraft versions need couldn't be looked up, so game files and Java are left out.
    pub versions_unknown: bool,
}
