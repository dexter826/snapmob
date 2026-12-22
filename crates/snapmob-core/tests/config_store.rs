use std::fs;

use snapmob_core::CoreError;
use snapmob_core::config::{
    BackdropMode, Config, ConfigRecoveryReason, ConfigSource, ConfigStore, ThemeMode,
};
use snapmob_core::domain::{ExeName, HotkeyChord, HotkeyKey, HotkeyModifier};

const SPEC_V1: &str = r#"
schema_version = 1
[hotkey]
modifiers = ["Win"]
key = "V"
[history]
retention_days = 90
max_items = 5000
max_image_mb = 25
[appearance]
theme = "dark"
backdrop = "mica"
[privacy]
excluded_apps = ["1Password.exe", "Bitwarden.exe", "KeePass.exe", "KeePassXC.exe"]
[system]
launch_at_startup = false
"#;

#[test]
fn test_config_atomic_roundtrip_and_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings").join("config.toml");
    let initial = ConfigStore::load_or_recover(&path).unwrap();
    assert_eq!(initial.source, ConfigSource::Missing);
    assert!(!initial.recovered_from_backup());
    let mut config = initial.config;
    assert_eq!(
        config.hotkey,
        HotkeyChord::new(vec![HotkeyModifier::Win], HotkeyKey::parse("V").unwrap()).unwrap()
    );
    assert_eq!(config.history.retention_days, 90);
    assert_eq!(config.history.max_items, 5_000);
    assert_eq!(config.history.max_image_mb, 25);
    assert_eq!(config.appearance.theme, ThemeMode::Dark);
    assert_eq!(config.appearance.backdrop, BackdropMode::Mica);
    assert_eq!(
        config
            .privacy
            .excluded_apps
            .iter()
            .map(ExeName::as_str)
            .collect::<Vec<_>>(),
        [
            "1Password.exe",
            "Bitwarden.exe",
            "KeePass.exe",
            "KeePassXC.exe"
        ]
    );
    assert!(!config.system.launch_at_startup);
    ConfigStore::save_atomic(&path, &config).unwrap();
    assert_eq!(ConfigStore::load_or_recover(&path).unwrap().config, config);
    fs::write(&path, SPEC_V1).unwrap();
    let loaded = ConfigStore::load_or_recover(&path).unwrap();
    assert_eq!(loaded.source, ConfigSource::Loaded);
    assert_eq!(loaded.config, config);
    config.hotkey = HotkeyChord::new(
        vec![HotkeyModifier::Alt, HotkeyModifier::Ctrl],
        HotkeyKey::parse("F10").unwrap(),
    )
    .unwrap();
    config.history.retention_days = 0;
    config.history.max_items = 80;
    config.appearance.theme = ThemeMode::System;
    config.appearance.backdrop = BackdropMode::Solid;
    config.privacy.excluded_apps.clear();
    config.system.launch_at_startup = true;
    ConfigStore::save_atomic(&path, &config).unwrap();
    assert_eq!(ConfigStore::load_or_recover(&path).unwrap().config, config);
    assert!(
        !fs::read_to_string(&path)
            .unwrap()
            .contains("prefer_plain_text")
    );
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn test_corrupted_config_backs_up_and_recovers_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    for (name, bytes) in [
        ("config.toml.bak", &b"broken = ["[..]),
        ("config.toml.bak.1", &b"\xFF"[..]),
    ] {
        fs::write(&path, bytes).unwrap();
        let loaded = ConfigStore::load_or_recover(&path).unwrap();
        assert!(loaded.recovered_from_backup());
        let backup_path = dir.path().join(name);
        assert!(
            matches!(loaded.source, ConfigSource::Recovered { backup_path: actual, reason: ConfigRecoveryReason::Malformed(_) } if actual == backup_path)
        );
        assert_eq!(fs::read(backup_path).unwrap(), bytes);
        assert_eq!(loaded.config, Config::default());
        assert_eq!(
            ConfigStore::load_or_recover(&path).unwrap().source,
            ConfigSource::Loaded
        );
    }
    assert_eq!(
        fs::read(dir.path().join("config.toml.bak")).unwrap(),
        b"broken = ["
    );
}

#[test]
fn config_validates_v1_and_does_not_replace_unsupported_versions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let future = "schema_version = 2\n[keymap]\nnew_fields = true\n";
    fs::write(&path, future).unwrap();
    for error in [
        ConfigStore::load_or_recover(&path).unwrap_err(),
        ConfigStore::save_atomic(&path, &Config::default()).unwrap_err(),
    ] {
        assert!(matches!(error, CoreError::UnsupportedConfigVersion(2)));
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), future);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    for invalid in [
        SPEC_V1.replace("5000", "0"),
        SPEC_V1.replace("25", "4294967296"),
        SPEC_V1.replace("90", "-1"),
        SPEC_V1.replace("\"Win\"", "\"Win\", \"Win\""),
        SPEC_V1.replace("\"V\"", "\"F25\""),
        SPEC_V1.replace("Bitwarden.exe", "folder/Bitwarden.exe"),
        SPEC_V1.replace(
            "launch_at_startup = false",
            "launch_at_startup = false\nprefer_plain_text = true",
        ),
        SPEC_V1.replace("\"mica\"", "\"other\""),
    ] {
        fs::write(&path, &invalid).unwrap();
        let loaded = ConfigStore::load_or_recover(&path).unwrap();
        assert!(
            matches!(
                loaded.source,
                ConfigSource::Recovered {
                    reason: ConfigRecoveryReason::Invalid(_),
                    ..
                }
            ),
            "{invalid}"
        );
    }
    let mut config = Config::default();
    config.history.max_items = 0;
    assert!(matches!(
        ConfigStore::save_atomic(&path, &config),
        Err(CoreError::InvalidConfig(_))
    ));
    assert_eq!(
        ConfigStore::load_or_recover(&path).unwrap().config,
        Config::default()
    );
}

#[cfg(windows)]
#[test]
fn config_read_access_errors_are_not_recovery() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(&path, SPEC_V1).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert!(matches!(
        ConfigStore::load_or_recover(&path),
        Err(CoreError::ConfigIo { .. })
    ));
    assert!(matches!(
        ConfigStore::save_atomic(&path, &Config::default()),
        Err(CoreError::ConfigIo { .. })
    ));
    drop(lock);
    assert_eq!(fs::read_to_string(&path).unwrap(), SPEC_V1);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[cfg(windows)]
#[test]
fn config_replace_denied_preserves_original_and_backups() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let backup = dir.path().join("config.toml.bak");
    let recovery_backup = dir.path().join("config.toml.bak.1");
    fs::write(&backup, b"prior backup").unwrap();
    for contents in [SPEC_V1, "broken = ["] {
        fs::write(&path, contents).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ, deliberately without FILE_SHARE_DELETE.
            .open(&path)
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        let error = if contents == SPEC_V1 {
            ConfigStore::save_atomic(&path, &Config::default()).unwrap_err()
        } else {
            ConfigStore::load_or_recover(&path).unwrap_err()
        };
        assert!(matches!(error, CoreError::ConfigIo { path: failed, .. } if failed == path));
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        assert_eq!(fs::read(&backup).unwrap(), b"prior backup");
        drop(lock);
    }
    assert_eq!(fs::read(&recovery_backup).unwrap(), b"broken = [");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn legacy_config_without_fetch_link_previews_loads_default_true() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert!(!SPEC_V1.contains("fetch_link_previews"));
    fs::write(&path, SPEC_V1).unwrap();

    let loaded = ConfigStore::load_or_recover(&path).unwrap();
    assert_eq!(loaded.source, ConfigSource::Loaded);
    assert!(!loaded.recovered_from_backup());
    assert!(loaded.config.privacy.fetch_link_previews);

    let mut updated = loaded.config;
    updated.privacy.fetch_link_previews = false;
    ConfigStore::save_atomic(&path, &updated).unwrap();

    let reloaded = ConfigStore::load_or_recover(&path).unwrap();
    assert_eq!(reloaded.source, ConfigSource::Loaded);
    assert!(!reloaded.config.privacy.fetch_link_previews);
}

#[test]
fn legacy_config_without_update_fields_loads_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    assert!(!SPEC_V1.contains("check_for_updates"));
    assert!(!SPEC_V1.contains("last_update_check_unix_ms"));
    fs::write(&path, SPEC_V1).unwrap();

    let loaded = ConfigStore::load_or_recover(&path).unwrap();
    assert_eq!(loaded.source, ConfigSource::Loaded);
    assert!(loaded.config.system.check_for_updates);
    assert_eq!(loaded.config.system.last_update_check_unix_ms, 0);
    assert_eq!(loaded.config.system.available_update_version, None);

    let mut updated = loaded.config;
    updated.system.check_for_updates = false;
    updated.system.last_update_check_unix_ms = 123;
    updated.system.available_update_version = Some("2.0.0".to_owned());
    ConfigStore::save_atomic(&path, &updated).unwrap();

    let reloaded = ConfigStore::load_or_recover(&path).unwrap();
    assert_eq!(reloaded.source, ConfigSource::Loaded);
    assert!(!reloaded.config.system.check_for_updates);
    assert_eq!(reloaded.config.system.last_update_check_unix_ms, 123);
    assert_eq!(
        reloaded.config.system.available_update_version.as_deref(),
        Some("2.0.0")
    );
}
