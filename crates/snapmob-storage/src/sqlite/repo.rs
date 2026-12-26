use std::{collections::HashSet, path::Path, sync::Arc, time::Duration};

use rusqlite::{Connection, Params, Row, Transaction, TransactionBehavior, limits::Limit, params};
use snapmob_core::{
    domain::{BlobId, ClipId, ClipItem, ClipPayload, ContentHash, SourceAppInfo},
    ports::{DeletedClip, HistoryRepository, InsertError, NewClip, RetentionEntry},
};

use super::{
    migrations,
    record::{
        MAX_ROW_BYTES, blob_ref, check_ciphertext_sizes, content_type_code, decrypt_payload,
        decrypt_source, encrypt_payload, encrypt_source,
    },
};
use crate::{CryptoBox, StorageError};

macro_rules! item_columns {
    () => {
        "id, content_hash, content_type, payload_ciphertext, search_text_ciphertext, \
         blob_id, is_pinned, times_copied, first_copied_at, last_copied_at"
    };
}

const SELECT_ALL_ITEMS_SQL: &str = concat!("SELECT ", item_columns!(), " FROM clip_items");
const SELECT_ITEM_BY_ID_SQL: &str =
    concat!("SELECT ", item_columns!(), " FROM clip_items WHERE id = ?1");
const SELECT_ITEM_BY_HASH_SQL: &str = concat!(
    "SELECT ",
    item_columns!(),
    " FROM clip_items WHERE content_hash = ?1"
);
const SELECT_ITEMS_BY_BLOB_ID_SQL: &str = concat!(
    "SELECT ",
    item_columns!(),
    " FROM clip_items WHERE blob_id = ?1"
);

#[derive(Clone, Copy)]
enum LookupColumn {
    Id,
    ContentHash,
}

impl LookupColumn {
    const fn select_sql(self) -> &'static str {
        match self {
            Self::Id => SELECT_ITEM_BY_ID_SQL,
            Self::ContentHash => SELECT_ITEM_BY_HASH_SQL,
        }
    }
}

pub struct SqliteHistoryRepository {
    connection: Connection,
    crypto: Arc<CryptoBox>,
}

impl SqliteHistoryRepository {
    /// Open the active SQLite store, applying supported migrations.
    ///
    /// # Errors
    /// Returns a database error, or refuses an unsupported schema or unavailable WAL mode.
    pub fn open(db_path: &Path, crypto: Arc<CryptoBox>) -> Result<Self, StorageError> {
        let mut connection = Connection::open(db_path)?;
        let max_row = i32::try_from(MAX_ROW_BYTES).map_err(|_| StorageError::RecordTooLarge)?;
        connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, max_row)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        let mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::WalUnavailable);
        }
        connection.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA synchronous = FULL;
             PRAGMA secure_delete = ON;
             PRAGMA temp_store = MEMORY;",
        )?;
        let secure_delete: i64 =
            connection.pragma_query_value(None, "secure_delete", |row| row.get(0))?;
        let temp_store: i64 =
            connection.pragma_query_value(None, "temp_store", |row| row.get(0))?;
        if secure_delete != 1 || temp_store != 2 {
            return Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
                Some(format!(
                    "required SQLite hardening PRAGMAs did not take effect (secure_delete={secure_delete}, temp_store={temp_store})"
                )),
            )));
        }
        let integrity: String =
            connection.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        if !integrity.eq_ignore_ascii_case("ok") {
            return Err(StorageError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some(integrity),
            )));
        }
        migrations::migrate(&mut connection)?;
        Ok(Self { connection, crypto })
    }

    pub(crate) fn close(self) -> Result<(), StorageError> {
        self.connection.close().map_err(|(_, error)| error.into())
    }

    /// Authenticate the complete set of committed blob references. Sweep only on success and
    /// while the worker has exclusive ownership of repository and blob writes.
    ///
    /// # Errors
    /// Returns a read or validation error without exposing a partial set.
    pub fn referenced_blob_ids(&self) -> Result<HashSet<BlobId>, StorageError> {
        self.ensure_autocommit()?;
        collect_references(&self.connection, &self.crypto)
    }

    fn ensure_autocommit(&self) -> Result<(), StorageError> {
        if self.connection.is_autocommit() {
            Ok(())
        } else {
            Err(StorageError::UncommittedTransaction)
        }
    }
}

impl HistoryRepository for SqliteHistoryRepository {
    type Error = StorageError;

    fn get(&self, id: ClipId) -> Result<Option<ClipItem>, Self::Error> {
        self.ensure_autocommit()?;
        select_item(
            &self.connection,
            &self.crypto,
            LookupColumn::Id,
            [id.value()],
        )
    }

    fn visit(&self, visit: &mut dyn FnMut(&ClipItem)) -> Result<(), Self::Error> {
        self.ensure_autocommit()?;
        visit_rows(&self.connection, &self.crypto, visit)
    }

    fn retention_entries(&self) -> Result<Vec<RetentionEntry>, Self::Error> {
        self.ensure_autocommit()?;
        let mut statement = self
            .connection
            .prepare("SELECT id, last_copied_at, is_pinned FROM clip_items")?;
        let mut rows = statement.query([])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            entries.push(RetentionEntry {
                id: ClipId::new(row.get(0)?)?,
                last_copied_at: row.get(1)?,
                is_pinned: row.get(2)?,
            });
        }
        Ok(entries)
    }

    fn insert(&mut self, clip: NewClip) -> Result<ClipItem, InsertError<Self::Error>> {
        self.ensure_autocommit().map_err(InsertError::Unknown)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| InsertError::Uncommitted(error.into()))?;
        let item = match insert_row(&transaction, &self.crypto, clip) {
            Ok(item) => item,
            Err(error) => {
                transaction
                    .rollback()
                    .map_err(|error| InsertError::Unknown(error.into()))?;
                return Err(InsertError::Uncommitted(error));
            }
        };
        transaction
            .commit()
            .map_err(|error| InsertError::Unknown(error.into()))?;
        Ok(item)
    }

    fn record_duplicate(
        &mut self,
        hash: &ContentHash,
        source_app: &SourceAppInfo,
        copied_at_ms: i64,
    ) -> Result<Option<ClipItem>, Self::Error> {
        self.ensure_autocommit()?;
        // Read-only probe first so unique clipboard captures avoid acquiring a SQLite write lock.
        if select_item(
            &self.connection,
            &self.crypto,
            LookupColumn::ContentHash,
            [hash.as_bytes()],
        )?
        .is_none()
        {
            return Ok(None);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let outcome = (|| -> Result<Option<ClipItem>, StorageError> {
            let Some(mut item) = select_item(
                &transaction,
                &self.crypto,
                LookupColumn::ContentHash,
                [hash.as_bytes()],
            )?
            else {
                return Ok(None);
            };
            let source_ciphertext = encrypt_source(&self.crypto, item.id, hash, source_app)?;
            item.promote_duplicate(source_app.clone(), copied_at_ms);
            transaction.execute(
                "UPDATE clip_items SET times_copied = ?1, last_copied_at = ?2, search_text_ciphertext = ?3
                 WHERE id = ?4",
                params![
                    item.times_copied,
                    item.last_copied_at,
                    source_ciphertext,
                    item.id.value()
                ],
            )?;
            Ok(Some(item))
        })();
        match outcome {
            Ok(Some(item)) => {
                transaction.commit()?;
                Ok(Some(item))
            }
            Ok(None) => {
                transaction.finish()?;
                Ok(None)
            }
            Err(error) => {
                transaction.finish()?;
                Err(error)
            }
        }
    }

    fn toggle_pin(&mut self, id: ClipId) -> Result<Option<ClipItem>, Self::Error> {
        self.ensure_autocommit()?;
        update_item(
            &mut self.connection,
            &self.crypto,
            id,
            "UPDATE clip_items SET is_pinned = NOT is_pinned WHERE id = ?1",
            [id.value()],
        )
    }

    fn promote_on_recall(
        &mut self,
        id: ClipId,
        recalled_at_ms: i64,
    ) -> Result<Option<ClipItem>, Self::Error> {
        self.ensure_autocommit()?;
        update_item(
            &mut self.connection,
            &self.crypto,
            id,
            "UPDATE clip_items SET last_copied_at = ?2 WHERE id = ?1",
            [id.value(), recalled_at_ms],
        )
    }

    fn delete(&mut self, ids: &[ClipId]) -> Result<Vec<DeletedClip>, Self::Error> {
        self.ensure_autocommit()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = (|| -> Result<Vec<DeletedClip>, StorageError> {
            let mut deleted = Vec::new();
            for &id in ids {
                let Some(item) =
                    select_item(&transaction, &self.crypto, LookupColumn::Id, [id.value()])?
                else {
                    continue;
                };
                let unreferenced_blob = match item.payload {
                    ClipPayload::Image { blob_id, .. } => Some(blob_id),
                    _ => None,
                };
                if transaction.execute("DELETE FROM clip_items WHERE id = ?1", [id.value()])? != 1 {
                    return Err(StorageError::InvalidRow);
                }
                deleted.push(DeletedClip {
                    id,
                    unreferenced_blob,
                });
            }

            let mut checked_blobs: HashSet<BlobId> = HashSet::new();
            for clip in &mut deleted {
                let Some(blob) = clip.unreferenced_blob.as_ref() else {
                    continue;
                };
                // Assign each distinct blob at most once across the batch, and verify via the
                // indexed `clip_items_blob` query whether any remaining row still references it.
                if !checked_blobs.insert(blob.clone())
                    || has_remaining_blob_reference(&transaction, &self.crypto, blob)?
                {
                    clip.unreferenced_blob = None;
                }
            }
            Ok(deleted)
        })();
        match result {
            Ok(deleted) => {
                transaction.commit()?;
                Ok(deleted)
            }
            Err(error) => {
                transaction.finish()?;
                Err(error)
            }
        }
    }
}

fn has_remaining_blob_reference(
    connection: &Connection,
    crypto: &CryptoBox,
    blob_id: &BlobId,
) -> Result<bool, StorageError> {
    let mut statement = connection.prepare_cached(SELECT_ITEMS_BY_BLOB_ID_SQL)?;
    let mut rows = statement.query([blob_id.as_str()])?;
    let mut referenced = false;
    while let Some(row) = rows.next()? {
        let item = decode_row(row, crypto)?;
        if matches!(&item.payload, ClipPayload::Image { blob_id: id, .. } if id == blob_id) {
            referenced = true;
        }
    }
    Ok(referenced)
}

fn visit_rows(
    connection: &Connection,
    crypto: &CryptoBox,
    visit: &mut dyn FnMut(&ClipItem),
) -> Result<(), StorageError> {
    let mut statement = connection.prepare(SELECT_ALL_ITEMS_SQL)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        visit(&decode_row(row, crypto)?);
    }
    Ok(())
}

fn collect_references(
    connection: &Connection,
    crypto: &CryptoBox,
) -> Result<HashSet<BlobId>, StorageError> {
    let mut ids = HashSet::new();
    visit_rows(connection, crypto, &mut |item| {
        if let ClipPayload::Image { blob_id, .. } = &item.payload {
            ids.insert(blob_id.clone());
        }
    })?;
    Ok(ids)
}

fn insert_row(
    transaction: &Transaction<'_>,
    crypto: &CryptoBox,
    clip: NewClip,
) -> Result<ClipItem, StorageError> {
    // Allocate the ID before encrypting; empty placeholders exist only inside this transaction.
    let id = ClipId::new(transaction.query_row(
        "INSERT INTO clip_items (content_hash, content_type, blob_id, payload_ciphertext,
            search_text_ciphertext, first_copied_at, last_copied_at)
         VALUES (?1, 0, NULL, X'', X'', ?2, ?2) RETURNING id",
        params![clip.content_hash.as_bytes(), clip.copied_at_ms],
        |row| row.get(0),
    )?)?;
    let item = clip.with_id(id);
    let payload = encrypt_payload(crypto, id, &item.content_hash, &item.payload)?;
    let source = encrypt_source(crypto, id, &item.content_hash, &item.source_app)?;
    transaction.execute(
        "UPDATE clip_items SET payload_ciphertext = ?1, search_text_ciphertext = ?2,
            content_type = ?3, blob_id = ?4 WHERE id = ?5",
        params![
            payload,
            source,
            content_type_code(item.content_type()),
            blob_ref(&item.payload),
            id.value()
        ],
    )?;
    Ok(item)
}

fn select_item(
    connection: &Connection,
    crypto: &CryptoBox,
    column: LookupColumn,
    params: impl Params,
) -> Result<Option<ClipItem>, StorageError> {
    let mut statement = connection.prepare_cached(column.select_sql())?;
    let mut rows = statement.query(params)?;
    rows.next()?.map(|row| decode_row(row, crypto)).transpose()
}

fn update_item(
    connection: &mut Connection,
    crypto: &CryptoBox,
    id: ClipId,
    sql: &str,
    params: impl Params,
) -> Result<Option<ClipItem>, StorageError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let result = (|| -> Result<Option<ClipItem>, StorageError> {
        transaction.execute(sql, params)?;
        select_item(&transaction, crypto, LookupColumn::Id, [id.value()])
    })();
    match result {
        Ok(item) => {
            transaction.commit()?;
            Ok(item)
        }
        Err(error) => {
            transaction.finish()?;
            Err(error)
        }
    }
}

fn decode_row(row: &Row<'_>, crypto: &CryptoBox) -> Result<ClipItem, StorageError> {
    let id = ClipId::new(row.get(0)?)?;
    let hash_bytes = row
        .get_ref(1)?
        .as_blob()
        .map_err(|_| StorageError::InvalidRow)?;
    let content_hash = ContentHash::new(
        hash_bytes
            .try_into()
            .map_err(|_| StorageError::InvalidRow)?,
    );
    let payload_ciphertext = row
        .get_ref(3)?
        .as_blob()
        .map_err(|_| StorageError::InvalidRow)?;
    let source_ciphertext = row
        .get_ref(4)?
        .as_blob()
        .map_err(|_| StorageError::InvalidRow)?;
    check_ciphertext_sizes(payload_ciphertext, source_ciphertext)?;
    let payload = decrypt_payload(crypto, id, &content_hash, payload_ciphertext)?;
    let source_app = decrypt_source(crypto, id, &content_hash, source_ciphertext)?;
    let column_blob = row
        .get_ref(5)?
        .as_str_or_null()
        .map_err(|_| StorageError::InvalidRow)?;
    let mut item = NewClip {
        content_hash,
        payload,
        source_app,
        copied_at_ms: row.get(8)?,
    }
    .with_id(id);
    if content_type_code(item.content_type()) != row.get::<_, i64>(2)?
        || blob_ref(&item.payload) != column_blob
    {
        return Err(StorageError::InvalidRow);
    }
    item.is_pinned = row.get(6)?;
    item.times_copied = row.get(7)?;
    item.last_copied_at = row.get(9)?;
    Ok(item)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snapmob_core::ports::{SecretStore, SecretStoreError, Zeroizing};

    struct FakeSecretStore;

    impl SecretStore for FakeSecretStore {
        fn protect(&self, data: &[u8]) -> Result<Vec<u8>, SecretStoreError> {
            Ok(data.iter().map(|byte| byte ^ 0xa5).collect())
        }

        fn unprotect(&self, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretStoreError> {
            self.protect(data).map(Zeroizing::new)
        }
    }

    #[test]
    fn a_connection_left_in_a_transaction_cannot_read_or_write_history()
    -> Result<(), Box<dyn std::error::Error>> {
        use snapmob_core::domain::ExeName;

        let root = tempfile::tempdir()?;
        let crypto = CryptoBox::open_or_init(&root.path().join("master.key"), &FakeSecretStore)?;
        let mut repo =
            SqliteHistoryRepository::open(&root.path().join("history.db"), Arc::new(crypto))?;
        let new_clip = || -> Result<NewClip, snapmob_core::CoreError> {
            Ok(NewClip {
                content_hash: ContentHash::new([7; 32]),
                payload: ClipPayload::Image {
                    blob_id: BlobId::new("pending")?,
                    width: 1,
                    height: 1,
                    byte_size: 100,
                },
                source_app: SourceAppInfo {
                    exe_name: ExeName::parse("test.exe")?,
                    display_name: String::new(),
                    exe_path: None,
                    icon_key: None,
                },
                copied_at_ms: 0,
            })
        };
        let id = repo.insert(new_clip()?)?.id;
        repo.connection
            .execute_batch("BEGIN IMMEDIATE; UPDATE clip_items SET is_pinned = 1")?;
        let mut visited = false;
        assert!(repo.get(id).is_err());
        assert!(repo.visit(&mut |_| visited = true).is_err());
        assert!(!visited);
        assert!(repo.retention_entries().is_err());
        assert!(repo.referenced_blob_ids().is_err());
        assert!(matches!(
            repo.insert(new_clip()?),
            Err(InsertError::Unknown(_))
        ));
        assert!(repo.delete(&[id]).is_err());
        assert!(repo.toggle_pin(id).is_err());
        assert!(repo.promote_on_recall(id, 1).is_err());
        let clip = new_clip()?;
        assert!(
            repo.record_duplicate(&clip.content_hash, &clip.source_app, 1)
                .is_err()
        );
        let crypto = Arc::clone(&repo.crypto);
        drop(repo);
        let repo = SqliteHistoryRepository::open(&root.path().join("history.db"), crypto)?;
        assert!(!repo.get(id)?.ok_or("missing committed row")?.is_pinned);
        Ok(())
    }

    #[test]
    fn open_enforces_hardening_pragmas_and_indexed_blob_lookup()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let crypto = CryptoBox::open_or_init(&root.path().join("master.key"), &FakeSecretStore)?;
        let repo =
            SqliteHistoryRepository::open(&root.path().join("history.db"), Arc::new(crypto))?;

        let secure_delete: i64 =
            repo.connection
                .pragma_query_value(None, "secure_delete", |row| row.get(0))?;
        let temp_store: i64 = repo
            .connection
            .pragma_query_value(None, "temp_store", |row| row.get(0))?;
        let foreign_keys: i64 =
            repo.connection
                .pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
        let synchronous: i64 = repo
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(secure_delete, 1);
        assert_eq!(temp_store, 2);
        assert_eq!(foreign_keys, 1);
        assert_eq!(synchronous, 2);

        let mut stmt = repo
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {SELECT_ITEMS_BY_BLOB_ID_SQL}"))?;
        let plan_details: Vec<String> = stmt
            .query_map(["blob-sample"], |row| row.get::<_, String>(3))?
            .collect::<Result<_, _>>()?;
        assert!(
            plan_details
                .iter()
                .any(|detail| detail.contains("clip_items_blob")),
            "expected delete() blob reference lookup to use clip_items_blob index, got: {plan_details:?}"
        );
        Ok(())
    }
}
