use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::domain::{ExeName, HotkeyChord, HotkeyKey, HotkeyModifier};

pub(super) const SCHEMA_VERSION: i64 = 1;
pub const MAX_ALLOWED_ITEMS: u32 = 100_000;
pub const MAX_ALLOWED_IMAGE_MB: u32 = 500;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    schema_version: i64,
    #[serde(with = "hotkey")]
    pub hotkey: HotkeyChord,
    pub history: HistoryConfig,
    pub appearance: AppearanceConfig,
    pub privacy: PrivacyConfig,
    pub system: SystemConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            hotkey: HotkeyChord::default_win_v(),
            history: HistoryConfig::default(),
            appearance: AppearanceConfig {
                theme: ThemeMode::Dark,
                backdrop: BackdropMode::Mica,
            },
            privacy: PrivacyConfig {
                excluded_apps: [
                    "1Password.exe",
                    "Bitwarden.exe",
                    "KeePass.exe",
                    "KeePassXC.exe",
                ]
                .into_iter()
                .map(|name| ExeName::parse(name).expect("valid built-in excluded executable"))
                .collect(),
                fetch_link_previews: true,
            },
            system: SystemConfig {
                launch_at_startup: false,
                check_for_updates: true,
                last_update_check_unix_ms: 0,
                available_update_version: None,
            },
        }
    }
}

impl Config {
    /// Validates the schema version and numeric bounds of this configuration.
    ///
    /// # Errors
    /// Returns [`CoreError::UnsupportedConfigVersion`] if `schema_version` is unsupported, or
    /// [`CoreError::InvalidConfig`] if history limits fall outside their allowed ranges.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(CoreError::UnsupportedConfigVersion(self.schema_version));
        }
        if self.history.max_items == 0 || self.history.max_items > MAX_ALLOWED_ITEMS {
            return Err(CoreError::InvalidConfig(format!(
                "history.max_items must be between 1 and {MAX_ALLOWED_ITEMS}"
            )));
        }
        if self.history.max_image_mb == 0 || self.history.max_image_mb > MAX_ALLOWED_IMAGE_MB {
            return Err(CoreError::InvalidConfig(format!(
                "history.max_image_mb must be between 1 and {MAX_ALLOWED_IMAGE_MB}"
            )));
        }
        Ok(())
    }

    pub(super) fn clamp_legacy_history_bounds(&mut self) {
        self.history.max_items = self.history.max_items.min(MAX_ALLOWED_ITEMS);
        self.history.max_image_mb = self.history.max_image_mb.min(MAX_ALLOWED_IMAGE_MB);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryConfig {
    pub retention_days: u32,
    pub max_items: u32,
    pub max_image_mb: u32,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            retention_days: 90,
            max_items: 5_000,
            max_image_mb: 25,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppearanceConfig {
    pub theme: ThemeMode,
    pub backdrop: BackdropMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Dark,
    Light,
    System,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropMode {
    Mica,
    Acrylic,
    Solid,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacyConfig {
    #[serde(
        serialize_with = "serialize_apps",
        deserialize_with = "deserialize_apps"
    )]
    pub excluded_apps: Vec<ExeName>,
    #[serde(default = "default_fetch_link_previews")]
    pub fetch_link_previews: bool,
}

const fn default_fetch_link_previews() -> bool {
    true
}

const fn default_check_for_updates() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SystemConfig {
    pub launch_at_startup: bool,
    #[serde(default = "default_check_for_updates")]
    pub check_for_updates: bool,
    #[serde(default)]
    pub last_update_check_unix_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_update_version: Option<String>,
}

fn serialize_apps<S: serde::Serializer>(
    apps: &[ExeName],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(apps.iter().map(ExeName::as_str))
}

fn deserialize_apps<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ExeName>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .iter()
        .map(|name| ExeName::parse(name).map_err(serde::de::Error::custom))
        .collect()
}

mod hotkey {
    use super::{Deserialize, HotkeyChord, HotkeyKey, HotkeyModifier, Serialize};

    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Chord<M, K> {
        modifiers: M,
        key: K,
    }

    #[derive(Clone, Copy, Deserialize, Serialize)]
    #[serde(remote = "HotkeyModifier")]
    enum Modifier {
        Win,
        Ctrl,
        Alt,
        Shift,
    }

    #[derive(Deserialize, Serialize)]
    struct ModifierValue(#[serde(with = "Modifier")] HotkeyModifier);

    pub(super) fn serialize<S: serde::Serializer>(
        chord: &HotkeyChord,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Chord {
            modifiers: chord
                .modifiers()
                .iter()
                .copied()
                .map(ModifierValue)
                .collect::<Vec<_>>(),
            key: chord.key().as_str(),
        }
        .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<HotkeyChord, D::Error> {
        let chord = Chord::<Vec<ModifierValue>, String>::deserialize(deserializer)?;
        let key = HotkeyKey::parse(&chord.key).map_err(serde::de::Error::custom)?;
        let modifiers = chord.modifiers.into_iter().map(|value| value.0).collect();
        HotkeyChord::new(modifiers, key).map_err(serde::de::Error::custom)
    }
}
