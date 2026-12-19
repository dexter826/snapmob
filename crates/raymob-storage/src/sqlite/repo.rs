use std::{collections::HashSet, path::Path, sync::Arc};

use raymob_core::{
    domain::{BlobId, ClipId, ClipItem, ClipPayload, ContentHash, SourceAppInfo},
    ports::{DeletedClip, HistoryRepository, InsertError, NewClip, RetentionEntry},
};
use rusqlite::{
    Connection, OptionalExtension, Params, Row, Transaction, TransactionBehavior, params,
};

use super::{
    migrations,
    record::{
        blob_ref, content_type_code, decrypt_payload, decrypt_source, encrypt_payload,
        encrypt_source,
    },
};
use crate::{CryptoBox, StorageError};

const ITEM_COLUMNS: &str =
    "id, content_hash, content_type, payload_ciphertext, search_text_ciphertext,
    blob_id, is_pinned, times_copied, first_copied_at, last_copied_at";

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
        let mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::WalUnavailable);
        }
        connection.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL;")?;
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
        let mut ids = HashSet::new();
        self.visit(&mut |item| {
            if let ClipPayload::Image { blob_id, .. } = &item.payload {
                ids.insert(blob_id.clone());
            }
        })?;
        Ok(ids)
    }
}

impl HistoryRepository for SqliteHistoryRepository {
    type Error = StorageError;

    fn get(&self, id: ClipId) -> Result<Option<ClipItem>, Self::Error> {
        select_item(&self.connection, &self.crypto, "id", [id.value()])
    }

    fn visit(&self, visit: &mut dyn FnMut(&ClipItem)) -> Result<(), Self::Error> {
        let mut statement = self
            .connection
            .prepare(&format!("SELECT {ITEM_COLUMNS} FROM clip_items"))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            visit(&decode_row(row, &self.crypto)?);
        }
        Ok(())
    }

    fn retention_entries(&self) -> Result<Vec<RetentionEntry>, Self::Error> {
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
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| InsertError::Uncommitted(error.into()))?;
        let item =
            insert_row(&transaction, &self.crypto, clip).map_err(InsertError::Uncommitted)?;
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
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut item) = select_item(
            &transaction,
            &self.crypto,
            "content_hash",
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
            params![item.times_copied, item.last_copied_at, source_ciphertext, item.id.value()],
        )?;
        transaction.commit()?;
        Ok(Some(item))
    }

    fn toggle_pin(&mut self, id: ClipId) -> Result<Option<ClipItem>, Self::Error> {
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
        update_item(
            &mut self.connection,
            &self.crypto,
            id,
            "UPDATE clip_items SET last_copied_at = ?2 WHERE id = ?1",
            [id.value(), recalled_at_ms],
        )
    }

    fn delete(&mut self, ids: &[ClipId]) -> Result<Vec<DeletedClip>, Self::Error> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut deleted = Vec::new();
        for &id in ids {
            let blob: Option<Option<String>> = transaction
                .query_row(
                    "DELETE FROM clip_items WHERE id = ?1 RETURNING blob_id",
                    [id.value()],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(blob) = blob else { continue };
            let unreferenced_blob = if let Some(blob) = blob {
                let referenced: bool = transaction.query_row(
                    "SELECT EXISTS (SELECT 1 FROM clip_items WHERE blob_id = ?1)",
                    [&blob],
                    |row| row.get(0),
                )?;
                if referenced {
                    None
                } else {
                    Some(BlobId::new(&blob)?)
                }
            } else {
                None
            };
            deleted.push(DeletedClip {
                id,
                unreferenced_blob,
            });
        }
        transaction.commit()?;
        Ok(deleted)
    }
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
            content_type_code(item.content_type),
            blob_ref(&item.payload),
            id.value()
        ],
    )?;
    Ok(item)
}

fn select_item(
    connection: &Connection,
    crypto: &CryptoBox,
    column: &str,
    params: impl Params,
) -> Result<Option<ClipItem>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT {ITEM_COLUMNS} FROM clip_items WHERE {column} = ?1"
    ))?;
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
    transaction.execute(sql, params)?;
    let item = select_item(&transaction, crypto, "id", [id.value()])?;
    transaction.commit()?;
    Ok(item)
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
    let payload = decrypt_payload(crypto, id, &content_hash, payload_ciphertext)?;
    let source_app = decrypt_source(crypto, id, &content_hash, source_ciphertext)?;
    let column_blob: Option<String> = row.get(5)?;
    let mut item = NewClip {
        content_hash,
        payload,
        source_app,
        copied_at_ms: row.get(8)?,
    }
    .with_id(id);
    if content_type_code(item.content_type) != row.get::<_, i64>(2)?
        || blob_ref(&item.payload) != column_blob.as_deref()
    {
        return Err(StorageError::InvalidRow);
    }
    item.is_pinned = row.get(6)?;
    item.times_copied = row.get(7)?;
    item.last_copied_at = row.get(9)?;
    Ok(item)
}
