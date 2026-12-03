//! Encrypted local personal user-dictionary & frequency store (`ime-v2.md` Phase C / F).
//!
//! # Zero-Plaintext-On-Disk Architecture
//! - Lookup keys (`entry_id`) are blinded HMAC-SHA256 digests under a HKDF-derived subkey so
//!   plaintext Chinese phrases and Pinyin syllables NEVER appear in SQLite columns or indices.
//! - Every [`UserWordEntry`] JSON payload is encrypted with XChaCha20-Poly1305 using a fresh
//!   192-bit random nonce and AAD bound to `entry_id`.

use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::Mutex;
use tact_core::crypto::{
    compute_relay_hmac, decrypt_aead, derive_room_keys, encrypt_aead, generate_nonce, CipherSuite,
};
use tact_core::ime::{UserDictDelta, UserWordEntry};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::storage::{StorageCipherBackend, StorageError};

const KEY_CHECK_META_KEY: &str = "userdict_key_check_v1";
const VERSION_META_KEY: &str = "userdict_version_v1";
const KEY_CHECK_PLAINTEXT: &[u8] = b"TACTINPUT-USERDICT-KEY-CHECK-V1";
const KEY_CHECK_AAD: &[u8] = b"tactinput/v1/userdict-key-check";
const SUBKEY_SALT: &[u8] = b"tactinput-user-dict-v1";

#[derive(Zeroize, ZeroizeOnDrop)]
struct DictSubKey([u8; 32]);

/// Thread-safe per-record AEAD encrypted SQLite store for user IME dictionary entries.
pub struct EncryptedUserDictStore {
    conn: Mutex<Connection>,
    key: DictSubKey,
    backend: StorageCipherBackend,
}

impl std::fmt::Debug for EncryptedUserDictStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedUserDictStore")
            .field("backend", &self.backend)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl EncryptedUserDictStore {
    /// Open (or create) an encrypted user dictionary store on disk.
    pub fn open(path: impl AsRef<Path>, master_key: &[u8; 32]) -> Result<Self, StorageError> {
        let conn = Connection::open(path)?;
        Self::init(conn, master_key)
    }

    /// Open an in-memory encrypted user dictionary store (for headless tests).
    pub fn open_in_memory(master_key: &[u8; 32]) -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn, master_key)
    }

    /// Report which encryption backend is active at runtime.
    pub fn backend(&self) -> StorageCipherBackend {
        self.backend
    }

    fn init(conn: Connection, master_key: &[u8; 32]) -> Result<Self, StorageError> {
        let derived = derive_room_keys(master_key, SUBKEY_SALT)
            .map_err(|e| StorageError::Crypto(e.to_string()))?;
        let key_bytes = derived.storage_key;

        #[cfg(feature = "sqlcipher")]
        let backend = {
            conn.pragma_update(None, "key", format!("x'{}'", hex::encode(key_bytes)))?;
            StorageCipherBackend::SqlCipherPlusAead
        };
        #[cfg(not(feature = "sqlcipher"))]
        let backend = StorageCipherBackend::AeadRecordEncryption;

        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            CREATE TABLE IF NOT EXISTS userdict_meta (
                k TEXT PRIMARY KEY NOT NULL,
                v BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS user_dict_records (
                entry_id TEXT PRIMARY KEY NOT NULL,
                version INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                nonce BLOB NOT NULL,
                ciphertext BLOB NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_user_dict_version
                ON user_dict_records (version ASC);
            "#,
        )?;

        verify_or_init_key_header(&conn, &key_bytes)?;
        Ok(Self {
            conn: Mutex::new(conn),
            key: DictSubKey(key_bytes),
            backend,
        })
    }

    /// Record a local IME commit, increment hit_count/timestamp, bump delta version,
    /// and persist strictly encrypted on disk.
    pub fn record_commit(
        &self,
        text: &str,
        syllables: &str,
        pinyin_code: &str,
        committed_at_ms: u64,
    ) -> Result<(UserWordEntry, u64), StorageError> {
        let clean_code: String = pinyin_code
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let text = text.trim();
        let syllables = syllables.trim();
        let entry_id = blind_entry_id(&self.key.0, &clean_code, text);

        let mut conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let tx = conn.transaction()?;
        let mut version = read_version_tx(&tx)?;
        version = version.saturating_add(1);

        let existing = load_entry_tx(&tx, &self.key.0, &entry_id)?;
        let entry = match existing {
            Some(mut prev) => {
                prev.hit_count = prev.hit_count.saturating_add(1);
                prev.last_used_ms = prev.last_used_ms.max(committed_at_ms);
                prev.updated_version = version;
                if !syllables.is_empty() {
                    prev.syllables = syllables.to_string();
                }
                prev
            }
            None => UserWordEntry {
                code: clean_code,
                syllables: syllables.to_string(),
                text: text.to_string(),
                hit_count: 1,
                last_used_ms: committed_at_ms,
                updated_version: version,
                source_device_id: "local".to_string(),
                unconfirmed: false,
            },
        };

        upsert_entry_tx(
            &tx,
            &self.key.0,
            &entry_id,
            &entry,
            version,
            committed_at_ms,
        )?;
        write_version_tx(&tx, version)?;
        tx.commit()?;
        Ok((entry, version))
    }

    /// Merge incoming remote E2EE user-dictionary entries idempotently.
    /// Returns `(merged_or_updated_count, new_local_version)`.
    pub fn merge_remote_entries(
        &self,
        entries: &[UserWordEntry],
    ) -> Result<(usize, u64), StorageError> {
        if entries.is_empty() {
            let v = self.current_version()?;
            return Ok((0, v));
        }

        let mut conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let tx = conn.transaction()?;
        let mut version = read_version_tx(&tx)?;
        let mut merged = 0usize;

        for incoming in entries {
            let clean_code: String = incoming
                .code
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            let text = incoming.text.trim();
            if clean_code.is_empty() || text.is_empty() {
                continue;
            }
            let entry_id = blind_entry_id(&self.key.0, &clean_code, text);
            let existing = load_entry_tx(&tx, &self.key.0, &entry_id)?;

            let next_version = version.saturating_add(1);
            let updated_entry = match existing {
                Some(mut prev) => {
                    let target_hits = prev.hit_count.max(incoming.hit_count).max(1);
                    let target_ts = prev.last_used_ms.max(incoming.last_used_ms);
                    let new_syl =
                        if !incoming.syllables.trim().is_empty() && prev.syllables.is_empty() {
                            incoming.syllables.trim().to_string()
                        } else {
                            prev.syllables.clone()
                        };
                    if target_hits == prev.hit_count
                        && target_ts == prev.last_used_ms
                        && new_syl == prev.syllables
                    {
                        continue;
                    }
                    prev.hit_count = target_hits;
                    prev.last_used_ms = target_ts;
                    prev.updated_version = next_version;
                    prev.syllables = new_syl;
                    prev
                }
                None => UserWordEntry {
                    code: clean_code,
                    syllables: incoming.syllables.trim().to_string(),
                    text: text.to_string(),
                    hit_count: incoming.hit_count.max(1),
                    last_used_ms: incoming.last_used_ms,
                    updated_version: next_version,
                    source_device_id: if incoming.source_device_id.is_empty() {
                        "remote".to_string()
                    } else {
                        incoming.source_device_id.clone()
                    },
                    unconfirmed: incoming.unconfirmed,
                },
            };

            version = next_version;
            let ts = updated_entry.last_used_ms;
            upsert_entry_tx(&tx, &self.key.0, &entry_id, &updated_entry, version, ts)?;
            merged += 1;
        }

        if merged > 0 {
            write_version_tx(&tx, version)?;
        }
        tx.commit()?;
        Ok((merged, version))
    }

    /// Query decrypted incremental changes strictly newer than `since_version`.
    pub fn query_delta(
        &self,
        since_version: u64,
        limit: usize,
    ) -> Result<UserDictDelta, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let current_version = read_version_conn(&conn)?;
        let limit = limit.clamp(1, 2000) as i64;
        let since = since_version.min(i64::MAX as u64) as i64;

        let mut stmt = conn.prepare(
            "SELECT entry_id, nonce, ciphertext FROM user_dict_records
             WHERE version > ?1
             ORDER BY version ASC, entry_id ASC
             LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![since, limit])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            let entry_id: String = row.get(0)?;
            let nonce_vec: Vec<u8> = row.get(1)?;
            let ciphertext: Vec<u8> = row.get(2)?;
            entries.push(decrypt_entry(
                &self.key.0,
                &entry_id,
                &nonce_vec,
                &ciphertext,
            )?);
        }

        Ok(UserDictDelta {
            since_version,
            current_version,
            entries,
            bigrams: Vec::new(),
            tombstones: Vec::new(),
        })
    }

    /// Return all stored personal dictionary entries alongside the current monotonic version.
    pub fn snapshot(&self) -> Result<(Vec<UserWordEntry>, u64), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let current_version = read_version_conn(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT entry_id, nonce, ciphertext FROM user_dict_records ORDER BY version ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut entries = Vec::new();
        while let Some(row) = rows.next()? {
            let entry_id: String = row.get(0)?;
            let nonce_vec: Vec<u8> = row.get(1)?;
            let ciphertext: Vec<u8> = row.get(2)?;
            entries.push(decrypt_entry(
                &self.key.0,
                &entry_id,
                &nonce_vec,
                &ciphertext,
            )?);
        }
        Ok((entries, current_version))
    }

    /// Current monotonic local version counter.
    pub fn current_version(&self) -> Result<u64, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        read_version_conn(&conn)
    }
}

fn blind_entry_id(subkey: &[u8; 32], pinyin_code: &str, text: &str) -> String {
    compute_relay_hmac(subkey, &format!("{pinyin_code}\x1f{text}"), 0)
}

fn record_aad(entry_id: &str) -> Vec<u8> {
    format!("tactinput/v1/userdict|{entry_id}").into_bytes()
}

fn decrypt_entry(
    key: &[u8; 32],
    entry_id: &str,
    nonce_vec: &[u8],
    ciphertext: &[u8],
) -> Result<UserWordEntry, StorageError> {
    let nonce: [u8; 24] = nonce_vec
        .try_into()
        .map_err(|_| StorageError::Crypto("invalid 24-byte XChaCha20 nonce".to_string()))?;
    let aad = record_aad(entry_id);
    let plain = decrypt_aead(
        CipherSuite::XChaCha20Poly1305,
        key,
        &nonce,
        &aad,
        ciphertext,
    )
    .map_err(|e| StorageError::Crypto(e.to_string()))?;
    Ok(serde_json::from_slice(&plain)?)
}

fn load_entry_tx(
    tx: &rusqlite::Transaction<'_>,
    key: &[u8; 32],
    entry_id: &str,
) -> Result<Option<UserWordEntry>, StorageError> {
    let row: Option<(Vec<u8>, Vec<u8>)> = tx
        .query_row(
            "SELECT nonce, ciphertext FROM user_dict_records WHERE entry_id = ?1",
            params![entry_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((nonce, ct)) => Ok(Some(decrypt_entry(key, entry_id, &nonce, &ct)?)),
        None => Ok(None),
    }
}

fn upsert_entry_tx(
    tx: &rusqlite::Transaction<'_>,
    key: &[u8; 32],
    entry_id: &str,
    entry: &UserWordEntry,
    version: u64,
    updated_at_ms: u64,
) -> Result<(), StorageError> {
    let plain = serde_json::to_vec(entry)?;
    let nonce = generate_nonce(CipherSuite::XChaCha20Poly1305);
    let aad = record_aad(entry_id);
    let ct = encrypt_aead(CipherSuite::XChaCha20Poly1305, key, &nonce, &aad, &plain)
        .map_err(|e| StorageError::Crypto(e.to_string()))?;

    tx.execute(
        "INSERT INTO user_dict_records (entry_id, version, updated_at_ms, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(entry_id) DO UPDATE SET
            version = excluded.version,
            updated_at_ms = excluded.updated_at_ms,
            nonce = excluded.nonce,
            ciphertext = excluded.ciphertext",
        params![
            entry_id,
            version.min(i64::MAX as u64) as i64,
            updated_at_ms.min(i64::MAX as u64) as i64,
            nonce.as_slice(),
            ct
        ],
    )?;
    Ok(())
}

fn read_version_tx(tx: &rusqlite::Transaction<'_>) -> Result<u64, StorageError> {
    let raw: Option<Vec<u8>> = tx
        .query_row(
            "SELECT v FROM userdict_meta WHERE k = ?1",
            params![VERSION_META_KEY],
            |r| r.get(0),
        )
        .optional()?;
    match raw {
        Some(bytes) if bytes.len() == 8 => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes);
            Ok(u64::from_le_bytes(arr))
        }
        _ => Ok(0),
    }
}

fn read_version_conn(conn: &Connection) -> Result<u64, StorageError> {
    let raw: Option<Vec<u8>> = conn
        .query_row(
            "SELECT v FROM userdict_meta WHERE k = ?1",
            params![VERSION_META_KEY],
            |r| r.get(0),
        )
        .optional()?;
    match raw {
        Some(bytes) if bytes.len() == 8 => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(&bytes);
            Ok(u64::from_le_bytes(arr))
        }
        _ => Ok(0),
    }
}

fn write_version_tx(tx: &rusqlite::Transaction<'_>, version: u64) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO userdict_meta (k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![VERSION_META_KEY, version.to_le_bytes().as_slice()],
    )?;
    Ok(())
}

fn verify_or_init_key_header(conn: &Connection, key: &[u8; 32]) -> Result<(), StorageError> {
    let existing: Option<Vec<u8>> = conn
        .query_row(
            "SELECT v FROM userdict_meta WHERE k = ?1",
            params![KEY_CHECK_META_KEY],
            |r| r.get(0),
        )
        .optional()?;

    match existing {
        Some(blob) => {
            if blob.len() < 25 {
                return Err(StorageError::InvalidKey);
            }
            let nonce: [u8; 24] = blob[..24]
                .try_into()
                .map_err(|_| StorageError::InvalidKey)?;
            let plain = decrypt_aead(
                CipherSuite::XChaCha20Poly1305,
                key,
                &nonce,
                KEY_CHECK_AAD,
                &blob[24..],
            )
            .map_err(|_| StorageError::InvalidKey)?;
            if plain != KEY_CHECK_PLAINTEXT {
                return Err(StorageError::InvalidKey);
            }
        }
        None => {
            let nonce = generate_nonce(CipherSuite::XChaCha20Poly1305);
            let ct = encrypt_aead(
                CipherSuite::XChaCha20Poly1305,
                key,
                &nonce,
                KEY_CHECK_AAD,
                KEY_CHECK_PLAINTEXT,
            )
            .map_err(|e| StorageError::Crypto(e.to_string()))?;
            let mut blob = Vec::with_capacity(24 + ct.len());
            blob.extend_from_slice(&nonce);
            blob.extend_from_slice(&ct);
            conn.execute(
                "INSERT INTO userdict_meta (k, v) VALUES (?1, ?2)",
                params![KEY_CHECK_META_KEY, blob],
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    #[test]
    fn encrypted_user_dict_store_zero_plaintext_and_wrong_key_rejected() {
        let tmp = NamedTempFile::new().unwrap();
        let master = [0x42u8; 32];
        let store = EncryptedUserDictStore::open(tmp.path(), &master).unwrap();

        let (entry, v1) = store
            .record_commit("芙宁娜", "fu ning na", "funingna", 1_700_000_000_000)
            .unwrap();
        assert_eq!(entry.hit_count, 1);
        assert_eq!(v1, 1);

        let delta = store.query_delta(0, 16).unwrap();
        assert_eq!(delta.current_version, 1);
        assert_eq!(delta.entries.len(), 1);
        assert_eq!(delta.entries[0].text, "芙宁娜");
        drop(store);

        let raw_db = std::fs::read(tmp.path()).unwrap();
        assert!(
            !raw_db
                .windows("芙宁娜".len())
                .any(|w| w == "芙宁娜".as_bytes()),
            "plaintext Chinese word leaked into SQLite database file!"
        );
        assert!(
            !raw_db.windows("funingna".len()).any(|w| w == b"funingna"),
            "plaintext Pinyin leaked into SQLite database file!"
        );

        let wrong = [0x99u8; 32];
        assert!(matches!(
            EncryptedUserDictStore::open(tmp.path(), &wrong),
            Err(StorageError::InvalidKey)
        ));
    }
}
