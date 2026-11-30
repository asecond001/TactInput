import Foundation
import SQLite3

/// Pure-offline App Group storage reader/outbox used by the Keyboard Extension
/// (zero networking, zero plaintext on disk).
///
/// Reads encrypted rows written by `tact-sync::EncryptedStore` into `<AppGroup>/data/clipboard.db`
/// and decrypts them strictly in-memory via `TactStorageCipher`.
public enum AppGroupEncryptedReader {
    private static let sqliteTransient = unsafeBitCast(-1, to: sqlite3_destructor_type.self)

    public static func readDecryptedHistory(
        dbURL: URL = TactAppGroup.clipboardDBURL(),
        secret: String,
        roomSalt: String = "",
        limit: Int = 50
    ) -> [ClipboardHistoryItem] {
        guard let cipher = TactStorageCipher(passphrase: secret, roomSalt: roomSalt),
              FileManager.default.fileExists(atPath: dbURL.path) else {
            return []
        }

        var db: OpaquePointer?
        let flags = SQLITE_OPEN_READONLY | SQLITE_OPEN_FULLMUTEX
        guard sqlite3_open_v2(dbURL.path, &db, flags, nil) == SQLITE_OK, let db else {
            if let db { sqlite3_close(db) }
            return []
        }
        defer { sqlite3_close(db) }

        // 1. Verify key_check sentinel before reading rows.
        guard let kcNonce = readMetaBlob(db: db, key: "key_check_nonce"),
              let kcCt = readMetaBlob(db: db, key: "key_check_ct"),
              cipher.verifyKeyCheck(nonce: kcNonce, ciphertext: kcCt) else {
            return []
        }

        // 2. Fetch newest entries and decrypt in RAM.
        let sql = """
        SELECT id, created_at_ms, content_hash, nonce, ciphertext
        FROM clipboard_history
        ORDER BY created_at_ms DESC, rowid DESC
        LIMIT ?1
        """
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            return []
        }
        defer { sqlite3_finalize(stmt) }
        sqlite3_bind_int(stmt, 1, Int32(max(1, min(limit, 200))))

        var items: [ClipboardHistoryItem] = []
        while sqlite3_step(stmt) == SQLITE_ROW {
            guard let idCStr = sqlite3_column_text(stmt, 0),
                  let hashCStr = sqlite3_column_text(stmt, 2),
                  let noncePtr = sqlite3_column_blob(stmt, 3),
                  let ctPtr = sqlite3_column_blob(stmt, 4) else {
                continue
            }
            let id = String(cString: idCStr)
            let createdAtMs = UInt64(max(0, sqlite3_column_int64(stmt, 1)))
            let contentHash = String(cString: hashCStr)
            let nonceLen = Int(sqlite3_column_bytes(stmt, 3))
            let ctLen = Int(sqlite3_column_bytes(stmt, 4))
            let nonce = Data(bytes: noncePtr, count: nonceLen)
            let ciphertext = Data(bytes: ctPtr, count: ctLen)

            if let entry = cipher.decryptHistoryRow(
                id: id,
                createdAtMs: createdAtMs,
                contentHash: contentHash,
                nonce: nonce,
                ciphertext: ciphertext
            ) {
                items.append(entry)
            }
        }
        return items
    }

    /// Encrypt and append a pending clipboard push from Keyboard Extension -> Host App.
    /// Plaintext NEVER touches disk.
    @discardableResult
    public static func enqueueOutbox(
        text: String,
        outboxURL: URL = TactAppGroup.outboxURL(),
        secret: String,
        roomSalt: String = ""
    ) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              let cipher = TactStorageCipher(passphrase: secret, roomSalt: roomSalt) else {
            return false
        }

        var existing = drainOutbox(outboxURL: outboxURL, secret: secret, roomSalt: roomSalt, removeFile: false)
        existing.append(OutboxClipboardRequest(text: text))
        if existing.count > 20 {
            existing = Array(existing.suffix(20))
        }

        guard let json = try? JSONEncoder().encode(existing),
              let encryptedBlob = cipher.encryptOutboxBlob(json) else {
            return false
        }
        do {
            try FileManager.default.createDirectory(at: outboxURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            try encryptedBlob.write(to: outboxURL, options: [.atomic])
            return true
        } catch {
            return false
        }
    }

    /// Decrypt and optionally clear pending outbox items inside the Host App.
    public static func drainOutbox(
        outboxURL: URL = TactAppGroup.outboxURL(),
        secret: String,
        roomSalt: String = "",
        removeFile: Bool = true
    ) -> [OutboxClipboardRequest] {
        guard let cipher = TactStorageCipher(passphrase: secret, roomSalt: roomSalt),
              let blob = try? Data(contentsOf: outboxURL) else {
            return []
        }
        if removeFile {
            try? FileManager.default.removeItem(at: outboxURL)
        }
        guard let plain = cipher.decryptOutboxBlob(blob),
              let list = try? JSONDecoder().decode([OutboxClipboardRequest].self, from: plain) else {
            return []
        }
        return list
    }

    private static func readMetaBlob(db: OpaquePointer, key: String) -> Data? {
        let sql = "SELECT v FROM meta WHERE k = ?1 LIMIT 1"
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, sql, -1, &stmt, nil) == SQLITE_OK, let stmt else {
            return nil
        }
        defer { sqlite3_finalize(stmt) }
        sqlite3_bind_text(stmt, 1, key, -1, sqliteTransient)
        guard sqlite3_step(stmt) == SQLITE_ROW,
              let ptr = sqlite3_column_blob(stmt, 0) else {
            return nil
        }
        let len = Int(sqlite3_column_bytes(stmt, 0))
        return Data(bytes: ptr, count: len)
    }
}
