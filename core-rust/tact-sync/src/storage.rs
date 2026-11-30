//! Encrypted local clipboard history store.
//!
//! # Zero-Plaintext-On-Disk Architecture
//! - Every clipboard record is encrypted with XChaCha20-Poly1305 using a fresh
//!   192-bit random nonce and AAD binding `(id, created_at_ms, content_hash)`
//!   before being written into SQLite.
//! - A dedicated `meta` table stores an AEAD key-verification sentinel bound to
//!   the database schema version, so opening an existing store with the wrong
//!   key fails immediately with [`StorageError::InvalidKey`].
//! - When compiled with `--features sqlcipher` (on hosts with OpenSSL/Perl/NASM),
//!   full page-level SQLCipher encryption (`PRAGMA key`) is additionally enabled
//!   on top of per-record AEAD encryption.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use tact_core::crypto::{decrypt_aead, encrypt_aead, generate_nonce, CipherSuite};
use tact_core::ipc::ClipboardHistoryEntry;
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

const SCHEMA_VERSION: u32 = 1;
const KEY_CHECK_PLAINTEXT: &[u8] = b"TACTINPUT-STORAGE-KEY-CHECK-V1";
const KEY_CHECK_AAD: &[u8] = b"tactinput/v1/storage-key-check";

/// Active storage encryption backend mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageCipherBackend {
    /// Per-record XChaCha20-Poly1305 AEAD encryption + key verification header over bundled SQLite.
    AeadRecordEncryption,
    /// Page-level SQLCipher (`PRAGMA key`) combined with per-record XChaCha20-Poly1305 AEAD encryption.
    SqlCipherPlusAead,
}

/// Errors produced by encrypted local clipboard storage.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("storage encryption key verification failed (wrong key or corrupted database)")]
    InvalidKey,
    #[error("record cryptographic operation failed: {0}")]
    Crypto(String),
    #[error("record serialization failed: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("internal storage mutex poisoned")]
    LockPoisoned,
}

#[derive(Debug, Serialize, Deserialize)]
struct SecretRecordPayload {
    text: String,
    source_device_id: String,
    is_local: bool,
}

#[derive(Zeroize, ZeroizeOnDrop)]
struct StorageKey([u8; 32]);

/// Thread-safe encrypted SQLite / SQLCipher-ready local clipboard history store.
pub struct EncryptedStore {
    conn: Mutex<Connection>,
    key: StorageKey,
    backend: StorageCipherBackend,
}

impl std::fmt::Debug for EncryptedStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedStore")
            .field("backend", &self.backend)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl EncryptedStore {
    /// Open (or create) an encrypted clipboard history database on disk.
    pub fn open(path: impl AsRef<Path>, key: &[u8; 32]) -> Result<Self, StorageError> {
        let conn = Connection::open(path)?;
        Self::init(conn, *key)
    }

    /// Open an in-memory encrypted clipboard history database (for headless tests).
    pub fn open_in_memory(key: &[u8; 32]) -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn, *key)
    }

    /// Report which encryption backend is active at runtime.
    pub fn backend(&self) -> StorageCipherBackend {
        self.backend
    }

    fn init(conn: Connection, key_bytes: [u8; 32]) -> Result<Self, StorageError> {
        let backend = apply_sqlcipher_pragma_if_enabled(&conn, &key_bytes)?;

        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS meta (
                k TEXT PRIMARY KEY NOT NULL,
                v BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS clipboard_history (
                id TEXT PRIMARY KEY NOT NULL,
                created_at_ms INTEGER NOT NULL,
                content_hash TEXT NOT NULL,
                nonce BLOB NOT NULL,
                ciphertext BLOB NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_clipboard_history_created
                ON clipboard_history (created_at_ms DESC);
            CREATE INDEX IF NOT EXISTS idx_clipboard_history_hash
                ON clipboard_history (content_hash);
            "#,
        )?;

        verify_or_initialize_key_header(&conn, &key_bytes)?;

        Ok(Self {
            conn: Mutex::new(conn),
            key: StorageKey(key_bytes),
            backend,
        })
    }

    /// Insert or update an encrypted clipboard history entry.
    /// Plaintext text and source device metadata are encrypted before SQLite binding.
    pub fn insert(&self, entry: &ClipboardHistoryEntry) -> Result<(), StorageError> {
        let secret = SecretRecordPayload {
            text: entry.text.clone(),
            source_device_id: entry.source_device_id.clone(),
            is_local: entry.is_local,
        };
        let plaintext = serde_json::to_vec(&secret)?;
        let nonce = generate_nonce(CipherSuite::XChaCha20Poly1305);
        let aad = build_record_aad(&entry.id, entry.created_at_ms, &entry.content_hash);
        let ciphertext = encrypt_aead(
            CipherSuite::XChaCha20Poly1305,
            &self.key.0,
            &nonce,
            &aad,
            &plaintext,
        )
        .map_err(|e| StorageError::Crypto(e.to_string()))?;

        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        conn.execute(
            r#"
            INSERT INTO clipboard_history (id, created_at_ms, content_hash, nonce, ciphertext)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(id) DO UPDATE SET
                created_at_ms = excluded.created_at_ms,
                content_hash = excluded.content_hash,
                nonce = excluded.nonce,
                ciphertext = excluded.ciphertext
            "#,
            params![
                entry.id,
                entry.created_at_ms as i64,
                entry.content_hash,
                nonce,
                ciphertext
            ],
        )?;
        Ok(())
    }

    /// Fetch paginated decrypted clipboard history ordered newest-first.
    pub fn list(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<ClipboardHistoryEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            r#"
            SELECT id, created_at_ms, content_hash, nonce, ciphertext
            FROM clipboard_history
            ORDER BY created_at_ms DESC, rowid DESC
            LIMIT ?1 OFFSET ?2
            "#,
        )?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, Vec<u8>>(4)?,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (id, created_at_ms, content_hash, nonce, ciphertext) = row?;
            out.push(self.decrypt_row(
                id,
                created_at_ms as u64,
                content_hash,
                &nonce,
                &ciphertext,
            )?);
        }
        Ok(out)
    }

    /// Retrieve a single decrypted clipboard entry by ID.
    pub fn get(&self, id: &str) -> Result<Option<ClipboardHistoryEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let row = conn
            .query_row(
                r#"
                SELECT id, created_at_ms, content_hash, nonce, ciphertext
                FROM clipboard_history
                WHERE id = ?1
                "#,
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                        row.get::<_, Vec<u8>>(4)?,
                    ))
                },
            )
            .optional()?;

        match row {
            Some((id, created_at_ms, content_hash, nonce, ciphertext)) => Ok(Some(
                self.decrypt_row(id, created_at_ms as u64, content_hash, &nonce, &ciphertext)?,
            )),
            None => Ok(None),
        }
    }

    /// Delete an entry by ID. Returns `true` if a row was removed.
    pub fn delete(&self, id: &str) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let affected = conn.execute("DELETE FROM clipboard_history WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    /// Delete all stored clipboard history rows. Returns number of rows removed.
    pub fn clear(&self) -> Result<usize, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let affected = conn.execute("DELETE FROM clipboard_history", [])?;
        Ok(affected)
    }

    /// Return total number of entries currently stored.
    pub fn count(&self) -> Result<usize, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let cnt: i64 = conn.query_row("SELECT COUNT(*) FROM clipboard_history", [], |row| {
            row.get(0)
        })?;
        Ok(cnt.max(0) as usize)
    }

    /// Trim older history entries so at most `max_entries` newest rows remain.
    pub fn prune_to_max_entries(&self, max_entries: usize) -> Result<usize, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let affected = conn.execute(
            r#"
            DELETE FROM clipboard_history
            WHERE id NOT IN (
                SELECT id FROM clipboard_history
                ORDER BY created_at_ms DESC, rowid DESC
                LIMIT ?1
            )
            "#,
            params![max_entries as i64],
        )?;
        Ok(affected)
    }

    fn decrypt_row(
        &self,
        id: String,
        created_at_ms: u64,
        content_hash: String,
        nonce: &[u8],
        ciphertext: &[u8],
    ) -> Result<ClipboardHistoryEntry, StorageError> {
        let aad = build_record_aad(&id, created_at_ms, &content_hash);
        let plain = decrypt_aead(
            CipherSuite::XChaCha20Poly1305,
            &self.key.0,
            nonce,
            &aad,
            ciphertext,
        )
        .map_err(|_| StorageError::InvalidKey)?;
        let secret: SecretRecordPayload = serde_json::from_slice(&plain)?;
        Ok(ClipboardHistoryEntry {
            id,
            text: secret.text,
            content_hash,
            source_device_id: secret.source_device_id,
            created_at_ms,
            is_local: secret.is_local,
        })
    }
}

fn apply_sqlcipher_pragma_if_enabled(
    conn: &Connection,
    key: &[u8; 32],
) -> Result<StorageCipherBackend, StorageError> {
    #[cfg(feature = "sqlcipher")]
    {
        let mut hex_key = hex::encode(key);
        let pragma = format!("PRAGMA key = \"x'{hex_key}'\";");
        let res = conn.execute_batch(&pragma);
        hex_key.zeroize();
        res.map_err(|_| StorageError::InvalidKey)?;
        return Ok(StorageCipherBackend::SqlCipherPlusAead);
    }
    #[cfg(not(feature = "sqlcipher"))]
    {
        let _ = (conn, key);
        Ok(StorageCipherBackend::AeadRecordEncryption)
    }
}

fn verify_or_initialize_key_header(conn: &Connection, key: &[u8; 32]) -> Result<(), StorageError> {
    let existing_nonce: Option<Vec<u8>> = conn
        .query_row("SELECT v FROM meta WHERE k = 'key_check_nonce'", [], |r| {
            r.get(0)
        })
        .optional()?;
    let existing_ct: Option<Vec<u8>> = conn
        .query_row("SELECT v FROM meta WHERE k = 'key_check_ct'", [], |r| {
            r.get(0)
        })
        .optional()?;

    match (existing_nonce, existing_ct) {
        (Some(nonce), Some(ct)) => {
            let decrypted = decrypt_aead(
                CipherSuite::XChaCha20Poly1305,
                key,
                &nonce,
                KEY_CHECK_AAD,
                &ct,
            )
            .map_err(|_| StorageError::InvalidKey)?;
            if decrypted != KEY_CHECK_PLAINTEXT {
                return Err(StorageError::InvalidKey);
            }
            Ok(())
        }
        (None, None) => {
            let nonce = generate_nonce(CipherSuite::XChaCha20Poly1305);
            let ct = encrypt_aead(
                CipherSuite::XChaCha20Poly1305,
                key,
                &nonce,
                KEY_CHECK_AAD,
                KEY_CHECK_PLAINTEXT,
            )
            .map_err(|e| StorageError::Crypto(e.to_string()))?;
            conn.execute(
                "INSERT INTO meta (k, v) VALUES ('schema_version', ?1)",
                params![SCHEMA_VERSION.to_le_bytes().to_vec()],
            )?;
            conn.execute(
                "INSERT INTO meta (k, v) VALUES ('key_check_nonce', ?1)",
                params![nonce],
            )?;
            conn.execute(
                "INSERT INTO meta (k, v) VALUES ('key_check_ct', ?1)",
                params![ct],
            )?;
            Ok(())
        }
        _ => Err(StorageError::InvalidKey),
    }
}

fn build_record_aad(id: &str, created_at_ms: u64, content_hash: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(32 + id.len() + content_hash.len());
    aad.extend_from_slice(b"tactinput/v1/history-row:");
    aad.extend_from_slice(id.as_bytes());
    aad.push(b':');
    aad.extend_from_slice(&created_at_ms.to_be_bytes());
    aad.push(b':');
    aad.extend_from_slice(content_hash.as_bytes());
    aad
}

#[cfg(test)]
mod tests {
    use super::*;
    use tact_core::antiloop::content_hash_hex;

    #[test]
    fn encrypted_store_never_persists_plaintext_and_verifies_key() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("clipboard_history.db");
        let secret_text = "SUPER_SECRET_CLIPBOARD_STRING_987654321";

        let key_ok = [0x42u8; 32];
        let key_wrong = [0x99u8; 32];

        {
            let store = EncryptedStore::open(&db_path, &key_ok).unwrap();
            let entry = ClipboardHistoryEntry {
                id: "entry-1".to_string(),
                text: secret_text.to_string(),
                content_hash: content_hash_hex(secret_text.as_bytes()),
                source_device_id: "win-host-1".to_string(),
                created_at_ms: 1_700_000_000_000,
                is_local: true,
            };
            store.insert(&entry).unwrap();
            assert_eq!(store.count().unwrap(), 1);
            assert_eq!(store.get("entry-1").unwrap(), Some(entry));
        }

        // Inspect ALL raw files on disk (.db, -wal, -shm) and verify plaintext NEVER appears!
        for file_entry in std::fs::read_dir(dir.path()).unwrap() {
            let path = file_entry.unwrap().path();
            if path.is_file() {
                let raw = std::fs::read(&path).unwrap();
                assert!(
                    !raw.windows(secret_text.len())
                        .any(|w| w == secret_text.as_bytes()),
                    "plaintext leaked into file {}",
                    path.display()
                );
            }
        }

        // Reopening with wrong key fails immediately with InvalidKey.
        assert!(matches!(
            EncryptedStore::open(&db_path, &key_wrong),
            Err(StorageError::InvalidKey)
        ));

        // Reopening with correct key decrypts cleanly.
        let store = EncryptedStore::open(&db_path, &key_ok).unwrap();
        let list = store.list(10, 0).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text, secret_text);
    }

    #[test]
    fn pagination_delete_prune_and_clear() {
        let store = EncryptedStore::open_in_memory(&[0x11u8; 32]).unwrap();
        for i in 0..5u64 {
            let text = format!("item-{i}");
            store
                .insert(&ClipboardHistoryEntry {
                    id: format!("id-{i}"),
                    content_hash: content_hash_hex(text.as_bytes()),
                    text,
                    source_device_id: "dev-1".to_string(),
                    created_at_ms: 1000 + i * 10,
                    is_local: true,
                })
                .unwrap();
        }

        let page1 = store.list(2, 0).unwrap();
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].id, "id-4");
        assert_eq!(page1[1].id, "id-3");

        assert!(store.delete("id-3").unwrap());
        assert_eq!(store.count().unwrap(), 4);

        let pruned = store.prune_to_max_entries(2).unwrap();
        assert_eq!(pruned, 2);
        assert_eq!(store.count().unwrap(), 2);

        let cleared = store.clear().unwrap();
        assert_eq!(cleared, 2);
        assert_eq!(store.count().unwrap(), 0);
    }
}
