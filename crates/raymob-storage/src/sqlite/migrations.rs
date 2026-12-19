use rusqlite::{Connection, TransactionBehavior};

use crate::StorageError;

pub(super) fn migrate(connection: &mut Connection) -> Result<(), StorageError> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY) STRICT;",
    )?;
    let version: i64 = transaction.query_row(
        "SELECT coalesce(max(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;
    match version {
        0 => transaction.execute_batch(
            "CREATE TABLE clip_items (
                 id INTEGER PRIMARY KEY AUTOINCREMENT CHECK(id > 0),
                 content_hash BLOB NOT NULL UNIQUE CHECK(length(content_hash) = 32),
                 content_type INTEGER NOT NULL CHECK(content_type BETWEEN 0 AND 5),
                 payload_ciphertext BLOB NOT NULL,
                 search_text_ciphertext BLOB NOT NULL,
                 blob_id TEXT,
                 is_pinned INTEGER NOT NULL DEFAULT 0 CHECK(is_pinned IN (0, 1)),
                 times_copied INTEGER NOT NULL DEFAULT 1 CHECK(times_copied BETWEEN 1 AND 4294967295),
                 first_copied_at INTEGER NOT NULL,
                 last_copied_at INTEGER NOT NULL,
                 CHECK((content_type = 4) = (blob_id IS NOT NULL))
             ) STRICT;
             CREATE INDEX clip_items_recent ON clip_items (is_pinned, last_copied_at DESC);
             CREATE INDEX clip_items_blob ON clip_items (blob_id) WHERE blob_id IS NOT NULL;
             INSERT INTO schema_migrations (version) VALUES (1);",
        )?,
        1 => {}
        other => return Err(StorageError::UnsupportedSchema(other)),
    }
    transaction.commit()?;
    Ok(())
}
