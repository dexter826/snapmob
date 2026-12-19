use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use atomicwrites::{OverwriteBehavior, move_atomic, replace_atomic};
use tempfile::NamedTempFile;

use super::schema::{Config, SCHEMA_VERSION};
use crate::CoreError;

#[derive(Debug, PartialEq, Eq)]
pub struct LoadedConfig {
    pub config: Config,
    pub source: ConfigSource,
}

impl LoadedConfig {
    #[must_use]
    pub fn recovered_from_backup(&self) -> bool {
        matches!(self.source, ConfigSource::Recovered { .. })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigSource {
    Missing,
    Loaded,
    Recovered {
        backup_path: PathBuf,
        reason: ConfigRecoveryReason,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigRecoveryReason {
    Malformed(String),
    Invalid(String),
}

pub struct ConfigStore;

impl ConfigStore {
    /// Missing config uses in-memory defaults. Invalid v1 bytes are backed up before replacing.
    ///
    /// # Errors
    /// Returns an I/O error on failed access or recovery, and refuses unsupported schema versions.
    pub fn load_or_recover(path: &Path) -> Result<LoadedConfig, CoreError> {
        let Some(bytes) = read_config(path)? else {
            return Ok(LoadedConfig {
                config: Config::default(),
                source: ConfigSource::Missing,
            });
        };
        let parsed = match parse_table(&bytes) {
            Ok(table) => {
                check_version(&table)?;
                decode(table)
            }
            Err(reason) => Err(reason),
        };
        match parsed {
            Ok(config) => Ok(LoadedConfig {
                config,
                source: ConfigSource::Loaded,
            }),
            Err(reason) => {
                let config = Config::default();
                let contents = encode(&config)?;
                let backup_path = backup(path, &bytes)?;
                write_atomic(path, contents.as_bytes(), OverwriteBehavior::AllowOverwrite)
                    .map_err(|err| config_io(path, &err))?;
                Ok(LoadedConfig {
                    config,
                    source: ConfigSource::Recovered {
                        backup_path,
                        reason,
                    },
                })
            }
        }
    }

    /// # Errors
    /// Returns an invalid-config or I/O error; refuses to overwrite malformed or unsupported files.
    pub fn save_atomic(path: &Path, config: &Config) -> Result<(), CoreError> {
        let contents = encode(config)?;
        let behavior = if let Some(bytes) = read_config(path)? {
            let table = parse_table(&bytes).map_err(|reason| match reason {
                ConfigRecoveryReason::Malformed(detail) | ConfigRecoveryReason::Invalid(detail) => {
                    CoreError::InvalidConfig(detail)
                }
            })?;
            check_version(&table)?;
            OverwriteBehavior::AllowOverwrite
        } else {
            OverwriteBehavior::DisallowOverwrite
        };
        fs::create_dir_all(parent(path)).map_err(|err| config_io(path, &err))?;
        write_atomic(path, contents.as_bytes(), behavior).map_err(|err| config_io(path, &err))
    }
}

fn parse_table(bytes: &[u8]) -> Result<toml::Table, ConfigRecoveryReason> {
    let text = std::str::from_utf8(bytes)
        .map_err(|err| ConfigRecoveryReason::Malformed(err.to_string()))?;
    text.parse::<toml::Table>()
        .map_err(|err| ConfigRecoveryReason::Malformed(err.to_string()))
}

fn check_version(table: &toml::Table) -> Result<(), CoreError> {
    if let Some(version) = table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
    {
        if version != SCHEMA_VERSION {
            return Err(CoreError::UnsupportedConfigVersion(version));
        }
    }
    Ok(())
}

fn decode(table: toml::Table) -> Result<Config, ConfigRecoveryReason> {
    let config: Config = table
        .try_into()
        .map_err(|err: toml::de::Error| ConfigRecoveryReason::Invalid(err.to_string()))?;
    config
        .validate()
        .map_err(|err| ConfigRecoveryReason::Invalid(err.to_string()))?;
    Ok(config)
}

fn read_config(path: &Path) -> Result<Option<Vec<u8>>, CoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(config_io(path, &err)),
    }
}

fn encode(config: &Config) -> Result<String, CoreError> {
    config.validate()?;
    toml::to_string_pretty(config).map_err(|err| CoreError::InvalidConfig(err.to_string()))
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn backup(path: &Path, bytes: &[u8]) -> Result<PathBuf, CoreError> {
    for index in 0..=u32::MAX {
        let mut name = path.as_os_str().to_os_string();
        name.push(".bak");
        if index != 0 {
            name.push(format!(".{index}"));
        }
        let backup = PathBuf::from(name);
        match write_atomic(&backup, bytes, OverwriteBehavior::DisallowOverwrite) {
            Ok(()) => return Ok(backup),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(config_io(&backup, &err)),
        }
    }
    Err(CoreError::InvalidConfig("no unused backup name".into()))
}

fn write_atomic(path: &Path, contents: &[u8], behavior: OverwriteBehavior) -> io::Result<()> {
    let mut temp = NamedTempFile::new_in(parent(path))?;
    temp.write_all(contents)?;
    temp.as_file().sync_all()?;
    let temp = temp.into_temp_path();
    match behavior {
        OverwriteBehavior::AllowOverwrite => replace_atomic(&temp, path),
        OverwriteBehavior::DisallowOverwrite => move_atomic(&temp, path),
    }
}

fn config_io(path: &Path, err: &io::Error) -> CoreError {
    CoreError::ConfigIo {
        path: path.to_path_buf(),
        kind: err.kind(),
        raw_os_error: err.raw_os_error(),
        detail: err.to_string(),
    }
}
