use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use atomicwrites::{OverwriteBehavior, move_atomic, replace_atomic};
use tempfile::NamedTempFile;

use super::schema::{Config, SCHEMA_VERSION};
use crate::CoreError;

const MAX_CONFIG_BYTES: usize = 1024 * 1024;
const MAX_CONFIG_BYTES_U64: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct LoadedConfig {
    pub config: Config,
    pub source: ConfigSource,
}

impl LoadedConfig {
    #[must_use]
    pub fn was_recovered(&self) -> bool {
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
        let bytes = match read_config(path)? {
            ConfigFileState::Missing => {
                return Ok(LoadedConfig {
                    config: Config::default(),
                    source: ConfigSource::Missing,
                });
            }
            ConfigFileState::Oversized => {
                return recover_defaults(
                    path,
                    ConfigRecoveryReason::Malformed(format!(
                        "config file exceeds {MAX_CONFIG_BYTES} bytes"
                    )),
                    backup_from_file,
                );
            }
            ConfigFileState::Bytes(bytes) => bytes,
        };
        let parsed = match parse_table(&bytes) {
            Ok(table) => {
                check_version_if_present(&table)?;
                decode(table)
            }
            Err(detail) => Err(ConfigRecoveryReason::Malformed(detail)),
        };
        match parsed {
            Ok(config) => Ok(LoadedConfig {
                config,
                source: ConfigSource::Loaded,
            }),
            Err(reason) => recover_defaults(path, reason, |target| backup_bytes(target, &bytes)),
        }
    }

    /// # Errors
    /// Returns an invalid-config, malformed-existing-config, unsupported-version, or I/O error;
    /// refuses to overwrite malformed, oversized, or unsupported files.
    pub fn save_atomic(path: &Path, config: &Config) -> Result<(), CoreError> {
        let contents = encode(config)?;
        let behavior = match read_config(path)? {
            ConfigFileState::Missing => OverwriteBehavior::DisallowOverwrite,
            ConfigFileState::Oversized => {
                return Err(CoreError::ExistingConfigMalformed(format!(
                    "config file exceeds {MAX_CONFIG_BYTES} bytes"
                )));
            }
            ConfigFileState::Bytes(bytes) => {
                let table = parse_table(&bytes).map_err(CoreError::ExistingConfigMalformed)?;
                require_existing_v1_schema(&table)?;
                OverwriteBehavior::AllowOverwrite
            }
        };
        fs::create_dir_all(parent(path)).map_err(|err| config_io(path, err))?;
        write_atomic(path, contents.as_bytes(), behavior).map_err(|err| config_io(path, err))
    }
}

enum ConfigFileState {
    Missing,
    Bytes(Vec<u8>),
    Oversized,
}

fn recover_defaults(
    path: &Path,
    reason: ConfigRecoveryReason,
    create_backup: impl FnOnce(&Path) -> Result<PathBuf, CoreError>,
) -> Result<LoadedConfig, CoreError> {
    let config = Config::default();
    let contents = encode(&config)?;
    let backup_path = create_backup(path)?;
    write_atomic(path, contents.as_bytes(), OverwriteBehavior::AllowOverwrite)
        .map_err(|err| config_io(path, err))?;
    Ok(LoadedConfig {
        config,
        source: ConfigSource::Recovered {
            backup_path,
            reason,
        },
    })
}

fn parse_table(bytes: &[u8]) -> Result<toml::Table, String> {
    let text = std::str::from_utf8(bytes).map_err(|err| err.to_string())?;
    text.parse::<toml::Table>().map_err(|err| err.to_string())
}

fn check_version_if_present(table: &toml::Table) -> Result<(), CoreError> {
    if let Some(version) = table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        && version != SCHEMA_VERSION
    {
        return Err(CoreError::UnsupportedConfigVersion(version));
    }
    Ok(())
}

fn require_existing_v1_schema(table: &toml::Table) -> Result<(), CoreError> {
    match table.get("schema_version") {
        Some(toml::Value::Integer(SCHEMA_VERSION)) => Ok(()),
        Some(toml::Value::Integer(version)) => Err(CoreError::UnsupportedConfigVersion(*version)),
        Some(other) => Err(CoreError::ExistingConfigMalformed(format!(
            "schema_version must be an integer, found {}",
            other.type_str()
        ))),
        None => Err(CoreError::ExistingConfigMalformed(
            "missing schema_version".into(),
        )),
    }
}

fn decode(table: toml::Table) -> Result<Config, ConfigRecoveryReason> {
    let mut config: Config = table
        .try_into()
        .map_err(|err: toml::de::Error| ConfigRecoveryReason::Invalid(err.to_string()))?;
    config.clamp_legacy_history_bounds();
    config
        .validate()
        .map_err(|err| ConfigRecoveryReason::Invalid(err.to_string()))?;
    Ok(config)
}

fn read_config(path: &Path) -> Result<ConfigFileState, CoreError> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(ConfigFileState::Missing),
        Err(err) => return Err(config_io(path, err)),
    };
    let initial_cap = file.metadata().map_or(0, |meta| {
        usize::try_from(meta.len().min(MAX_CONFIG_BYTES_U64 + 1)).unwrap_or(0)
    });
    let mut bytes = Vec::with_capacity(initial_cap);
    file.take(MAX_CONFIG_BYTES_U64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| config_io(path, err))?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Ok(ConfigFileState::Oversized);
    }
    Ok(ConfigFileState::Bytes(bytes))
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

fn backup_bytes(path: &Path, bytes: &[u8]) -> Result<PathBuf, CoreError> {
    backup_with_writer(path, |file| file.write_all(bytes))
}

fn backup_from_file(path: &Path) -> Result<PathBuf, CoreError> {
    let mut source = fs::File::open(path).map_err(|err| config_io(path, err))?;
    backup_with_writer(path, |file| {
        io::copy(&mut source, file)?;
        Ok(())
    })
}

fn backup_with_writer(
    path: &Path,
    write_contents: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> Result<PathBuf, CoreError> {
    let mut temp = NamedTempFile::new_in(parent(path)).map_err(|err| config_io(path, err))?;
    write_contents(temp.as_file_mut()).map_err(|err| config_io(path, err))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| config_io(path, err))?;

    for index in 0..=u32::MAX {
        let mut name = path.as_os_str().to_os_string();
        name.push(".bak");
        if index != 0 {
            name.push(format!(".{index}"));
        }
        let backup = PathBuf::from(name);
        match temp.persist_noclobber(&backup) {
            Ok(_) => return Ok(backup),
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                temp = err.file;
            }
            Err(err) => return Err(config_io(&backup, err.error)),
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

fn config_io(path: &Path, source: io::Error) -> CoreError {
    CoreError::ConfigIo {
        path: path.to_path_buf(),
        source,
    }
}
