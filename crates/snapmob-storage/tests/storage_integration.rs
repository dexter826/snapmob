use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::Connection;
use snapmob_core::domain::{
    BlobId, ClipItem, ClipPayload, ContentHash, EmailAddress, ExeName, HttpUrl, RgbaImage,
    SourceAppInfo,
};
use snapmob_core::ports::DeleteAllScope;
use snapmob_core::ports::{
    BlobStore, BlobWrite, HistoryRepository, IconCache, InsertError, NewClip, SecretStore,
    SecretStoreError, StoredImage,
};
use snapmob_core::services::ClipboardService;
use snapmob_storage::{
    CachedLinkPage, CryptoBox, DiskIconCache, DiskLinkPreviewCache, OpenedStorage, StorageError,
    StorageRecovery, THUMB_SIDE, build_cover_thumbnail, open_or_recover_storage,
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;

#[derive(Default)]
struct FakeSecretStore {
    protect_error: Option<io::ErrorKind>,
    unprotect_error: Option<io::ErrorKind>,
}

impl SecretStore for FakeSecretStore {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, SecretStoreError> {
        if let Some(kind) = self.protect_error {
            return Err(SecretStoreError::Backend(Box::new(io::Error::from(kind))));
        }
        Ok(b"fake:"
            .iter()
            .copied()
            .chain(plaintext.iter().map(|byte| byte ^ 0xa5))
            .collect())
    }

    fn unprotect(&self, protected: &[u8]) -> Result<Vec<u8>, SecretStoreError> {
        if let Some(kind) = self.unprotect_error {
            return Err(SecretStoreError::Backend(Box::new(io::Error::from(kind))));
        }
        let body = protected.strip_prefix(b"fake:").ok_or_else(|| {
            SecretStoreError::UnusableKey(Box::new(io::Error::from(io::ErrorKind::InvalidData)))
        })?;
        Ok(body.iter().map(|byte| byte ^ 0xa5).collect())
    }
}

const SECRET: &str = "secret-token-123";

fn open(dir: &Path) -> Result<OpenedStorage, StorageError> {
    open_or_recover_storage(dir, &FakeSecretStore::default())
}

fn new_clip(hash: u8, payload: ClipPayload) -> Result<NewClip, Box<dyn Error>> {
    Ok(NewClip {
        content_hash: ContentHash::new([hash; 32]),
        payload,
        source_app: SourceAppInfo {
            exe_name: ExeName::parse("editor.exe")?,
            display_name: "private-source-name".into(),
            exe_path: Some(native_path()),
            icon_key: Some("private-icon-key".into()),
        },
        copied_at_ms: 543,
    })
}

fn text(value: &str) -> ClipPayload {
    ClipPayload::Text {
        text: value.into(),
        char_count: value.chars().count(),
        word_count: value.split_whitespace().count(),
    }
}

#[cfg(windows)]
fn native_path() -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let mut units: Vec<_> = r"C:\private-native-path\".encode_utf16().collect();
    units.push(0xd800);
    OsString::from_wide(&units).into()
}

#[cfg(not(windows))]
fn native_path() -> PathBuf {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    OsString::from_vec(b"/private-native-path/\xff".to_vec()).into()
}

fn image_payload(id: &BlobId) -> ClipPayload {
    ClipPayload::Image {
        blob_id: id.clone(),
        width: 4,
        height: 3,
        byte_size: 500,
    }
}

fn assert_item(actual: &ClipItem, expected: &ClipItem) {
    assert_eq!(actual.id, expected.id);
    assert_eq!(actual.content_hash, expected.content_hash);
    assert_eq!(actual.content_type, expected.content_type);
    assert_eq!(actual.payload, expected.payload);
    assert_eq!(actual.source_app, expected.source_app);
    assert_eq!(actual.is_pinned, expected.is_pinned);
    assert_eq!(actual.times_copied, expected.times_copied);
    assert_eq!(actual.first_copied_at, expected.first_copied_at);
    assert_eq!(actual.last_copied_at, expected.last_copied_at);
}

#[test]
fn test_aead_roundtrip_and_tamper_detection() -> TestResult {
    let root = TempDir::new()?;
    let path = root.path().join("master.key");
    let protector = FakeSecretStore::default();
    let crypto = CryptoBox::open_or_init(&path, &protector)?;
    let mut encrypted = crypto.encrypt(b"sample-id", SECRET.as_bytes())?;
    assert_ne!(encrypted, crypto.encrypt(b"sample-id", SECRET.as_bytes())?);
    assert_eq!(crypto.decrypt(b"sample-id", &encrypted)?, SECRET.as_bytes());
    let reopened = CryptoBox::open_or_init(&path, &protector)?;
    assert_eq!(crypto.hmac_key(), reopened.hmac_key());
    assert_eq!(
        reopened.decrypt(b"sample-id", &encrypted)?,
        SECRET.as_bytes()
    );
    assert!(matches!(
        crypto.decrypt(b"different-id", &encrypted),
        Err(StorageError::CiphertextTampered)
    ));
    encrypted[12] ^= 1;
    for changed in [&encrypted[..], &encrypted[..12]] {
        assert!(matches!(
            crypto.decrypt(b"sample-id", changed),
            Err(StorageError::CiphertextTampered)
        ));
    }
    Ok(())
}

#[test]
fn test_sqlite_encrypted_payload_and_migrations() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let path = root.path().join("history.db");
    let raw = Connection::open(&path)?;
    let version: i64 = raw.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
        r.get(0)
    })?;
    let mode: String = raw.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    assert_eq!(version, 1);
    assert_eq!(mode, "wal");

    let payloads = [
        text(SECRET),
        ClipPayload::Link {
            url: HttpUrl::parse("  https://example.com/raw?x=1\n")?,
        },
        ClipPayload::Email {
            address: EmailAddress::parse(" A@example.com ")?,
        },
        ClipPayload::Color {
            raw: "\t#00ff00 ".into(),
            rgba: [0, 255, 0, 255],
        },
        image_payload(&BlobId::new("fake-image")?),
        ClipPayload::File {
            paths: vec![native_path(), "second".into()],
            total_size: Some(u64::MAX),
        },
    ];
    let mut items = Vec::new();
    for (hash, payload) in (1..).zip(payloads) {
        let clip = new_clip(hash, payload.clone())?;
        let source = clip.source_app.clone();
        let item = store.repo.insert(clip)?;
        assert_eq!(item.payload, payload);
        assert_eq!(item.source_app, source);
        assert_eq!(
            (
                item.first_copied_at,
                item.last_copied_at,
                item.times_copied,
                item.is_pinned
            ),
            (543, 543, 1, false)
        );
        items.push(item);
    }

    let ciphertext: Vec<u8> = raw.query_row(
        "SELECT payload_ciphertext FROM clip_items WHERE id = ?1",
        [items[0].id.value()],
        |r| r.get(0),
    )?;
    let search: Vec<u8> = raw.query_row(
        "SELECT search_text_ciphertext FROM clip_items WHERE id = ?1",
        [items[0].id.value()],
        |r| r.get(0),
    )?;
    let db_bytes = fs::read(&path)?;
    let wal_bytes = fs::read(root.path().join("history.db-wal"))?;
    for bytes in [&ciphertext, &search, &db_bytes, &wal_bytes] {
        for plaintext in [
            SECRET,
            "https://example.com",
            "A@example.com",
            "private-source-name",
            "private-icon-key",
            "private-native-path",
        ] {
            assert!(
                !bytes
                    .windows(plaintext.len())
                    .any(|window| window == plaintext.as_bytes())
            );
        }
    }
    drop(raw);
    drop(store);
    let store = open(root.path())?;
    let mut loaded = Vec::new();
    store.repo.visit(&mut |row| loaded.push(row.clone()))?;
    assert_eq!(loaded.len(), 6);
    for expected in &items {
        let actual = store
            .repo
            .get(expected.id)?
            .ok_or("missing row after reopen")?;
        assert_item(&actual, expected);
        assert_item(
            loaded
                .iter()
                .find(|row| row.id == expected.id)
                .ok_or("visit missed row")?,
            expected,
        );
    }
    Ok(())
}

#[test]
fn dedup_pin_recall_and_scoped_delete_return_the_committed_state() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let original = store.repo.insert(new_clip(1, text(SECRET))?)?;
    let other = store.repo.insert(new_clip(2, text("other"))?)?;
    store.repo.insert(new_clip(3, text("third"))?)?;
    let mut duplicate = new_clip(1, text(SECRET))?;
    duplicate.source_app.display_name = "Another App".into();
    assert!(matches!(
        store.repo.insert(new_clip(1, text(SECRET))?),
        Err(InsertError::Uncommitted(_))
    ));
    let id = original.id;
    let mut expected = original.clone();
    expected.promote_duplicate(duplicate.source_app.clone(), 222);
    let updated = store
        .repo
        .record_duplicate(&original.content_hash, &duplicate.source_app, 222)?
        .ok_or("missing duplicate")?;
    assert_item(&updated, &expected);
    expected.is_pinned = true;
    let pinned = store.repo.toggle_pin(id)?.ok_or("missing pin")?;
    assert_item(&pinned, &expected);
    expected.last_copied_at = 345;
    let recalled = store
        .repo
        .promote_on_recall(id, 345)?
        .ok_or("missing recall")?;
    assert_item(&recalled, &expected);
    let deleted = store.repo.delete(&[other.id, other.id])?;
    assert_eq!(deleted.len(), 1);
    assert_eq!(deleted[0].id, other.id);
    let mut service = ClipboardService::new(store.repo, store.blobs);
    let result = service.delete_all(DeleteAllScope::UnpinnedOnly)?;
    assert_eq!(result.deleted.len(), 1);
    assert_item(
        &service
            .repository()
            .get(id)?
            .ok_or("scoped delete removed pin")?,
        &expected,
    );
    Ok(())
}

#[test]
fn ciphertext_is_bound_to_row_and_field_and_ids_are_not_recycled() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let first = store.repo.insert(new_clip(1, text("first"))?)?;
    let second = store.repo.insert(new_clip(2, text("second"))?)?;
    let conn = Connection::open(root.path().join("history.db"))?;
    conn.execute(
        "UPDATE clip_items SET payload_ciphertext = search_text_ciphertext WHERE id = ?1",
        [first.id.value()],
    )?;
    assert!(matches!(
        store.repo.get(first.id),
        Err(StorageError::CiphertextTampered)
    ));
    conn.execute(
        "UPDATE clip_items SET payload_ciphertext = (SELECT payload_ciphertext FROM clip_items WHERE id = ?2) WHERE id = ?1",
        [first.id.value(), second.id.value()],
    )?;
    assert!(matches!(
        store.repo.get(first.id),
        Err(StorageError::CiphertextTampered)
    ));
    assert_item(
        &store.repo.get(second.id)?.ok_or("second missing")?,
        &second,
    );

    store.repo.delete(&[second.id])?;
    let third = store.repo.insert(new_clip(3, text("third"))?)?;
    assert!(third.id > second.id);
    Ok(())
}

#[test]
fn blob_references_are_released_once_after_commit_and_failed_commit_is_unknown() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let blob = BlobId::new("shared")?;
    let first = store.repo.insert(new_clip(1, image_payload(&blob))?)?;
    let second = store.repo.insert(new_clip(2, image_payload(&blob))?)?;
    assert_eq!(store.repo.referenced_blob_ids()?, [blob.clone()].into());
    assert_eq!(store.repo.delete(&[first.id])?[0].unreferenced_blob, None);
    assert_eq!(store.repo.referenced_blob_ids()?, [blob.clone()].into());

    let conn = Connection::open(root.path().join("history.db"))?;
    conn.execute_batch(
        "CREATE TABLE required_parent (id INTEGER PRIMARY KEY);
         CREATE TABLE fail_commit (
             id INTEGER REFERENCES required_parent(id) DEFERRABLE INITIALLY DEFERRED
         );
         CREATE TRIGGER fail_insert AFTER INSERT ON clip_items
             BEGIN INSERT INTO fail_commit VALUES (1); END;
         CREATE TRIGGER fail_delete AFTER DELETE ON clip_items
             BEGIN INSERT INTO fail_commit VALUES (1); END;",
    )?;
    assert!(matches!(
        store.repo.insert(new_clip(3, text("unknown"))?),
        Err(InsertError::Unknown(_))
    ));
    assert!(store.repo.delete(&[second.id]).is_err());
    assert_eq!(store.repo.referenced_blob_ids()?, [blob.clone()].into());
    assert_item(
        &store
            .repo
            .get(second.id)?
            .ok_or("failed commit removed a row")?,
        &second,
    );
    conn.execute_batch("DROP TRIGGER fail_insert; DROP TRIGGER fail_delete;")?;
    assert_eq!(
        store.repo.delete(&[second.id, second.id])?[0].unreferenced_blob,
        Some(blob.clone())
    );
    let first = store.repo.insert(new_clip(4, image_payload(&blob))?)?;
    let second = store.repo.insert(new_clip(5, image_payload(&blob))?)?;
    let released: Vec<_> = store
        .repo
        .delete(&[first.id, second.id])?
        .into_iter()
        .filter_map(|clip| clip.unreferenced_blob)
        .collect();
    assert_eq!(released, [blob]);
    assert!(store.repo.referenced_blob_ids()?.is_empty());
    Ok(())
}

#[test]
fn an_inconsistent_blob_reference_does_not_produce_a_sweep_set() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let pixels = RgbaImage::new(4, 3, vec![10; 48])?;
    let actual = write_blob(&mut store, &pixels, 1)?.id;
    let item = store.repo.insert(new_clip(1, image_payload(&actual))?)?;
    let shared = store.repo.insert(new_clip(2, image_payload(&actual))?)?;
    let unrelated = store.repo.insert(new_clip(3, text("unrelated"))?)?;
    let conn = Connection::open(root.path().join("history.db"))?;
    conn.execute(
        "UPDATE clip_items SET blob_id = 'different-but-valid' WHERE id = ?1",
        [item.id.value()],
    )?;
    assert!(matches!(
        store.repo.referenced_blob_ids(),
        Err(StorageError::InvalidRow)
    ));
    assert_eq!(
        store.repo.delete(&[unrelated.id])?[0].unreferenced_blob,
        None
    );
    assert!(store.repo.delete(&[shared.id]).is_err());
    assert!(store.repo.delete(&[item.id]).is_err());
    conn.execute(
        "UPDATE clip_items SET blob_id = NULL, content_type = 0 WHERE id = ?1",
        [item.id.value()],
    )?;
    assert!(store.repo.delete(&[shared.id]).is_err());
    let retained: i64 = conn.query_row("SELECT count(*) FROM clip_items", [], |row| row.get(0))?;
    assert_eq!(retained, 2);
    assert_eq!(store.blobs.read(&actual)?, pixels);
    Ok(())
}

#[test]
fn recovery_resumes_from_archived_and_reports_the_install() -> TestResult {
    let root = TempDir::new()?;
    let live = root.path().join("store");
    let backup_root = root.path().join("snapmob-Abc123Def456.bak");
    let archive = backup_root.join("store");
    let staged = backup_root.join("staged");
    let mut old = open(&live)?;
    old.repo.insert(new_clip(1, text(SECRET))?)?;
    drop(old);
    let original = fs::read(live.join("history.db"))?;
    let fresh = open(&staged)?;
    let next_key = *fresh.crypto.hmac_key();
    drop(fresh);
    fs::write(
        root.path().join("store.recovery"),
        b"snapmob-Abc123Def456.bak",
    )?;
    fs::rename(&live, &archive)?;

    let replacement = open(&live)?;
    assert_eq!(*replacement.crypto.hmac_key(), next_key);
    assert_eq!(
        replacement.recovery,
        Some(StorageRecovery::ResetFromBackup {
            backup_dir: archive.clone()
        })
    );
    assert!(!staged.exists());
    assert_eq!(fs::read(archive.join("history.db"))?, original);
    drop(replacement);
    assert!(open(&live)?.recovery.is_none());
    Ok(())
}

#[test]
fn completed_recovery_reopens_active_history_after_backup_is_moved() -> TestResult {
    for move_entire_root in [false, true] {
        let root = TempDir::new()?;
        let live = root.path().join("store");
        drop(open(&live)?);
        fs::write(live.join("master.key"), b"bad old key")?;
        let mut recovered = open(&live)?;
        let Some(StorageRecovery::ResetFromBackup { backup_dir }) = recovered.recovery.take()
        else {
            return Err("expected recovery warning".into());
        };
        let item = recovered
            .repo
            .insert(new_clip(1, text("active history"))?)?;
        drop(recovered);

        let moved = root.path().join("moved-archive");
        let source = if move_entire_root {
            backup_dir.parent().ok_or("missing backup root")?
        } else {
            &backup_dir
        };
        fs::rename(source, &moved)?;
        let reopened = open(&live)?;
        assert_item(
            &reopened.repo.get(item.id)?.ok_or("active row missing")?,
            &item,
        );
        assert!(reopened.recovery.is_none());
        drop(reopened);

        let database = live.join("history.db");
        let moved_db = root.path().join("moved-active.db");
        fs::rename(&database, &moved_db)?;
        assert!(matches!(
            open(&live),
            Err(StorageError::RecoveredStoreUnavailable { .. })
        ));
        assert!(!database.exists());
        fs::rename(&moved_db, &database)?;
        fs::rename(&live, root.path().join("moved-active"))?;
        assert!(matches!(
            open(&live),
            Err(StorageError::RecoveredStoreUnavailable { .. })
        ));
        assert!(!live.exists());
        assert!(moved.is_dir());
    }
    Ok(())
}

#[test]
fn unexpected_recovery_paths_and_malformed_marker_do_not_initialize_or_replace_history()
-> TestResult {
    let root = TempDir::new()?;
    let live = root.path().join("store");
    let backup_root = root.path().join("snapmob-Abc123Def456.bak");
    let archive = backup_root.join("store");
    let marker = root.path().join("store.recovery");
    fs::create_dir_all(&archive)?;
    fs::write(archive.join("history.db"), b"archived")?;
    fs::write(&marker, b"snapmob-Abc123Def456.bak")?;
    assert!(
        matches!(open(&live), Err(StorageError::RecoveryPending { backup_dir, .. }) if backup_dir == archive)
    );
    assert!(!live.exists());

    fs::create_dir_all(&live)?;
    fs::write(live.join("keep"), b"active")?;
    fs::create_dir_all(backup_root.join("staged"))?;
    assert!(
        matches!(open(&live), Err(StorageError::RecoveryPending { backup_dir, .. }) if backup_dir == archive)
    );
    let moved = root.path().join("moved-archive");
    fs::rename(&backup_root, &moved)?;
    assert!(
        matches!(open(&live), Err(StorageError::RecoveryPending { backup_dir, .. }) if backup_dir == archive)
    );
    fs::write(&marker, b"../somewhere-else")?;
    assert!(
        matches!(open(&live), Err(StorageError::InvalidRecoveryMarker(path)) if path == marker)
    );
    assert!(!live.join("master.key").exists());
    assert_eq!(fs::read(live.join("keep"))?, b"active");
    assert_eq!(
        fs::read(moved.join("store").join("history.db"))?,
        b"archived"
    );
    Ok(())
}

#[test]
fn installed_recovery_is_reported_on_the_first_open_after_the_move() -> TestResult {
    let root = TempDir::new()?;
    let live = root.path().join("store");
    let backup_root = root.path().join("snapmob-Abc123Def456.bak");
    let archive = backup_root.join("store");
    let staged = backup_root.join("staged");
    drop(open(&live)?);
    let original = fs::read(live.join("history.db"))?;
    let staged_store = open(&staged)?;
    let staged_key = *staged_store.crypto.hmac_key();
    drop(staged_store);
    fs::write(
        root.path().join("store.recovery"),
        b"snapmob-Abc123Def456.bak",
    )?;
    fs::rename(&live, &archive)?;
    fs::rename(&staged, &live)?;

    let key_path = live.join("master.key");
    let replacement_key = fs::read(&key_path)?;
    fs::write(&key_path, b"bad replacement key")?;
    assert!(
        matches!(open(&live), Err(StorageError::RecoveryPending { backup_dir, .. }) if backup_dir == archive)
    );
    assert_eq!(
        fs::read(root.path().join("store.recovery"))?,
        b"snapmob-Abc123Def456.bak"
    );
    fs::write(&key_path, replacement_key)?;

    let database = live.join("history.db");
    let moved_db = root.path().join("moved-replacement.db");
    fs::rename(&database, &moved_db)?;
    assert!(
        matches!(open(&live), Err(StorageError::RecoveryPending { backup_dir, .. }) if backup_dir == archive)
    );
    assert!(!database.exists());
    assert_eq!(
        fs::read(root.path().join("store.recovery"))?,
        b"snapmob-Abc123Def456.bak"
    );
    fs::rename(&moved_db, &database)?;

    let installed = open(&live)?;
    assert_eq!(*installed.crypto.hmac_key(), staged_key);
    assert_eq!(
        installed.recovery,
        Some(StorageRecovery::ResetFromBackup {
            backup_dir: archive.clone()
        })
    );
    assert_eq!(fs::read(archive.join("history.db"))?, original);
    Ok(())
}

#[test]
fn row_size_guards_keep_large_original_text_and_reject_oversized_fields() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let original = "abcde".repeat(1024 * 1024);
    let item = store.repo.insert(new_clip(1, text(&original))?)?;
    assert_eq!(
        store.repo.get(item.id)?.ok_or("large row missing")?.payload,
        text(&original)
    );

    let mut oversized_source = new_clip(2, text("small"))?;
    oversized_source.source_app.display_name = "a".repeat(257 * 1024);
    assert!(matches!(
        store.repo.insert(oversized_source),
        Err(InsertError::Uncommitted(StorageError::RecordTooLarge))
    ));
    let oversized_payload = new_clip(3, text(&"\0".repeat(3 * 1024 * 1024)))?;
    assert!(matches!(
        store.repo.insert(oversized_payload),
        Err(InsertError::Uncommitted(StorageError::RecordTooLarge))
    ));
    let too_long = PathBuf::from("x".repeat(32_768));
    let oversized_paths = new_clip(
        4,
        ClipPayload::File {
            paths: vec![too_long.clone()],
            total_size: None,
        },
    )?;
    let mut oversized_exe = new_clip(5, text("source path"))?;
    oversized_exe.source_app.exe_path = Some(too_long);
    for clip in [oversized_paths, oversized_exe] {
        assert!(matches!(
            store.repo.insert(clip),
            Err(InsertError::Uncommitted(StorageError::RecordTooLarge))
        ));
    }
    assert_eq!(store.repo.retention_entries()?.len(), 1);

    let raw = Connection::open(root.path().join("history.db"))?;
    for (column, size) in [
        ("search_text_ciphertext", 257 * 1024),
        ("payload_ciphertext", 16 * 1024 * 1024 + 1024),
        ("payload_ciphertext", 17 * 1024 * 1024),
    ] {
        raw.execute(
            &format!("UPDATE clip_items SET {column} = zeroblob(?1) WHERE id = ?2"),
            [size, item.id.value()],
        )?;
        assert!(matches!(
            store.repo.get(item.id),
            Err(StorageError::RecordTooLarge)
        ));
    }
    Ok(())
}

#[test]
fn test_corrupted_master_key_backs_up_db_and_reinitializes() -> TestResult {
    let root = TempDir::new()?;
    let live = root.path().join("store");
    let mut store = open(&live)?;
    let old_key = *store.crypto.hmac_key();
    let pixels = RgbaImage::new(8, 8, vec![10; 256])?;
    let blob = write_blob(&mut store, &pixels, 1)?.id;
    store.repo.insert(new_clip(1, image_payload(&blob))?)?;
    let old_db = fs::read(live.join("history.db"))?;
    let old_wal = fs::read(live.join("history.db-wal"))?;
    let old_wrapped_key = fs::read(live.join("master.key"))?;
    let blob_name = format!("{}.enc", blob.as_str());
    let old_blob = fs::read(live.join("blobs").join(&blob_name))?;
    drop(store);
    // Recreate a closed, crash-like WAL snapshot so recovery cannot rely on a checkpoint.
    fs::write(live.join("history.db"), &old_db)?;
    fs::write(live.join("history.db-wal"), &old_wal)?;
    fs::write(live.join("master.key"), b"bad key bytes")?;

    let fresh = open(&live)?;
    let Some(StorageRecovery::ResetFromBackup { backup_dir }) = fresh.recovery else {
        return Err("expected recovery warning".into());
    };
    assert_ne!(*fresh.crypto.hmac_key(), old_key);
    assert_eq!(fresh.repo.retention_entries()?, []);
    assert_eq!(fs::read(backup_dir.join("history.db"))?, old_db);
    assert_eq!(fs::read(backup_dir.join("history.db-wal"))?, old_wal);
    assert_eq!(fs::read(backup_dir.join("master.key"))?, b"bad key bytes");
    assert_eq!(
        fs::read(backup_dir.join("blobs").join(blob_name))?,
        old_blob
    );
    fresh
        .blobs
        .sweep_orphans(&fresh.repo.referenced_blob_ids()?)?;
    assert!(backup_dir.join("blobs").exists());
    drop(fresh.repo);
    fs::write(live.join("master.key"), b"another bad key")?;
    let second = open(&live)?;
    let Some(StorageRecovery::ResetFromBackup { backup_dir: later }) = second.recovery else {
        return Err("expected second recovery warning".into());
    };
    assert_ne!(later, backup_dir);
    assert_eq!(fs::read(backup_dir.join("master.key"))?, b"bad key bytes");

    fs::write(backup_dir.join("master.key"), old_wrapped_key)?;
    let restored = open(&backup_dir)?;
    assert!(restored.recovery.is_none());
    assert_eq!(restored.repo.referenced_blob_ids()?, [blob.clone()].into());
    assert_eq!(restored.blobs.read(&blob)?, pixels);
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_key_read_and_backup_move_denials_preserve_the_original_store() -> TestResult {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    const SHARE_READ_WRITE: u32 = 3;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let root = TempDir::new()?;
    let live = root.path().join("store");
    let mut store = open(&live)?;
    store.repo.insert(new_clip(1, text(SECRET))?)?;
    drop(store);
    let db = fs::read(live.join("history.db"))?;
    let key = live.join("master.key");
    fs::write(&key, b"bad")?;
    let exclusive = OpenOptions::new().read(true).share_mode(0).open(&key)?;
    assert!(matches!(
        open(&live),
        Err(StorageError::Io(error)) if error.raw_os_error() == Some(32)
    ));
    drop(exclusive);
    let deny_move = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&live)?;
    let Err(StorageError::RecoveryPending {
        backup_dir,
        staged_dir,
        ..
    }) = open(&live)
    else {
        return Err("expected a resumable archive failure".into());
    };
    drop(deny_move);
    assert_eq!(fs::read(&key)?, b"bad");
    assert_eq!(fs::read(live.join("history.db"))?, db);
    assert!(!backup_dir.exists());
    assert!(staged_dir.join("history.db").is_file());

    let deny_install = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(BACKUP_SEMANTICS)
        .open(&staged_dir)?;
    assert!(
        matches!(open(&live), Err(StorageError::RecoveryPending { backup_dir: dir, .. }) if dir == backup_dir)
    );
    assert!(!live.exists());
    assert_eq!(fs::read(backup_dir.join("history.db"))?, db);
    assert!(staged_dir.join("history.db").is_file());
    drop(deny_install);

    let reopened = open(&live)?;
    assert_eq!(
        reopened.recovery,
        Some(StorageRecovery::ResetFromBackup {
            backup_dir: backup_dir.clone()
        })
    );
    assert_eq!(fs::read(backup_dir.join("history.db"))?, db);
    Ok(())
}

#[test]
fn oversized_png_header_is_rejected_before_pixel_decode() -> TestResult {
    let root = TempDir::new()?;
    let store = open(root.path())?;
    let id = BlobId::new("oversized")?;
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 8192, 8192);
    encoder.set_color(png::ColorType::Rgba);
    drop(encoder.write_header()?);
    let ciphertext = store.crypto.encrypt(b"blob-v1:oversized", &png)?;
    fs::write(root.path().join("blobs").join("oversized.enc"), ciphertext)?;
    assert!(matches!(
        store.blobs.decode_preview_cached(&id),
        Err(StorageError::ImageExceedsLimit)
    ));
    Ok(())
}

#[test]
fn permission_failure_and_failed_recovery_staging_leave_the_active_set_intact() -> TestResult {
    let root = TempDir::new()?;
    let live = root.path().join("store");
    let mut before = open(&live)?;
    before.repo.insert(new_clip(1, text(SECRET))?)?;
    drop(before);
    let db = fs::read(live.join("history.db"))?;
    let key = fs::read(live.join("master.key"))?;
    let no_access = FakeSecretStore {
        unprotect_error: Some(io::ErrorKind::PermissionDenied),
        ..FakeSecretStore::default()
    };
    assert!(matches!(
        open_or_recover_storage(&live, &no_access),
        Err(StorageError::SecretStore(_))
    ));
    assert_eq!(fs::read(live.join("master.key"))?, key);
    assert_eq!(fs::read(live.join("history.db"))?, db);
    fs::write(live.join("master.key"), b"bad")?;
    let cannot_stage = FakeSecretStore {
        protect_error: Some(io::ErrorKind::PermissionDenied),
        ..FakeSecretStore::default()
    };
    assert!(matches!(
        open_or_recover_storage(&live, &cannot_stage),
        Err(StorageError::SecretStore(_))
    ));
    assert_eq!(fs::read(live.join("history.db"))?, db);
    assert_eq!(fs::read(live.join("master.key"))?, b"bad");
    assert_eq!(fs::read_dir(root.path())?.count(), 1);

    fs::remove_file(live.join("master.key"))?;
    let recovered = open(&live)?;
    let Some(StorageRecovery::ResetFromBackup { backup_dir }) = recovered.recovery else {
        return Err("missing key beside an existing history must recover with a warning".into());
    };
    assert_eq!(fs::read(backup_dir.join("history.db"))?, db);
    assert_eq!(recovered.repo.retention_entries()?, []);
    Ok(())
}

fn write_blob(
    store: &mut OpenedStorage,
    pixels: &RgbaImage,
    limit: u32,
) -> Result<StoredImage, Box<dyn Error>> {
    match store.blobs.write(pixels, limit)? {
        BlobWrite::Stored(blob) => Ok(blob),
        BlobWrite::TooLarge => Err("image unexpectedly exceeded cap".into()),
    }
}

#[test]
fn test_image_blob_cap_lru_shrink_and_orphan_sweep() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let mut state = 0x12_34_56_78_u32;
    let mut samples = Vec::new();
    for _ in 0..600 * 600 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        samples.extend_from_slice(&state.to_le_bytes());
    }
    let noisy = RgbaImage::new(600, 600, samples)?;
    let blobs_dir = root.path().join("blobs");
    assert_eq!(store.blobs.write(&noisy, 1)?, BlobWrite::TooLarge);
    assert_eq!(fs::read_dir(&blobs_dir)?.count(), 0);
    let larger_limit = write_blob(&mut store, &noisy, 2)?;
    assert!(larger_limit.byte_size > 1024 * 1024);
    assert_eq!(store.blobs.read(&larger_limit.id)?, noisy);

    let small = RgbaImage::new(5, 5, vec![91; 100])?;
    let mut ids = Vec::new();
    let mut previews = Vec::new();
    for _ in 0..30 {
        let id = write_blob(&mut store, &small, 1)?.id;
        previews.push(store.blobs.decode_preview_cached(&id)?);
        ids.push(id);
    }
    assert!(Arc::ptr_eq(
        &previews[6],
        &store.blobs.decode_preview_cached(&ids[6])?
    ));
    assert!(!Arc::ptr_eq(
        &previews[5],
        &store.blobs.decode_preview_cached(&ids[5])?
    ));
    store.blobs.shrink_cache_on_hide();
    assert!(!Arc::ptr_eq(
        &previews[29],
        &store.blobs.decode_preview_cached(&ids[29])?
    ));
    assert_eq!(store.blobs.read(&ids[29])?, small);

    let orphan = blobs_dir.join("orphan.enc");
    let unrelated = blobs_dir.join("keep.txt");
    fs::write(&orphan, b"orphan")?;
    fs::write(&unrelated, b"unrelated")?;
    store.repo.insert(new_clip(1, image_payload(&ids[29]))?)?;
    assert_eq!(
        store
            .blobs
            .sweep_orphans(&store.repo.referenced_blob_ids()?)?,
        31
    );
    assert!(!orphan.exists());
    assert!(unrelated.exists());
    assert_eq!(store.blobs.read(&ids[29])?, small);
    store.blobs.delete(&ids[29])?;
    store.blobs.delete(&ids[29])?;
    assert!(store.blobs.decode_preview_cached(&ids[29]).is_err());
    Ok(())
}

#[test]
fn previews_evict_by_bytes_and_blob_ciphertext_does_not_move_between_ids() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let pixels = RgbaImage::new(2048, 2048, vec![0; 16 * 1024 * 1024])?;
    let first = write_blob(&mut store, &pixels, 1)?.id;
    let second = write_blob(&mut store, &pixels, 1)?.id;
    let third = write_blob(&mut store, &pixels, 1)?.id;
    let first_preview = store.blobs.decode_preview_cached(&first)?;
    let second_preview = store.blobs.decode_preview_cached(&second)?;
    assert_eq!(*store.blobs.decode_preview_cached(&third)?, pixels);
    assert!(Arc::ptr_eq(
        &second_preview,
        &store.blobs.decode_preview_cached(&second)?
    ));
    assert!(!Arc::ptr_eq(
        &first_preview,
        &store.blobs.decode_preview_cached(&first)?
    ));

    let blob_path = |id: &BlobId| {
        root.path()
            .join("blobs")
            .join(format!("{}.enc", id.as_str()))
    };
    let bytes = fs::read(blob_path(&first))?;
    assert!(
        !bytes
            .windows(8)
            .any(|window| window == b"\x89PNG\r\n\x1a\n")
    );
    fs::write(blob_path(&second), bytes)?;
    assert!(matches!(
        store.blobs.read(&second),
        Err(StorageError::CiphertextTampered)
    ));
    Ok(())
}

#[test]
fn disk_icon_cache_roundtrips_under_a_safe_path() -> TestResult {
    let root = TempDir::new()?;
    let dir = root.path().join("icons");
    let mut cache = DiskIconCache::new(dir.clone());
    let pixels = RgbaImage::new(32, 32, vec![230; 4096])?;
    let key = "../never-a-file-name";
    assert_eq!(cache.read(key)?, None);
    cache.write(key, &pixels)?;
    assert_eq!(cache.read(key)?, Some(pixels.clone()));
    assert_eq!(DiskIconCache::new(dir.clone()).read(key)?, Some(pixels));
    assert_eq!(fs::read_dir(dir)?.count(), 1);
    assert!(!root.path().join("never-a-file-name.png").exists());
    Ok(())
}

#[test]
fn cover_thumbnail_center_crops_and_handles_small_images() -> TestResult {
    // 200x100 landscape: left/right 50px bands are red, center 100x100 square is green.
    let mut landscape = Vec::with_capacity(200 * 100 * 4);
    for _y in 0..100 {
        for x in 0..200 {
            if (50..150).contains(&x) {
                landscape.extend_from_slice(&[0, 200, 0, 255]);
            } else {
                landscape.extend_from_slice(&[200, 0, 0, 255]);
            }
        }
    }
    let thumb = build_cover_thumbnail(&RgbaImage::new(200, 100, landscape)?, THUMB_SIDE)?;
    assert_eq!((thumb.width(), thumb.height()), (THUMB_SIDE, THUMB_SIDE));
    assert!(
        thumb
            .rgba()
            .chunks_exact(4)
            .all(|px| px == [0, 200, 0, 255])
    );

    // 1x1 and 4x4 small images upscale cleanly to 48x48.
    let one_px = RgbaImage::new(1, 1, vec![10, 20, 30, 255])?;
    let up_one = build_cover_thumbnail(&one_px, THUMB_SIDE)?;
    assert_eq!((up_one.width(), up_one.height()), (THUMB_SIDE, THUMB_SIDE));
    assert!(
        up_one
            .rgba()
            .chunks_exact(4)
            .all(|px| px == [10, 20, 30, 255])
    );

    let small = RgbaImage::new(4, 4, vec![42; 4 * 4 * 4])?;
    let up_small = build_cover_thumbnail(&small, THUMB_SIDE)?;
    assert_eq!(
        (up_small.width(), up_small.height()),
        (THUMB_SIDE, THUMB_SIDE)
    );
    assert!(
        up_small
            .rgba()
            .chunks_exact(4)
            .all(|px| px == [42, 42, 42, 42])
    );

    assert!(matches!(
        build_cover_thumbnail(&one_px, 0),
        Err(StorageError::InvalidImage)
    ));
    assert!(matches!(
        build_cover_thumbnail(&one_px, 6_000),
        Err(StorageError::ImageExceedsLimit)
    ));
    Ok(())
}

#[test]
fn encrypted_thumbnails_support_fresh_write_legacy_fallback_delete_and_sweep() -> TestResult {
    let root = TempDir::new()?;
    let mut store = open(root.path())?;
    let blobs_dir = root.path().join("blobs");

    // 1. Fresh write creates encrypted .thumb.enc alongside .enc.
    let pixels = RgbaImage::new(96, 96, vec![120; 96 * 96 * 4])?;
    let first = write_blob(&mut store, &pixels, 2)?.id;
    let first_thumb_path = blobs_dir.join(format!("{}.thumb.enc", first.as_str()));
    assert!(first_thumb_path.is_file());
    let thumb_bytes = fs::read(&first_thumb_path)?;
    assert!(
        !thumb_bytes
            .windows(8)
            .any(|window| window == b"\x89PNG\r\n\x1a\n")
    );

    let cached_thumb = store.blobs.decode_thumbnail_cached(&first)?;
    assert_eq!(
        (cached_thumb.width(), cached_thumb.height()),
        (THUMB_SIDE, THUMB_SIDE)
    );
    // shrink_cache_on_hide must NOT evict thumb_cache.
    store.blobs.shrink_cache_on_hide();
    assert!(Arc::ptr_eq(
        &cached_thumb,
        &store.blobs.decode_thumbnail_cached(&first)?
    ));

    // 2. Legacy blob fallback (missing .thumb.enc) regenerates and persists .thumb.enc.
    let second = write_blob(&mut store, &pixels, 2)?.id;
    let second_thumb_path = blobs_dir.join(format!("{}.thumb.enc", second.as_str()));
    fs::remove_file(&second_thumb_path)?;
    assert!(!second_thumb_path.exists());
    let regenerated = store.blobs.decode_thumbnail_cached(&second)?;
    assert_eq!(
        (regenerated.width(), regenerated.height()),
        (THUMB_SIDE, THUMB_SIDE)
    );
    assert!(second_thumb_path.is_file());

    // Swapping ciphertext between IDs fails AAD authentication on fresh store.
    let reopened = open(root.path())?;
    fs::write(&second_thumb_path, &thumb_bytes)?;
    assert!(matches!(
        reopened.blobs.decode_thumbnail_cached(&second),
        Err(StorageError::CiphertextTampered)
    ));
    drop(reopened);

    // 3. Delete removes both .enc and .thumb.enc.
    store.blobs.delete(&second)?;
    assert!(!blobs_dir.join(format!("{}.enc", second.as_str())).exists());
    assert!(!second_thumb_path.exists());

    // 4. Sweep removes orphaned .enc + .thumb.enc AND lone orphaned .thumb.enc.
    let lone_thumb = blobs_dir.join("loneorphan.thumb.enc");
    fs::write(&lone_thumb, b"orphan thumb")?;
    let keep = write_blob(&mut store, &pixels, 2)?.id;
    store.repo.insert(new_clip(1, image_payload(&keep))?)?;
    // Unreferenced: `first` (has .enc + .thumb.enc) and `loneorphan` (lone .thumb.enc) = 2.
    assert_eq!(
        store
            .blobs
            .sweep_orphans(&store.repo.referenced_blob_ids()?)?,
        2
    );
    assert!(!first_thumb_path.exists());
    assert!(!blobs_dir.join(format!("{}.enc", first.as_str())).exists());
    assert!(!lone_thumb.exists());
    assert!(blobs_dir.join(format!("{}.enc", keep.as_str())).is_file());
    assert!(
        blobs_dir
            .join(format!("{}.thumb.enc", keep.as_str()))
            .is_file()
    );
    Ok(())
}

#[test]
fn disk_link_preview_cache_roundtrips_favicons_pages_and_clear() -> TestResult {
    let root = TempDir::new()?;
    let cache_dir = root.path().join("link_previews");
    let cache = DiskLinkPreviewCache::new(cache_dir.clone());

    // Favicon roundtrip (memory + reload from disk + case-insensitive host).
    let icon = RgbaImage::new(32, 32, vec![180; 32 * 32 * 4])?;
    assert_eq!(cache.read_favicon("example.com")?, None);
    cache.write_favicon("Example.COM", &icon)?;
    assert_eq!(cache.read_favicon("example.com")?, Some(icon.clone()));
    assert_eq!(
        DiskLinkPreviewCache::new(cache_dir.clone()).read_favicon("example.com")?,
        Some(icon)
    );
    let bad_icon = RgbaImage::new(16, 16, vec![1; 16 * 16 * 4])?;
    assert!(matches!(
        cache.write_favicon("example.com", &bad_icon),
        Err(StorageError::InvalidImage)
    ));

    // Page + OG image roundtrip (memory + fresh reload from disk).
    let url = "https://example.com/articles/rust";
    let og_image = RgbaImage::new(320, 180, vec![90; 320 * 180 * 4])?;
    let page = CachedLinkPage {
        title: Some("Rust Article".to_owned()),
        description: Some("Systems programming".to_owned()),
        og_image: Some(og_image),
    };
    assert_eq!(cache.read_page(url)?, None);
    cache.write_page(url, &page)?;
    let hit_first = cache.read_page(url)?.expect("cached page hit");
    let hit_second = cache.read_page(url)?.expect("second cached page hit");
    assert_eq!(hit_first.as_ref(), &page);
    assert!(Arc::ptr_eq(&hit_first, &hit_second));
    assert_eq!(
        DiskLinkPreviewCache::new(cache_dir.clone())
            .read_page(url)?
            .as_deref(),
        Some(&page)
    );

    // Overwriting page without OG image clears stale .png on disk.
    let no_img_page = CachedLinkPage {
        title: Some("Updated Title".to_owned()),
        description: None,
        og_image: None,
    };
    cache.write_page(url, &no_img_page)?;
    assert_eq!(
        DiskLinkPreviewCache::new(cache_dir.clone())
            .read_page(url)?
            .as_deref(),
        Some(&no_img_page)
    );

    // Oversized OG image is rejected.
    let oversized_og = RgbaImage::new(641, 360, vec![1; 641 * 360 * 4])?;
    let oversized_page = CachedLinkPage {
        title: Some("Big".to_owned()),
        description: None,
        og_image: Some(oversized_og),
    };
    assert!(matches!(
        cache.write_page(url, &oversized_page),
        Err(StorageError::ImageExceedsLimit)
    ));

    // Clear removes both in-memory entries and disk files.
    cache.clear()?;
    assert_eq!(cache.read_favicon("example.com")?, None);
    assert_eq!(cache.read_page(url)?, None);
    assert!(!cache_dir.join("favicons").exists());
    assert!(!cache_dir.join("pages").exists());
    Ok(())
}

#[test]
fn disk_link_preview_cache_handles_high_entropy_og_png_and_prunes_disk_entries() -> TestResult {
    let root = TempDir::new()?;
    let cache_dir = root.path().join("link_previews");
    let cache = DiskLinkPreviewCache::new(cache_dir.clone());

    // 640x360 high-entropy RGBA8 PNG (>512 KiB encoded, <1 MiB limit) roundtrips cleanly.
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut noisy = Vec::with_capacity(640 * 360 * 4);
    for _ in 0..(640 * 360) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bytes = state.to_le_bytes();
        noisy.extend_from_slice(&[bytes[0], bytes[1], bytes[2], 255]);
    }
    let high_entropy_og = RgbaImage::new(640, 360, noisy)?;
    let url = "https://example.com/high-entropy-card";
    let page = CachedLinkPage {
        title: Some("High Entropy".to_owned()),
        description: Some("Lossless 640x360 PNG".to_owned()),
        og_image: Some(high_entropy_og),
    };
    cache.write_page(url, &page)?;
    assert_eq!(
        DiskLinkPreviewCache::new(cache_dir.clone())
            .read_page(url)?
            .as_deref(),
        Some(&page)
    );

    // Writing >256 favicons prunes disk directory to <=256 files.
    let icon = RgbaImage::new(32, 32, vec![77; 32 * 32 * 4])?;
    for idx in 0..265 {
        cache.write_favicon(&format!("host{idx}.example.com"), &icon)?;
    }
    let favicon_files = fs::read_dir(cache_dir.join("favicons"))?
        .filter_map(Result::ok)
        .count();
    assert!(
        favicon_files <= 256,
        "expected <=256 favicon files on disk, got {favicon_files}"
    );
    assert!(cache.read_favicon("host264.example.com")?.is_some());

    // Writing >128 page sets prunes disk directory to <=128 page sets.
    cache.clear()?;
    for idx in 0..135 {
        let entry = CachedLinkPage {
            title: Some(format!("Page {idx}")),
            description: None,
            og_image: None,
        };
        cache.write_page(&format!("https://example.com/p/{idx}"), &entry)?;
    }
    let page_files = fs::read_dir(cache_dir.join("pages"))?
        .filter_map(Result::ok)
        .count();
    assert!(
        page_files <= 128,
        "expected <=128 page metadata files on disk, got {page_files}"
    );
    assert!(cache.read_page("https://example.com/p/134")?.is_some());
    Ok(())
}
