mod schema;
mod store;

pub use schema::{
    AppearanceConfig, BackdropMode, Config, HistoryConfig, MAX_ALLOWED_IMAGE_MB, MAX_ALLOWED_ITEMS,
    PrivacyConfig, SystemConfig, ThemeMode,
};
pub use store::{ConfigRecoveryReason, ConfigSource, ConfigStore, LoadedConfig};
