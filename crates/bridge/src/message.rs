use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicU8},
};

use schema::{
    backend_config::{BackendConfig, LaunchOptions, ProxyConfig},
    instance::{
        InstanceConfiguration, InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration,
        InstanceLinuxWrapperConfiguration, InstanceMemoryConfiguration, InstanceSystemLibrariesConfiguration,
        InstanceWrapperCommandConfiguration, UpdateChannel,
    },
    loader::Loader,
    minecraft_profile::{MinecraftProfileCape, SkinVariant},
    pandora_update::UpdatePrompt,
    quickplay::QuickplayPreset,
    unique_bytes::UniqueBytes,
};
use ustr::Ustr;
use uuid::Uuid;

use crate::{
    account::Account,
    game_output::GameOutputLogLevel,
    import::{ImportFromOtherLauncherJob, OtherLauncher},
    install::ContentInstall,
    instance::{
        ContentFolder, InstanceContentID, InstanceContentSummary, InstanceID, InstancePlaytime,
        InstanceScreenshotSummary, InstanceServerSummary, InstanceStatus, InstanceWorldSummary,
    },
    manual_download::ManualCurseforgeDownloadRequest,
    meta::{MetadataRequest, MetadataResult},
    modal_action::ModalAction,
    notify_signal::KeepAliveNotifySignalHandle,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Zip,
    Modrinth,
    Curseforge,
    /// The mods that a server needs and their settings.
    Server,
}

#[derive(Debug, Clone)]
pub struct ExportModrinthOptions {
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub summary: Option<Arc<str>>,
}

#[derive(Debug, Clone)]
pub struct ExportCurseforgeOptions {
    pub name: Arc<str>,
    pub version: Arc<str>,
    pub author: Option<Arc<str>>,
    pub recommended_ram: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub include_saves: bool,
    pub include_mods: bool,
    pub include_resourcepacks: bool,
    pub include_shaders: bool,
    pub include_configs: bool,
    pub include_screenshots: bool,
    pub include_backups: bool,
    pub include_logs: bool,
    pub include_cache: bool,
    pub include_synced: bool,
    /// Leaves out everything in `.minecraft` that isn't in one of these folders.
    pub only_folders: Option<&'static [&'static str]>,
    pub modrinth: ExportModrinthOptions,
    pub curseforge: ExportCurseforgeOptions,
}

pub enum MessageToBackend {
    RequestMetadata {
        request: MetadataRequest,
        force_reload: bool,
    },
    CreateInstance {
        name: Ustr,
        version: Ustr,
        loader: Loader,
        icon: Option<EmbeddedOrRaw>,
    },
    DeleteInstance {
        id: InstanceID,
    },
    DuplicateInstance {
        id: InstanceID,
        name: Ustr,
        modal_action: ModalAction,
    },
    ExportInstance {
        id: InstanceID,
        format: ExportFormat,
        options: ExportOptions,
        output: PathBuf,
        modal_action: ModalAction,
    },
    RenameInstance {
        id: InstanceID,
        name: Ustr,
    },
    SetInstanceMinecraftVersion {
        id: InstanceID,
        version: Ustr,
    },
    SetInstanceLoader {
        id: InstanceID,
        loader: Loader,
    },
    SetInstanceUpdateChannel {
        id: InstanceID,
        update_channel: UpdateChannel,
    },
    SetInstancePreferredAccount {
        id: InstanceID,
        account: Option<Uuid>,
    },
    SetInstancePreferredLoaderVersion {
        id: InstanceID,
        loader_version: Option<&'static str>,
    },
    SetInstanceDisableFileSyncing {
        id: InstanceID,
        disable_file_syncing: bool,
    },
    SetDiscordActivity {
        on: bool,
    },
    /// The skins of players the game showed, newest first.
    FindSkinsMet {
        channel: tokio::sync::oneshot::Sender<Vec<crate::skins_met::SkinMet>>,
    },
    /// Looks up whose skins they are, with the names in the logs of every instance.
    FindSkinNames {
        channel: tokio::sync::oneshot::Sender<Vec<crate::skins_met::SkinMet>>,
        modal_action: ModalAction,
    },
    /// Looks for files that Pandora downloaded and that no instance uses.
    FindUnusedFiles {
        channel: tokio::sync::oneshot::Sender<crate::unused_files::UnusedFiles>,
    },
    /// Answers with how many bytes were deleted, or `None` if a game is running.
    DeleteUnusedFiles {
        kinds: Vec<crate::unused_files::UnusedKind>,
        channel: tokio::sync::oneshot::Sender<Option<u64>>,
    },
    /// Looks for everything that can be saved as a zip file.
    FindData {
        channel: tokio::sync::oneshot::Sender<crate::data_export::DataFound>,
    },
    /// Saves all data of these kinds as a zip file in `folder`. Answers with the file, or `None` if there is none.
    ExportData {
        kinds: Vec<crate::data_export::DataKind>,
        folder: std::path::PathBuf,
        modal_action: ModalAction,
        channel: tokio::sync::oneshot::Sender<Option<std::path::PathBuf>>,
    },
    /// Turns the sync of one file or folder on or off for one instance.
    SetInstanceSync {
        id: InstanceID,
        target: Arc<str>,
        on: bool,
    },
    /// Whether new instances take their settings from this one.
    SetDefaultInstance {
        id: InstanceID,
        value: bool,
    },
    SetInstanceHideStarterTips {
        id: InstanceID,
        hide_starter_tips: bool,
    },
    SetInstanceSandboxing {
        id: InstanceID,
        sandbox: bool,
    },
    SetInstanceMemory {
        id: InstanceID,
        memory: InstanceMemoryConfiguration,
    },
    SetInstanceWrapperCommand {
        id: InstanceID,
        wrapper_command: InstanceWrapperCommandConfiguration,
    },
    SetInstanceJvmFlags {
        id: InstanceID,
        jvm_flags: InstanceJvmFlagsConfiguration,
    },
    SetInstanceJvmBinary {
        id: InstanceID,
        jvm_binary: InstanceJvmBinaryConfiguration,
    },
    SetInstanceLinuxWrapper {
        id: InstanceID,
        linux_wrapper: InstanceLinuxWrapperConfiguration,
    },
    SetInstanceSystemLibraries {
        id: InstanceID,
        system_libraries: InstanceSystemLibrariesConfiguration,
    },
    SetInstanceIcon {
        id: InstanceID,
        icon: Option<EmbeddedOrRaw>,
    },
    KillInstance {
        id: InstanceID,
    },
    StartInstanceByName {
        name: String,
        quick_play: Option<QuickPlayLaunch>,
    },
    StartInstance {
        id: InstanceID,
        /// Instead of the account that the instance uses.
        account: Option<Uuid>,
        quick_play: Option<QuickPlayLaunch>,
        live_game_output: Option<tokio::sync::oneshot::Sender<tokio::sync::mpsc::UnboundedReceiver<GameOutputMsg>>>,
        modal_action: ModalAction,
    },
    StartQuickplayInstance {
        preset: QuickplayPreset,
        minecraft_version: Ustr,
        quick_play: Option<QuickPlayLaunch>,
        live_game_output: Option<tokio::sync::oneshot::Sender<tokio::sync::mpsc::UnboundedReceiver<GameOutputMsg>>>,
        modal_action: ModalAction,
    },
    RequestLoadWorlds {
        id: InstanceID,
    },
    RequestLoadServers {
        id: InstanceID,
    },
    RequestLoadScreenshots {
        id: InstanceID,
    },
    DeleteScreenshots {
        id: InstanceID,
        path: Arc<Path>,
    },
    ReorderServers {
        id: InstanceID,
        from_index: usize,
        to_index: usize,
    },
    RequestLoadContentFolder {
        id: InstanceID,
        content_folder: ContentFolder,
    },
    SetContentEnabled {
        id: InstanceID,
        content_ids: Vec<InstanceContentID>,
        enabled: bool,
    },
    /// Uses this version of a mod on this computer, instead of the other versions in the instance.
    UseModVersion {
        id: InstanceID,
        content_id: InstanceContentID,
    },
    /// Downloads and uses the versions in `fix` on this computer. The old versions stay.
    UseVersionFix {
        id: InstanceID,
        fix: crate::version_fix::VersionFix,
        modal_action: ModalAction,
    },
    SetContentChildEnabled {
        id: InstanceID,
        content_id: InstanceContentID,
        child_id: Option<Arc<str>>,
        child_name: Option<Arc<str>>,
        child_filename: Arc<str>,
        disabled_default: bool,
        enabled: bool,
    },
    DownloadContentChildren {
        id: InstanceID,
        content_id: InstanceContentID,
        modal_action: ModalAction,
    },
    DeleteContent {
        id: InstanceID,
        content_ids: Vec<InstanceContentID>,
    },
    InstallContent {
        content: ContentInstall,
        modal_action: ModalAction,
    },
    CreateInstanceFromFile {
        file: PathBuf,
        modal_action: ModalAction,
    },
    DownloadAllMetadata,
    UpdateCheck {
        instance: InstanceID,
        modal_action: ModalAction,
    },
    UpdateContent {
        instance: InstanceID,
        content_ids: Vec<InstanceContentID>,
        modal_action: ModalAction,
    },
    UnzipModpack {
        id: InstanceID,
        content_id: InstanceContentID,
        modal_action: ModalAction,
    },
    Sleep5s,
    ReadLog {
        path: Arc<Path>,
        send: tokio::sync::mpsc::Sender<Arc<str>>,
    },
    GetLogFiles {
        instance: InstanceID,
        channel: tokio::sync::oneshot::Sender<LogFiles>,
    },
    GetImportFromOtherLauncherJob {
        channel: tokio::sync::oneshot::Sender<Option<ImportFromOtherLauncherJob>>,
        launcher: OtherLauncher,
        path: Arc<Path>,
    },
    GetSyncState {
        channel: tokio::sync::oneshot::Sender<SyncState>,
    },
    GetBackendConfiguration {
        channel: tokio::sync::oneshot::Sender<BackendConfig>,
    },
    SetLaunchDefaults {
        memory: Option<InstanceMemoryConfiguration>,
        jvm_flags: Option<InstanceJvmFlagsConfiguration>,
        jvm_binary: Option<InstanceJvmBinaryConfiguration>,
    },
    SetLaunchOptions {
        options: LaunchOptions,
    },
    SetBackUpWorlds {
        on: bool,
    },
    SetAskBeforeUpdating {
        on: bool,
    },
    SetSizingPreset {
        preset: u8,
    },
    SetSyncing {
        target: Arc<str>,
        is_file: bool,
        value: bool,
    },
    /// Syncs the skin library, or the skins the user met, with other computers.
    SetSkinSync {
        met: bool,
        value: bool,
    },
    /// Removes a custom file or folder that is off from the list.
    ForgetCustomSync {
        target: Arc<str>,
        is_file: bool,
    },
    CleanupOldLogFiles {
        instance: InstanceID,
    },
    UploadLogFile {
        path: Arc<Path>,
        modal_action: ModalAction,
    },
    AddNewAccount {
        modal_action: ModalAction,
    },
    AddOfflineAccount {
        name: Arc<str>,
        uuid: Uuid,
    },
    SelectAccount {
        uuid: Uuid,
    },
    DeleteAccount {
        uuid: Uuid,
    },
    ReorderAccounts {
        from_index: usize,
        delta: isize,
    },
    SetProxyConfiguration {
        config: ProxyConfig,
    },
    SetProxyPassword {
        password: String,
    },
    CreateInstanceShortcut {
        id: InstanceID,
        path: PathBuf,
    },
    RelocateInstance {
        id: InstanceID,
        path: PathBuf,
    },
    InstallUpdate {
        update: UpdatePrompt,
        modal_action: ModalAction,
    },
    ImportFromOtherLauncher {
        launcher: OtherLauncher,
        import_job: ImportFromOtherLauncherJob,
        modal_action: ModalAction,
    },
    GetAccountSkin {
        account: Uuid,
        result: tokio::sync::oneshot::Sender<AccountSkinResult>,
    },
    SetAccountSkin {
        account: Uuid,
        skin: UniqueBytes,
        variant: SkinVariant,
    },
    GetAccountCapes {
        account: Uuid,
        result: tokio::sync::oneshot::Sender<AccountCapesResult>,
    },
    SetAccountCape {
        account: Uuid,
        cape: Option<Uuid>,
    },
    RequestSkinLibrary,
    RemoveFromSkinLibrary {
        skin: UniqueBytes,
    },
    AddToSkinLibrary {
        source: UrlOrFile,
    },
    CopyPlayerSkin {
        username: Arc<str>,
    },
    /// Saves a skin from the skin editor to the library. `replace` is the file it was saved to before.
    SaveEditedSkin {
        name: Arc<str>,
        png: Arc<[u8]>,
        replace: Option<Arc<str>>,
        channel: tokio::sync::oneshot::Sender<Result<crate::skin_parts::SavedSkin, Arc<str>>>,
    },
    /// Changes the skin parts, if there's a change, and sends them all.
    SkinParts {
        change: Option<crate::skin_parts::SkinPartChange>,
        channel: tokio::sync::oneshot::Sender<Vec<crate::skin_parts::SkinPart>>,
    },
    Login {
        account: Uuid,
        modal_action: ModalAction,
    },
    Quit,
    MoveInstanceToGroup {
        instance_id: InstanceID,
        group: Arc<str>,
    },
    SetLauncherRootFolder(std::path::PathBuf),
    SetSyncedFolder(std::path::PathBuf),
    /// Sets the folder instances are synced with other computers through, and syncs with it.
    SetInstanceSyncFolder(std::path::PathBuf),
    SyncInstances,
    /// Starts looking for the mod that breaks an instance.
    StartModSearch {
        id: InstanceID,
    },
    AnswerModSearch {
        id: InstanceID,
        still_broken: bool,
    },
    StopModSearch {
        id: InstanceID,
    },
    UndoLastUpdate {
        id: InstanceID,
    },
    /// Answered with `ModGroupsChanged`.
    LoadModGroups {
        id: InstanceID,
    },
    SetModGroups {
        id: InstanceID,
        groups: Vec<schema::mod_groups::ModGroup>,
    },
    /// Answers `None` if there's no Minecraft in the folder.
    FindMinecraftFolder {
        path: Arc<Path>,
        channel: tokio::sync::oneshot::Sender<Option<crate::folder_import::FoundFolder>>,
    },
    /// Copies a Minecraft folder into a new instance.
    ImportMinecraftFolder {
        folder: crate::folder_import::FoundFolder,
        modal_action: ModalAction,
    },
    LoadBedrock {
        channel: tokio::sync::oneshot::Sender<crate::bedrock::Bedrock>,
    },
    /// Answers the versions that can be downloaded on a Mac.
    FindBedrockVersions {
        channel: tokio::sync::oneshot::Sender<crate::bedrock::BedrockVersions>,
    },
    /// Answers when the task is finished. For `Play` that's when the game is closed.
    RunBedrockTask {
        task: crate::bedrock::BedrockTask,
        modal_action: ModalAction,
        channel: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Adds the packs in these `.mcpack` and `.mcaddon` files, and on a Mac also worlds.
    AddBedrockPacks {
        files: Vec<PathBuf>,
        channel: tokio::sync::oneshot::Sender<Result<crate::bedrock::BedrockInstalled, String>>,
    },
    /// Downloads an add-on or world with what it needs, and adds the packs in it.
    InstallBedrockFile {
        file: Box<schema::curseforge::CurseforgeFile>,
        modal_action: ModalAction,
        channel: tokio::sync::oneshot::Sender<Result<crate::bedrock::BedrockInstalled, String>>,
    },
    ChangeBedrockWorld {
        path: Arc<str>,
        change: crate::bedrock::BedrockWorldChange,
        channel: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Sets what Bedrock's worlds and packs are synced with, and syncs.
    SetBedrockSync {
        with: crate::bedrock::BedrockSyncWith,
        channel: tokio::sync::oneshot::Sender<()>,
    },
    SyncBedrock {
        channel: tokio::sync::oneshot::Sender<()>,
    },
    /// Moves a pack to Recently deleted.
    DeleteBedrockPack {
        path: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    LoadSharedPack {
        id: InstanceID,
        channel: tokio::sync::oneshot::Sender<crate::shared_pack::SharedPack>,
    },
    /// Makes an instance that gets the pack at `source`, a link or a file, and its new versions.
    FollowSharedPack {
        source: Arc<str>,
        modal_action: ModalAction,
    },
    UpdateSharedPack {
        id: InstanceID,
        modal_action: ModalAction,
    },
    UnfollowSharedPack {
        id: InstanceID,
    },
    /// Saves the instance as a pack that others can follow.
    ShareInstance {
        id: InstanceID,
        to: PathBuf,
        modal_action: ModalAction,
    },
    /// Changes the text of a file, unless it's no longer `old`. The path is relative to `.minecraft`.
    SaveInstanceFile {
        id: InstanceID,
        path: crate::safe_path::SafePath,
        old: String,
        new: String,
        /// Copy the old file to Recently deleted.
        keep_old: bool,
        channel: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Moves a file to Recently deleted. The path is relative to `.minecraft`.
    DeleteInstanceFile {
        id: InstanceID,
        path: crate::safe_path::SafePath,
        channel: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Moves a screenshot to Recently deleted.
    DeleteScreenshot {
        id: InstanceID,
        filename: Arc<str>,
        channel: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    LoadWorldExtras {
        id: InstanceID,
        world: crate::safe_path::SafePath,
        channel: tokio::sync::oneshot::Sender<crate::worlds::WorldExtras>,
    },
    /// Stops when the other end of `channel` is dropped.
    ScanWorld {
        id: InstanceID,
        world: crate::safe_path::SafePath,
        channel: tokio::sync::oneshot::Sender<Result<crate::worlds::WorldScan, String>>,
    },
    ChangeWorld {
        id: InstanceID,
        world: crate::safe_path::SafePath,
        change: crate::worlds::WorldChange,
        channel: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Looks up what is in a pasted list. The answer is an error message if that fails.
    FindListedContent {
        id: InstanceID,
        text: String,
        channel: tokio::sync::oneshot::Sender<Result<crate::mod_list::FoundList, String>>,
    },
    RemoveUnusedMods {
        id: InstanceID,
        files: Vec<Arc<str>>,
    },
    /// Asks which files are new versions of what the instance has. Answered with `OldVersionsFound`.
    FindOldVersions {
        content: ContentInstall,
    },
    /// Looks for what files are on Modrinth and CurseForge, by `query` instead of their own names if set.
    FindOnlineMatches {
        id: InstanceID,
        content_ids: Vec<InstanceContentID>,
        query: Option<Arc<str>>,
        channel: tokio::sync::oneshot::Sender<crate::online_match::FoundMatches>,
    },
    /// Links files to what they are online, or undoes that.
    LinkContent {
        links: Vec<crate::online_match::ContentLink>,
    },
    /// Moves an entry of the Recently deleted folder back into the instances folder.
    RestoreDeletedInstance {
        entry: Arc<str>,
    },
}

#[derive(Debug)]
pub enum MessageToFrontend {
    InstanceAdded {
        id: InstanceID,
        name: Ustr,
        icon: Option<UniqueBytes>,
        root_path: Arc<Path>,
        dot_minecraft_folder: Arc<Path>,
        configuration: InstanceConfiguration,
        playtime: InstancePlaytime,
        worlds_state: BridgeDataLoadState,
        servers_state: BridgeDataLoadState,
        screenshots_state: BridgeDataLoadState,
        content_states: enum_map::EnumMap<ContentFolder, BridgeDataLoadState>,
    },
    InstanceRemoved {
        id: InstanceID,
    },
    InstanceModified {
        id: InstanceID,
        name: Ustr,
        icon: Option<UniqueBytes>,
        root_path: Arc<Path>,
        dot_minecraft_folder: Arc<Path>,
        configuration: InstanceConfiguration,
        playtime: InstancePlaytime,
        status: InstanceStatus,
    },
    InstanceCrashed {
        id: InstanceID,
        report: crate::crash::CrashReport,
    },
    /// The result for a crash with `finds_versions`.
    VersionFixesFound {
        id: InstanceID,
        fixes: crate::version_fix::VersionFixes,
    },
    ModSearchUpdated {
        id: InstanceID,
        status: Option<crate::mod_search::ModSearchStatus>,
    },
    /// Deleting a mod left these without a mod that needs them.
    UnusedModsFound {
        id: InstanceID,
        mods: Vec<crate::dependencies::UnusedMod>,
    },
    ModGroupsChanged {
        id: InstanceID,
        groups: Vec<schema::mod_groups::ModGroup>,
    },
    OldVersionsFound {
        content: ContentInstall,
        /// For each file in `content`.
        old_versions: Vec<Option<crate::local_file::OldVersion>>,
    },
    LastUpdateChanged {
        id: InstanceID,
        last_update: Option<crate::undo_update::LastUpdate>,
    },
    InstancePlaytimeUpdated {
        id: InstanceID,
        playtime: InstancePlaytime,
    },
    InstanceWorldsUpdated {
        id: InstanceID,
        worlds: Arc<[InstanceWorldSummary]>,
    },
    InstanceServersUpdated {
        id: InstanceID,
        servers: Arc<[InstanceServerSummary]>,
    },
    InstanceScreenshotsUpdated {
        id: InstanceID,
        screenshots: Arc<[InstanceScreenshotSummary]>,
    },
    InstanceContentUpdated {
        id: InstanceID,
        content_folder: ContentFolder,
        content: Arc<[InstanceContentSummary]>,
    },
    AddNotification {
        notification_type: BridgeNotificationType,
        message: Arc<str>,
    },
    AccountsUpdated {
        accounts: Arc<[Account]>,
        selected_account: Option<Uuid>,
    },
    Refresh,
    Quit,
    CloseModal,
    MoveInstanceToTop {
        id: InstanceID,
    },
    MetadataResult {
        request: MetadataRequest,
        result: Result<MetadataResult, Arc<str>>,
        keep_alive_handle: Option<KeepAliveNotifySignalHandle>,
    },
    SkinLibraryUpdated {
        skin_library: SkinLibrary,
    },
    UpdateAvailable {
        update: UpdatePrompt,
    },
    /// The new version is at `path`, but this one keeps running until it's restarted.
    UpdateInstalled {
        path: PathBuf,
    },
    OpenOrFocusMainWindow,
    ManualCurseforgeDownloadsRequired {
        request: ManualCurseforgeDownloadRequest,
    },
    RootFolderChanged {
        new_path: Arc<Path>,
    },
}

#[derive(Debug, Default)]
pub struct LogFiles {
    pub paths: Vec<Arc<Path>>,
    pub total_gzipped_size: usize,
}

#[derive(Debug)]
pub struct SyncTargetState {
    pub enabled: bool,
    pub is_file: bool,
    pub sync_count: usize,
    pub cannot_sync_count: usize,
    pub cannot_sync_instances: Vec<Arc<str>>,
}

#[derive(Debug)]
pub struct SyncState {
    pub sync_folder: Arc<Path>,
    pub targets: BTreeMap<Arc<str>, SyncTargetState>,
    pub total_count: usize,
    pub sizing_preset: u8,
    pub skins: SkinSyncState,
    pub skins_met: SkinSyncState,
    /// Whether there is a cloud folder. Without one, nothing reaches other computers.
    pub has_cloud_folder: bool,
    pub last_sync: Option<std::time::SystemTime>,
}

#[derive(Debug, Default)]
pub struct SkinSyncState {
    pub enabled: bool,
    /// How many of the skins were in the cloud folder after the last sync.
    pub synced: usize,
    pub total: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeNotificationType {
    Success,
    Info,
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct BridgeDataLoadState(Arc<AtomicU8>);

impl Default for BridgeDataLoadState {
    fn default() -> Self {
        Self(Arc::new(AtomicU8::new(BridgeDataLoadState::UNLOADED)))
    }
}

impl BridgeDataLoadState {
    const LOADING: u8 = 1;
    const OBSERVED: u8 = 2;
    const DIRTY: u8 = 4;
    const UNLOADED: u8 = !Self::LOADING;

    pub fn should_load(&self) -> bool {
        // Must be observed and dirty, but not loading
        let value = self.0.load(std::sync::atomic::Ordering::Acquire);
        (value == Self::OBSERVED | Self::DIRTY) || (value == Self::UNLOADED)
    }

    pub fn is_not_unloaded(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire) != Self::UNLOADED
    }

    pub fn set_observed(&self) {
        self.0.fetch_or(Self::OBSERVED, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn set_dirty(&self) {
        self.0.fetch_or(Self::DIRTY, std::sync::atomic::Ordering::AcqRel);
    }

    pub fn load_started(&self) {
        self.0.store(Self::LOADING, std::sync::atomic::Ordering::Release);
    }

    pub fn load_finished(&self) {
        self.0.fetch_and(!Self::LOADING, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickPlayLaunch {
    Singleplayer(OsString),
    Multiplayer(OsString),
    Realms(OsString),
}

#[derive(Debug, Clone)]
pub enum EmbeddedOrRaw {
    Embedded(Arc<str>),
    Raw(UniqueBytes),
}

#[derive(Debug, Clone)]
pub enum AccountSkinResult {
    Success {
        skin: Option<UniqueBytes>,
        variant: SkinVariant,
    },
    NeedsLogin,
    UnableToLoadSkin,
}

#[derive(Debug, Clone)]
pub enum AccountCapesResult {
    Success {
        capes: Vec<MinecraftProfileCape>,
    },
    NeedsLogin,
}

#[derive(Clone, Debug)]
pub struct SkinLibrary {
    pub state: BridgeDataLoadState,
    pub skins: Arc<[UniqueBytes]>,
    pub folder: Arc<Path>,
}

pub enum UrlOrFile {
    Url { url: Arc<str> },
    File { path: PathBuf },
}

pub struct GameOutputMsg {
    pub time: i64,
    pub level: GameOutputLogLevel,
    pub text: Arc<[Arc<str>]>,
}
