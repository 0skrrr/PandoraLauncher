use std::{collections::BTreeSet, sync::Arc};

use enumset::{EnumSet, EnumSetType};
use serde::{Deserialize, Serialize};

use crate::instance::{
    InstanceJvmBinaryConfiguration, InstanceJvmFlagsConfiguration, InstanceLinuxWrapperConfiguration,
    InstanceMemoryConfiguration, InstanceWrapperCommandConfiguration, is_default_jvm_binary_configuration,
    is_default_jvm_flags_configuration, is_default_linux_wrapper_configuration, is_default_memory_configuration,
    is_default_wrapper_command_configuration,
};

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct BackendConfig {
    #[serde(
        default,
        skip_serializing_if = "is_default_sync_targets",
        deserialize_with = "try_deserialize_sync_targets"
    )]
    pub sync_targets: SyncTargets,
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub proxy: ProxyConfig,
    #[serde(
        default,
        deserialize_with = "crate::try_deserialize",
        skip_serializing_if = "is_default_memory_configuration"
    )]
    pub memory: Option<InstanceMemoryConfiguration>,
    #[serde(
        default,
        deserialize_with = "crate::try_deserialize",
        skip_serializing_if = "is_default_jvm_flags_configuration"
    )]
    pub jvm_flags: Option<InstanceJvmFlagsConfiguration>,
    #[serde(
        default,
        deserialize_with = "crate::try_deserialize",
        skip_serializing_if = "is_default_jvm_binary_configuration"
    )]
    pub jvm_binary: Option<InstanceJvmBinaryConfiguration>,
    #[serde(flatten)]
    pub launch_options: LaunchOptions,
    /// Back up an instance's worlds before its mods are updated.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub back_up_worlds: bool,
    /// Don't install new versions of Pandora before the user agreed. Not synced.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub ask_before_updating: bool,
    /// Sizing preset used on this computer (0 = off, 1-3 = preset). Not synced.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub sizing_preset: u8,
    /// Instances deleted on this computer, so they aren't restored from the backup folder again. Not synced.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub deleted_instances: BTreeSet<String>,
    /// Show on Discord which Minecraft version is running.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub discord_activity: bool,
    /// Cloud folder (e.g. in OneDrive) the synced folder is synced with while no game is running. Not synced.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub cloud_folder: Option<std::path::PathBuf>,
    /// Don't sync the skin library with the cloud folder. Not synced.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub skins_sync_off: bool,
    /// Don't sync the skins of the players the user met with the cloud folder. Not synced.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub skins_met_sync_off: bool,
}

/// How every instance on this computer is launched.
#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct LaunchOptions {
    /// Also for instances where it's off.
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub sandbox: bool,
    /// For instances without their own.
    #[serde(
        default,
        skip_serializing_if = "is_default_wrapper_command_configuration",
        deserialize_with = "crate::try_deserialize"
    )]
    pub wrapper_command: Option<InstanceWrapperCommandConfiguration>,
    /// For instances where none of these were changed.
    #[serde(
        default,
        skip_serializing_if = "is_default_linux_wrapper_configuration",
        deserialize_with = "crate::try_deserialize"
    )]
    pub linux_wrapper: Option<InstanceLinuxWrapperConfiguration>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub protocol: ProxyProtocol,
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub host: String,
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub port: u16,
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub auth_enabled: bool,
    #[serde(
        default,
        skip_serializing_if = "crate::skip_if_default",
        deserialize_with = "crate::try_deserialize"
    )]
    pub username: String,
}

impl ProxyConfig {
    pub fn to_url(&self, password: Option<&str>) -> Option<String> {
        if !self.enabled || self.host.is_empty() {
            return None;
        }

        let scheme = self.protocol.scheme();

        if self.auth_enabled && !self.username.is_empty() {
            let password = password.unwrap_or("");
            // URL-encode username and password to handle special characters
            let username = urlencoding::encode(&self.username);
            let password = urlencoding::encode(password);
            Some(format!("{}://{}:{}@{}:{}", scheme, username, password, self.host, self.port))
        } else {
            Some(format!("{}://{}:{}", scheme, self.host, self.port))
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum ProxyProtocol {
    #[default]
    Http,
    Https,
    Socks5,
}

impl ProxyProtocol {
    pub fn scheme(&self) -> &'static str {
        match self {
            ProxyProtocol::Http => "http",
            ProxyProtocol::Https => "https",
            ProxyProtocol::Socks5 => "socks5",
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            ProxyProtocol::Http => "HTTP",
            ProxyProtocol::Https => "HTTPS",
            ProxyProtocol::Socks5 => "SOCKS5",
        }
    }

    pub fn from_name(name: &str) -> Self {
        match name {
            "HTTP" => ProxyProtocol::Http,
            "HTTPS" => ProxyProtocol::Https,
            "SOCKS5" => ProxyProtocol::Socks5,
            _ => ProxyProtocol::Http,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct SyncTargets {
    pub files: BTreeSet<Arc<str>>,
    pub folders: BTreeSet<Arc<str>>,
}

fn is_default_sync_targets(sync_targets: &SyncTargets) -> bool {
    sync_targets.files.is_empty() && sync_targets.folders.is_empty()
}

fn try_deserialize_sync_targets<'de, D>(deserializer: D) -> Result<SyncTargets, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;

    // Migration from previous bitset
    if let serde_json::Value::Number(_) = value {
        let Ok(legacy) = EnumSet::<LegacySyncTarget>::deserialize(value) else {
            return Ok(SyncTargets::default());
        };

        let mut targets = SyncTargets::default();
        for legacy_target in legacy {
            let (name, file) = legacy_target.get_new_target();
            if file {
                targets.files.insert(name.into());
            } else {
                targets.folders.insert(name.into());
            }
        }
        return Ok(targets);
    }

    Ok(SyncTargets::deserialize(value).unwrap_or_default())
}

#[derive(Debug, enum_map::Enum, EnumSetType, strum::EnumIter)]
enum LegacySyncTarget {
    Options = 0,
    Servers = 1,
    Commands = 2,
    Hotbars = 13,
    Saves = 3,
    Config = 4,
    Screenshots = 5,
    Resourcepacks = 6,
    Shaderpacks = 7,
    Flashback = 8,
    DistantHorizons = 9,
    Voxy = 10,
    XaerosMinimap = 11,
    Bobby = 12,
    Litematic = 14,
}

impl LegacySyncTarget {
    pub fn get_new_target(self) -> (&'static str, bool) {
        match self {
            LegacySyncTarget::Options => ("options.txt", true),
            LegacySyncTarget::Servers => ("servers.dat", true),
            LegacySyncTarget::Commands => ("command_history.txt", true),
            LegacySyncTarget::Hotbars => ("hotbar.nbt", true),
            LegacySyncTarget::Saves => ("saves", false),
            LegacySyncTarget::Config => ("config", false),
            LegacySyncTarget::Screenshots => ("screenshots", false),
            LegacySyncTarget::Resourcepacks => ("resourcepacks", false),
            LegacySyncTarget::Shaderpacks => ("shaderpacks", false),
            LegacySyncTarget::Flashback => ("flashback", false),
            LegacySyncTarget::DistantHorizons => ("Distant_Horizons_server_data", false),
            LegacySyncTarget::Voxy => (".voxy", false),
            LegacySyncTarget::XaerosMinimap => ("xaero", false),
            LegacySyncTarget::Bobby => (".bobby", false),
            LegacySyncTarget::Litematic => ("schematics", false),
        }
    }
}
