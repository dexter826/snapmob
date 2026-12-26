use std::{io, path::PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("clip IDs must be positive")]
    InvalidClipId,
    #[error("invalid blob ID")]
    InvalidBlobId,
    #[error("invalid email address")]
    InvalidEmailAddress,
    #[error("invalid HTTP or HTTPS URL")]
    InvalidHttpUrl,
    #[error("invalid color value")]
    InvalidColor,
    #[error("invalid hotkey key")]
    InvalidHotkeyKey,
    #[error("a hotkey requires at least one modifier and no repeated modifiers")]
    InvalidHotkeyChord,
    #[error("invalid executable basename")]
    InvalidExeName,
    #[error("RGBA images require positive dimensions and exactly four bytes per pixel")]
    InvalidRgbaImage,
    #[error("unsupported config schema version: {0}")]
    UnsupportedConfigVersion(i64),
    #[error("invalid config: {0}")]
    InvalidConfig(String),
    #[error("existing config file is malformed: {0}")]
    ExistingConfigMalformed(String),
    #[error("config I/O at {path}: {source}")]
    ConfigIo {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}
