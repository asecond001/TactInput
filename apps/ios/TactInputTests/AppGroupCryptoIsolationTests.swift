import XCTest
import CryptoKit
import SQLite3
@testable import TactInput

final class AppGroupCryptoIsolationTests: XCTestCase {
    func testAppGroupEncryptedSQLiteRoundtripAndWrongKeyRejection() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("tact-i1-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let dbURL = dir.appendingPathComponent("clipboard.db")
        let secret = "ios-i1-shared-secret"
        let roomSalt = "home"
        let secretPlaintext = "SUPER_SECRET_IOS_CLIPBOARD_ROW_你好"

        let storageKey = try XCTUnwrap(TactCoreBridge.deriveStorageKey(secret: secret, roomSalt: roomSalt))
        try writeEncryptedTestDB(at: dbURL, storageKey: storageKey, id: "row-1", text: secretPlaintext, sourceDevice: "win-desktop", isLocal: false)

        // 1. Verify raw SQLite bytes on disk NEVER contain plaintext.
        let rawDB = try Data(contentsOf: dbURL)
        XCTAssertNil(rawDB.range(of: Data(secretPlaintext.utf8)), "Plaintext must never be written to disk")

        // 2. Correct secret decrypts identically inside AppGroupEncryptedReader.
        let decrypted = AppGroupEncryptedReader.readDecryptedHistory(dbURL: dbURL, secret: secret, roomSalt: roomSalt)
        XCTAssertEqual(decrypted.count, 1)
        XCTAssertEqual(decrypted[0].id, "row-1")
        XCTAssertEqual(decrypted[0].text, secretPlaintext)
        XCTAssertEqual(decrypted[0].sourceDeviceId, "win-desktop")
        XCTAssertFalse(decrypted[0].isLocal)

        // 3. Wrong secret fails key_check immediately and returns empty.
        let wrong = AppGroupEncryptedReader.readDecryptedHistory(dbURL: dbURL, secret: "wrong-secret", roomSalt: roomSalt)
        XCTAssertTrue(wrong.isEmpty)
    }

    func testEncryptedOutboxRoundtripHasZeroPlaintextOnDisk() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("tact-outbox-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let outboxURL = dir.appendingPathComponent("keyboard_outbox.enc")
        let secret = TactCoreBridge.generateRoomSecret()
        let text = "OUTBOX_PLAINTEXT_MUST_NOT_LEAK_密码123"

        XCTAssertTrue(AppGroupEncryptedReader.enqueueOutbox(text: text, outboxURL: outboxURL, secret: secret, roomSalt: "ios"))
        let raw = try Data(contentsOf: outboxURL)
        XCTAssertNil(raw.range(of: Data(text.utf8)))

        let drained = AppGroupEncryptedReader.drainOutbox(outboxURL: outboxURL, secret: secret, roomSalt: "ios", removeFile: true)
        XCTAssertEqual(drained.count, 1)
        XCTAssertEqual(drained[0].text, text)
        XCTAssertFalse(FileManager.default.fileExists(atPath: outboxURL.path))
    }

    func testMmapBinaryDictCompilationAndPinyinLookup() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("tact-dict-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }

        let dictURL = dir.appendingPathComponent("tact_pinyin.tactdict")
        let count = try TactCoreBridge.compileBuiltinBinaryDict(to: dictURL.path)
        XCTAssertGreaterThan(count, 20)

        let ime = TactImeEngine(mmapDictPath: dictURL.path)
        XCTAssertTrue(ime.loadedMmapDict)
        for ch in ["n", "i", "h", "a", "o"] {
            let res = ime.processChar(ch)
            XCTAssertTrue(res.handled)
        }
        let commit = ime.processChar("1")
        XCTAssertEqual(commit.committed, "你好")
    }

    // MARK: - Test SQLite Fixture Writer (exact tact-sync::storage format)

    private func writeEncryptedTestDB(
        at url: URL,
        storageKey: SymmetricKey,
        id: String,
        text: String,
        sourceDevice: String,
        isLocal: Bool
    ) throws {
        var db: OpaquePointer?
        XCTAssertEqual(sqlite3_open(url.path, &db), SQLITE_OK)
        defer { sqlite3_close(db) }

        let schema = """
        CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY NOT NULL, v BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS clipboard_history (
            id TEXT PRIMARY KEY NOT NULL,
            created_at_ms INTEGER NOT NULL,
            content_hash TEXT NOT NULL,
            nonce BLOB NOT NULL,
            ciphertext BLOB NOT NULL
        );
        """
        XCTAssertEqual(sqlite3_exec(db, schema, nil, nil, nil), SQLITE_OK)

        let kcPlain = Data("TACTINPUT-STORAGE-KEY-CHECK-V1".utf8)
        let kcAAD = Data("tactinput/v1/storage-key-check".utf8)
        let (kcNonce, kcCt) = try sealXChaCha(key: storageKey, aad: kcAAD, plaintext: kcPlain)

        try insertMeta(db: db, key: "key_check_nonce", blob: kcNonce)
        try insertMeta(db: db, key: "key_check_ct", blob: kcCt)

        let createdAtMs: UInt64 = 1_700_000_000_000
        let hashHex = TactCoreBridge.clipboardSha256Hex(text)
        var aad = Data("tactinput/v1/history-row:".utf8)
        aad.append(Data(id.utf8))
        aad.append(UInt8(ascii: ":"))
        var be = createdAtMs.bigEndian
        withUnsafeBytes(of: &be) { aad.append(contentsOf: $0) }
        aad.append(UInt8(ascii: ":"))
        aad.append(Data(hashHex.utf8))

        struct RowPayload: Encodable {
            let text: String
            let source_device_id: String
            let is_local: Bool
        }
        let plainRow = try JSONEncoder().encode(RowPayload(text: text, source_device_id: sourceDevice, is_local: isLocal))
        let (rowNonce, rowCt) = try sealXChaCha(key: storageKey, aad: aad, plaintext: plainRow)

        let sql = "INSERT INTO clipboard_history (id, created_at_ms, content_hash, nonce, ciphertext) VALUES (?1, ?2, ?3, ?4, ?5)"
        var stmt: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(db, sql, -1, &stmt, nil), SQLITE_OK)
        defer { sqlite3_finalize(stmt) }
        let transient = unsafeBitCast(-1, to: sqlite3_destructor_type.self)
        sqlite3_bind_text(stmt, 1, id, -1, transient)
        sqlite3_bind_int64(stmt, 2, Int64(createdAtMs))
        sqlite3_bind_text(stmt, 3, hashHex, -1, transient)
        rowNonce.withUnsafeBytes { sqlite3_bind_blob(stmt, 4, $0.baseAddress, Int32(rowNonce.count), transient) }
        rowCt.withUnsafeBytes { sqlite3_bind_blob(stmt, 5, $0.baseAddress, Int32(rowCt.count), transient) }
        XCTAssertEqual(sqlite3_step(stmt), SQLITE_DONE)
    }

    private func insertMeta(db: OpaquePointer?, key: String, blob: Data) throws {
        var stmt: OpaquePointer?
        XCTAssertEqual(sqlite3_prepare_v2(db, "INSERT INTO meta (k, v) VALUES (?1, ?2)", -1, &stmt, nil), SQLITE_OK)
        defer { sqlite3_finalize(stmt) }
        let transient = unsafeBitCast(-1, to: sqlite3_destructor_type.self)
        sqlite3_bind_text(stmt, 1, key, -1, transient)
        blob.withUnsafeBytes { sqlite3_bind_blob(stmt, 2, $0.baseAddress, Int32(blob.count), transient) }
        XCTAssertEqual(sqlite3_step(stmt), SQLITE_DONE)
    }

    private func sealXChaCha(key: SymmetricKey, aad: Data, plaintext: Data) throws -> (Data, Data) {
        // Test helper using TactStorageCipher's encrypted envelope or HChaCha20+ChaChaPoly.
        var nonce = Data(count: 24)
        _ = nonce.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, 24, $0.baseAddress!) }
        let sub = hchacha20(key: key, nonce16: nonce.prefix(16))
        var n12 = Data([0, 0, 0, 0])
        n12.append(nonce.suffix(8))
        let box = try ChaChaPoly.seal(plaintext, using: sub, nonce: ChaChaPoly.Nonce(data: n12), authenticating: aad)
        var ct = Data(box.ciphertext)
        ct.append(box.tag)
        return (nonce, ct)
    }

    private func hchacha20(key: SymmetricKey, nonce16: Data) -> SymmetricKey {
        func rotl(_ v: UInt32, _ n: UInt32) -> UInt32 { (v << n) | (v >> (32 - n)) }
        func qr(_ s: inout [UInt32], _ a: Int, _ b: Int, _ c: Int, _ d: Int) {
            s[a] = s[a] &+ s[b]; s[d] = rotl(s[d] ^ s[a], 16)
            s[c] = s[c] &+ s[d]; s[b] = rotl(s[b] ^ s[c], 12)
            s[a] = s[a] &+ s[b]; s[d] = rotl(s[d] ^ s[a], 8)
            s[c] = s[c] &+ s[d]; s[b] = rotl(s[b] ^ s[c], 7)
        }
        func le32(_ bytes: [UInt8], _ off: Int) -> UInt32 {
            UInt32(bytes[off]) | (UInt32(bytes[off+1]) << 8) | (UInt32(bytes[off+2]) << 16) | (UInt32(bytes[off+3]) << 24)
        }
        let kBytes = key.withUnsafeBytes { Array($0) }
        let nBytes = Array(nonce16)
        var s: [UInt32] = [
            0x61707865, 0x3320646e, 0x79622d32, 0x6b206574,
            le32(kBytes, 0), le32(kBytes, 4), le32(kBytes, 8), le32(kBytes, 12),
            le32(kBytes, 16), le32(kBytes, 20), le32(kBytes, 24), le32(kBytes, 28),
            le32(nBytes, 0), le32(nBytes, 4), le32(nBytes, 8), le32(nBytes, 12),
        ]
        for _ in 0..<10 {
            qr(&s, 0, 4, 8, 12); qr(&s, 1, 5, 9, 13); qr(&s, 2, 6, 10, 14); qr(&s, 3, 7, 11, 15)
            qr(&s, 0, 5, 10, 15); qr(&s, 1, 6, 11, 12); qr(&s, 2, 7, 8, 13); qr(&s, 3, 4, 9, 14)
        }
        let words = [s[0], s[1], s[2], s[3], s[12], s[13], s[14], s[15]]
        var out = Data()
        for w in words {
            var le = w.littleEndian
            withUnsafeBytes(of: &le) { out.append(contentsOf: $0) }
        }
        return SymmetricKey(data: out)
    }
}
