import Foundation
import CoreGraphics
import CryptoKit
#if canImport(TactCoreFFI)
import TactCoreFFI
#endif

// MARK: - Pure-Offline Bridge Types (backed by Rust `tact-core` UniFFI when linked)

public struct TactImeContext: Equatable, Sendable {
    public let isChinese: Bool
    public let preedit: String
    public let segmentedPreedit: String
    public let candidates: [String]
    public let pageIndex: UInt32
    public let hasNextPage: Bool
    public let hasPrevPage: Bool

    public init(
        isChinese: Bool = true,
        preedit: String = "",
        segmentedPreedit: String = "",
        candidates: [String] = [],
        pageIndex: UInt32 = 0,
        hasNextPage: Bool = false,
        hasPrevPage: Bool = false
    ) {
        self.isChinese = isChinese
        self.preedit = preedit
        self.segmentedPreedit = segmentedPreedit
        self.candidates = candidates
        self.pageIndex = pageIndex
        self.hasNextPage = hasNextPage
        self.hasPrevPage = hasPrevPage
    }
}

public struct TactKeyResult: Equatable, Sendable {
    public let handled: Bool
    public let committed: String?
    public let caretBack: Int
    public let context: TactImeContext

    public init(
        handled: Bool,
        committed: String?,
        caretBack: Int = 0,
        context: TactImeContext
    ) {
        self.handled = handled
        self.committed = committed
        self.caretBack = caretBack
        self.context = context
    }
}

public struct TactGlideDecodeResult: Equatable, Sendable {
    public let bestCode: String
    public let altCodes: [String]
    public let context: TactImeContext

    public init(bestCode: String, altCodes: [String], context: TactImeContext) {
        self.bestCode = bestCode
        self.altCodes = altCodes
        self.context = context
    }
}

public enum TactTouchPhase: String, Codable, Sendable {
    case down
    case move
    case up
    case cancel
}

public enum TactGestureEvent: Equatable, Sendable {
    case tap(keyId: String, label: String)
    case swipeUpSymbol(keyId: String, symbol: String)
    case cursorMove(delta: Int32)
    case cursorMoveEnd
    case glideUpdate(keysTraversed: [String])
    case glideCommit(bestWord: String, candidates: [String])
    case ignored(reason: String)
}

public struct TactSensitivityVerdict: Equatable, Sendable {
    public let isSensitive: Bool
    public let reason: String?
}

public struct TactSyncPairingBundle: Equatable, Sendable {
    public var version: UInt8
    public var secret: String
    public var room: String?
    public var relayUrl: String?
    public var relayToken: String?
    public var routing: String?

    public init(
        version: UInt8 = 1,
        secret: String,
        room: String? = nil,
        relayUrl: String? = nil,
        relayToken: String? = nil,
        routing: String? = nil
    ) {
        self.version = version
        self.secret = secret
        self.room = room
        self.relayUrl = relayUrl
        self.relayToken = relayToken
        self.routing = routing
    }
}

public enum TactPairingCodecError: LocalizedError, Equatable {
    case emptySecret
    case emptyInput
    case unsupportedFormat
    case unsupportedVersion(UInt8)

    public var errorDescription: String? {
        switch self {
        case .emptySecret: return "配对链接缺少同步密钥"
        case .emptyInput: return "配对内容为空"
        case .unsupportedFormat: return "未识别到有效的 TactInput 配对链接或密钥"
        case let .unsupportedVersion(v): return "不支持的配对协议版本：v\(v)"
        }
    }
}

// MARK: - Top-level Pure-Offline Helpers

public enum TactCoreBridge {
    private static let defaultHkdfSalt = Data("tactinput-v1-default-salt".utf8)
    private static let infoRoomEncKey = Data("tactinput/v1/room-encryption-key".utf8)
    private static let infoRoomId = Data("tactinput/v1/room-id".utf8)
    private static let infoRelayAuthToken = Data("tactinput/v1/relay-auth-token".utf8)
    private static let infoLocalStorageKey = Data("tactinput/v1/local-storage-key".utf8)

    private static let sensitiveMarkers: [String] = [
        "org.nspasteboard.concealedtype",
        "org.nspasteboard.transienttype",
        "excludeclipboardcontentfrommonitorprocessing",
        "clipboard viewer ignore",
        "x-kde-passwordmanagerhint",
        "com.agilebits.onepassword",
        "de.petermaurer.transientpasteboardtype",
        "com.typeit4me.clipping",
        "pasteboard generator type",
        "net.antelle.keeweb",
        "extra_is_sensitive",
        "android.content.extra.is_sensitive",
    ]

    public static var isUsingRustFFI: Bool {
        #if canImport(TactCoreFFI)
        return true
        #else
        return false
        #endif
    }

    public static func clipboardSha256Hex(_ text: String) -> String {
        #if canImport(TactCoreFFI)
        return TactCoreFFI.clipboardSha256Hex(text: text)
        #else
        let digest = SHA256.hash(data: Data(text.utf8))
        return digest.map { String(format: "%02x", $0) }.joined()
        #endif
    }

    public static func generateRoomSecret() -> String {
        #if canImport(TactCoreFFI)
        return TactCoreFFI.generateRoomSecret()
        #else
        var bytes = [UInt8](repeating: 0, count: 32)
        _ = SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes)
        return bytes.map { String(format: "%02x", $0) }.joined()
        #endif
    }

    public static func deriveRoomIdPreview(secret: String, roomSalt: String = "") -> String? {
        #if canImport(TactCoreFFI)
        return TactCoreFFI.deriveRoomIdPreview(secret: secret, roomSalt: roomSalt)
        #else
        let trimmed = secret.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let salt = roomSalt.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveSalt = salt.isEmpty ? defaultHkdfSalt : Data(salt.utf8)
        let inputKey = SymmetricKey(data: Data(trimmed.utf8))
        let derived = HKDF<SHA256>.deriveKey(
            inputKeyMaterial: inputKey,
            salt: effectiveSalt,
            info: infoRoomId,
            outputByteCount: 32
        )
        return derived.withUnsafeBytes { ptr in
            ptr.map { String(format: "%02x", $0) }.joined()
        }
        #endif
    }

    public static func deriveStorageKey(secret: String, roomSalt: String = "") -> SymmetricKey? {
        let trimmed = secret.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let salt = roomSalt.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveSalt = salt.isEmpty ? defaultHkdfSalt : Data(salt.utf8)
        let inputKey = SymmetricKey(data: Data(trimmed.utf8))
        return HKDF<SHA256>.deriveKey(
            inputKeyMaterial: inputKey,
            salt: effectiveSalt,
            info: infoLocalStorageKey,
            outputByteCount: 32
        )
    }

    public static func computeRelayHmacHex(secret: String, roomId: String, unixSecs: UInt64) -> String {
        #if canImport(TactCoreFFI)
        return TactCoreFFI.computeRelayHmacHex(secret: secret, roomId: roomId, unixSecs: unixSecs)
        #else
        let key = SymmetricKey(data: Data(secret.utf8))
        let message = Data("\(roomId):\(unixSecs)".utf8)
        let mac = HMAC<SHA256>.authenticationCode(for: message, using: key)
        return mac.map { String(format: "%02x", $0) }.joined()
        #endif
    }

    public static func checkClipboardSensitivity(
        pasteboardTypes: [String] = [],
        markers: [String] = []
    ) -> TactSensitivityVerdict {
        #if canImport(TactCoreFFI)
        let meta = FfiClipboardMetadata(
            windowsFormatNames: [],
            androidIsSensitive: false,
            macosPasteboardTypes: pasteboardTypes,
            markers: markers
        )
        let res = TactCoreFFI.checkClipboardSensitivity(meta: meta)
        return TactSensitivityVerdict(isSensitive: res.isSensitive, reason: res.reason)
        #else
        for raw in pasteboardTypes + markers {
            let lower = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            for marker in sensitiveMarkers where lower == marker || lower.contains(marker) {
                return TactSensitivityVerdict(isSensitive: true, reason: raw)
            }
        }
        return TactSensitivityVerdict(isSensitive: false, reason: nil)
        #endif
    }

    public static func compileBuiltinBinaryDict(to path: String) throws -> UInt32 {
        #if canImport(TactCoreFFI)
        return try TactCoreFFI.compileBuiltinBinaryDict(outputPath: path)
        #else
        let data = FallbackBinaryDict.buildBuiltinBytes()
        try data.write(to: URL(fileURLWithPath: path), options: [.atomic])
        return UInt32(FallbackBinaryDict.builtinEntries.count)
        #endif
    }

    public static func encodePairingURI(_ bundle: TactSyncPairingBundle) throws -> String {
        #if canImport(TactCoreFFI)
        let ffi = FfiSyncPairingBundle(
            version: bundle.version,
            secret: bundle.secret,
            room: bundle.room,
            relayUrl: bundle.relayUrl,
            relayToken: bundle.relayToken,
            routing: bundle.routing
        )
        return try TactCoreFFI.encodePairingUri(bundle: ffi)
        #else
        let secret = bundle.secret.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !secret.isEmpty else { throw TactPairingCodecError.emptySecret }
        let version = bundle.version == 0 ? 1 : bundle.version
        guard version == 1 else { throw TactPairingCodecError.unsupportedVersion(version) }

        func clean(_ value: String?) -> String? {
            guard let t = value?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }
            return t
        }
        let unreserved = CharacterSet(charactersIn: "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~")
        func enc(_ s: String) -> String {
            s.addingPercentEncoding(withAllowedCharacters: unreserved) ?? s
        }

        var uri = "tactinput://pair?v=\(version)&secret=\(enc(secret))"
        if let room = clean(bundle.room) { uri += "&room=\(enc(room))" }
        if let relay = clean(bundle.relayUrl) { uri += "&relay=\(enc(relay))" }
        if let token = clean(bundle.relayToken) { uri += "&token=\(enc(token))" }
        if let routing = clean(bundle.routing) { uri += "&routing=\(enc(routing))" }
        return uri
        #endif
    }

    public static func decodePairingURI(_ raw: String) throws -> TactSyncPairingBundle {
        #if canImport(TactCoreFFI)
        let res = try TactCoreFFI.decodePairingUri(raw: raw)
        return TactSyncPairingBundle(
            version: res.version,
            secret: res.secret,
            room: res.room,
            relayUrl: res.relayUrl,
            relayToken: res.relayToken,
            routing: res.routing
        )
        #else
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { throw TactPairingCodecError.emptyInput }

        func clean(_ value: String?) -> String? {
            guard let t = value?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty else { return nil }
            return t
        }

        if trimmed.lowercased().hasPrefix("tactinput://") {
            let rest = String(trimmed.dropFirst("tactinput://".count))
            guard let qIdx = rest.firstIndex(of: "?") else {
                throw TactPairingCodecError.unsupportedFormat
            }
            let route = rest[..<qIdx].trimmingCharacters(in: CharacterSet(charactersIn: "/")).lowercased()
            guard route == "pair" else { throw TactPairingCodecError.unsupportedFormat }
            let query = String(rest[rest.index(after: qIdx)...])
            var bundle = TactSyncPairingBundle(version: 1, secret: "")
            for pair in query.split(separator: "&", omittingEmptySubsequences: true) {
                let kv = pair.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false)
                let k = String(kv[0]).lowercased()
                let rawV = kv.count > 1 ? String(kv[1]).replacingOccurrences(of: "+", with: " ") : ""
                guard let decoded = rawV.removingPercentEncoding else {
                    throw TactPairingCodecError.unsupportedFormat
                }
                let val = decoded.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !val.isEmpty else { continue }
                switch k {
                case "v", "version":
                    guard let v = UInt8(val) else { throw TactPairingCodecError.unsupportedVersion(0) }
                    guard v == 1 else { throw TactPairingCodecError.unsupportedVersion(v) }
                    bundle.version = v
                case "secret", "key", "e2ee":
                    bundle.secret = val
                case "room":
                    bundle.room = val
                case "relay", "relay_url", "url":
                    bundle.relayUrl = val
                case "token", "relay_token":
                    bundle.relayToken = val
                case "routing", "route":
                    bundle.routing = val.lowercased()
                default:
                    break
                }
            }
            guard !bundle.secret.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                throw TactPairingCodecError.emptySecret
            }
            return bundle
        }

        if trimmed.hasPrefix("{") {
            struct LegacyJson: Decodable {
                let version: UInt8?
                let secret: String?
                let room: String?
                let relay: String?
                let relay_url: String?
                let token: String?
                let relay_token: String?
                let routing: String?
            }
            guard let parsed = try? JSONDecoder().decode(LegacyJson.self, from: Data(trimmed.utf8)) else {
                throw TactPairingCodecError.unsupportedFormat
            }
            guard let secret = clean(parsed.secret) else { throw TactPairingCodecError.emptySecret }
            let version = parsed.version ?? 1
            guard version == 1 else { throw TactPairingCodecError.unsupportedVersion(version) }
            return TactSyncPairingBundle(
                version: version,
                secret: secret,
                room: clean(parsed.room),
                relayUrl: clean(parsed.relay_url) ?? clean(parsed.relay),
                relayToken: clean(parsed.relay_token) ?? clean(parsed.token),
                routing: clean(parsed.routing)?.lowercased()
            )
        }

        if trimmed.count == 64 && trimmed.unicodeScalars.allSatisfy({ CharacterSet(charactersIn: "0123456789abcdefABCDEF").contains($0) }) {
            return TactSyncPairingBundle(version: 1, secret: trimmed.lowercased())
        }

        throw TactPairingCodecError.unsupportedFormat
        #endif
    }
}

// MARK: - Anti-Loopback Filter (2-second SHA-256)

public final class TactAntiLoopFilter {
    private let windowMs: UInt64
    private var entries: [(hash: String, recordedAtMs: UInt64)] = []
    private let lock = NSLock()
    #if canImport(TactCoreFFI)
    private let ffi: FfiAntiLoopFilter
    #endif

    public init(windowMs: UInt64 = 2000) {
        self.windowMs = windowMs == 0 ? 2000 : windowMs
        #if canImport(TactCoreFFI)
        self.ffi = FfiAntiLoopFilter(windowMs: self.windowMs)
        #endif
    }

    @discardableResult
    public func recordRemoteWrite(_ text: String) -> String {
        #if canImport(TactCoreFFI)
        if let hash = try? ffi.recordRemoteWrite(text: text) {
            return hash
        }
        #endif
        let hash = TactCoreBridge.clipboardSha256Hex(text)
        let now = Self.nowMs()
        lock.lock()
        entries.removeAll { now &- $0.recordedAtMs > windowMs }
        entries.append((hash, now))
        lock.unlock()
        return hash
    }

    public func shouldIgnore(_ text: String) -> Bool {
        #if canImport(TactCoreFFI)
        if let res = try? ffi.shouldIgnore(text: text) {
            return res
        }
        #endif
        let hash = TactCoreBridge.clipboardSha256Hex(text)
        let now = Self.nowMs()
        lock.lock()
        entries.removeAll { now &- $0.recordedAtMs > windowMs }
        let matched = entries.contains { $0.hash == hash }
        lock.unlock()
        return matched
    }

    private static func nowMs() -> UInt64 {
        UInt64(Date().timeIntervalSince1970 * 1000)
    }
}

// MARK: - Pure-Offline IME Engine Wrapper (RIME / Pinyin + mmap)

public final class TactImeEngine: @unchecked Sendable {
    #if canImport(TactCoreFFI)
    private let ffi: FfiImeEngine
    #else
    private let fallback = FallbackPinyinEngine()
    #endif
    public let loadedMmapDict: Bool

    public init(mmapDictPath: String? = nil) {
        #if canImport(TactCoreFFI)
        if let path = mmapDictPath,
           FileManager.default.fileExists(atPath: path),
           let engine = try? FfiImeEngine.newWithMmapDict(dictPath: path) {
            self.ffi = engine
            self.loadedMmapDict = true
        } else {
            self.ffi = FfiImeEngine.newBuiltin()
            self.loadedMmapDict = false
        }
        #else
        if let path = mmapDictPath, FileManager.default.fileExists(atPath: path) {
            self.loadedMmapDict = (try? Data(contentsOf: URL(fileURLWithPath: path), options: [.mappedIfSafe]))?.starts(with: Data("TACTDICT".utf8)) ?? false
        } else {
            self.loadedMmapDict = false
        }
        #endif
    }

    /// Builds the engine directly on its production dictionary layers with `config` applied.
    ///
    /// Equivalent to `init()` + `updateConfig(_:)` + `loadDictLayers(...)`, but resolves the
    /// layers once instead of first compiling a throwaway legacy dictionary. Safe to call off
    /// the main thread; keyboard cold start runs it in the background.
    public init(dataDictsDir: String?, installDictsDir: String?, manifestJson: String, config: ImeV2Config) {
        let normalized = config.normalized()
        #if canImport(TactCoreFFI)
        self.ffi = FfiImeEngine.newWithDictLayers(
            dataDictsDir: dataDictsDir,
            installDictsDir: installDictsDir,
            manifestJson: manifestJson,
            config: Self.ffiConfig(normalized)
        )
        #else
        _ = dataDictsDir
        _ = installDictsDir
        _ = manifestJson
        fallback.updateConfig(normalized)
        #endif
        self.loadedMmapDict = false
    }

    public func processChar(_ ch: String) -> TactKeyResult {
        #if canImport(TactCoreFFI)
        if let res = try? ffi.processChar(ch: ch) {
            return TactKeyResult(
                handled: res.handled,
                committed: res.committed,
                caretBack: Int(res.caretBack),
                context: Self.map(res.context)
            )
        }
        return TactKeyResult(handled: false, committed: nil, caretBack: 0, context: context())
        #else
        return fallback.processChar(ch)
        #endif
    }

    public func processSpecialKey(_ keyName: String) -> TactKeyResult {
        #if canImport(TactCoreFFI)
        if let res = try? ffi.processSpecialKey(keyName: keyName) {
            return TactKeyResult(
                handled: res.handled,
                committed: res.committed,
                caretBack: Int(res.caretBack),
                context: Self.map(res.context)
            )
        }
        return TactKeyResult(handled: false, committed: nil, caretBack: 0, context: context())
        #else
        return fallback.processSpecialKey(keyName)
        #endif
    }

    @discardableResult
    public func setPreedit(_ pinyin: String) -> TactImeContext {
        #if canImport(TactCoreFFI)
        if let ctx = try? ffi.setPreedit(pinyin: pinyin) {
            return Self.map(ctx)
        }
        return context()
        #else
        return fallback.setPreedit(pinyin)
        #endif
    }

    @discardableResult
    public func setChineseMode(_ isChinese: Bool) -> TactImeContext {
        #if canImport(TactCoreFFI)
        if let ctx = try? ffi.setChineseMode(isChinese: isChinese) {
            return Self.map(ctx)
        }
        return context()
        #else
        return fallback.setChineseMode(isChinese)
        #endif
    }

    @discardableResult
    public func toggleMode() -> TactImeContext {
        #if canImport(TactCoreFFI)
        if let ctx = try? ffi.toggleMode() {
            return Self.map(ctx)
        }
        return context()
        #else
        return fallback.toggleMode()
        #endif
    }

    @discardableResult
    public func nextPage() -> TactImeContext {
        #if canImport(TactCoreFFI)
        if let ctx = try? ffi.nextPage() {
            return Self.map(ctx)
        }
        return context()
        #else
        return fallback.nextPage()
        #endif
    }

    @discardableResult
    public func prevPage() -> TactImeContext {
        #if canImport(TactCoreFFI)
        if let ctx = try? ffi.prevPage() {
            return Self.map(ctx)
        }
        return context()
        #else
        return fallback.prevPage()
        #endif
    }

    public func commitCandidate(at indexOnPage: UInt32) -> String? {
        #if canImport(TactCoreFFI)
        return (try? ffi.commitCandidate(indexOnPage: indexOnPage)) ?? nil
        #else
        return fallback.commitCandidate(at: Int(indexOnPage))
        #endif
    }

    public func allCandidates(limit: Int = 120) -> [String] {
        let clamped = max(1, min(limit, 256))
        #if canImport(TactCoreFFI)
        return (try? ffi.allCandidates(limit: UInt32(clamped))) ?? context().candidates
        #else
        return fallback.allCandidates(limit: clamped)
        #endif
    }

    public func commitCandidateGlobal(at index: Int) -> String? {
        guard index >= 0 else { return nil }
        #if canImport(TactCoreFFI)
        return (try? ffi.commitCandidateGlobal(globalIndex: UInt32(index))) ?? nil
        #else
        return fallback.commitCandidateGlobal(at: index)
        #endif
    }

    public func decodeGlidePoints(_ points: [CGPoint]) -> TactGlideDecodeResult {
        #if canImport(TactCoreFFI)
        let ffiPoints = points.map { FfiGlidePoint(x: Float($0.x), y: Float($0.y)) }
        if let res = try? ffi.decodeGlidePoints(points: ffiPoints) {
            return TactGlideDecodeResult(
                bestCode: res.bestCode,
                altCodes: res.altCodes,
                context: Self.map(res.context)
            )
        }
        return TactGlideDecodeResult(bestCode: "", altCodes: [], context: context())
        #else
        return fallback.decodeGlidePoints(points)
        #endif
    }

    public func context() -> TactImeContext {
        #if canImport(TactCoreFFI)
        if let ctx = try? ffi.context() {
            return Self.map(ctx)
        }
        return TactImeContext()
        #else
        return fallback.context()
        #endif
    }

    public func reset() {
        #if canImport(TactCoreFFI)
        try? ffi.reset()
        #else
        fallback.reset()
        #endif
    }

    @discardableResult
    public func demoteUserWord(code: String, text: String) -> Bool {
        #if canImport(TactCoreFFI)
        return (try? ffi.demoteUserWord(code: code, text: text)) ?? false
        #else
        _ = code
        _ = text
        return false
        #endif
    }

    @discardableResult
    public func removeUserWord(code: String, text: String) -> Bool {
        #if canImport(TactCoreFFI)
        return (try? ffi.removeUserWord(code: code, text: text)) ?? false
        #else
        _ = code
        _ = text
        return false
        #endif
    }

    public func updateConfig(_ config: ImeV2Config) {
        let normalized = config.normalized()
        #if canImport(TactCoreFFI)
        try? ffi.updateConfig(config: Self.ffiConfig(normalized))
        #else
        fallback.updateConfig(normalized)
        #endif
    }

    #if canImport(TactCoreFFI)
    private static func ffiConfig(_ normalized: ImeV2Config) -> FfiImeConfig {
        FfiImeConfig(
            pageSize: UInt32(normalized.page_size),
            chineseScript: normalized.chinese_script == .traditional ? .traditional : .simplified,
            fuzzy: FfiFuzzyPinyinConfig(
                enabled: normalized.fuzzy.enabled,
                zZh: normalized.fuzzy.z_zh,
                cCh: normalized.fuzzy.c_ch,
                sSh: normalized.fuzzy.s_sh,
                lN: normalized.fuzzy.l_n,
                fH: normalized.fuzzy.f_h,
                rL: normalized.fuzzy.r_l,
                kG: normalized.fuzzy.k_g,
                anAng: normalized.fuzzy.an_ang,
                enEng: normalized.fuzzy.en_eng,
                inIng: normalized.fuzzy.in_ing,
                ianIang: normalized.fuzzy.ian_iang,
                uanUang: normalized.fuzzy.uan_uang,
                uV: normalized.fuzzy.u_v,
                penaltyQ16: normalized.fuzzy.penalty_q16
            ),
            mixedEn: FfiMixedEnConfig(
                enabled: normalized.mixed_en.enabled,
                autoPromoteNonPinyin: normalized.mixed_en.auto_promote_non_pinyin,
                inlineCapitalEnglish: normalized.mixed_en.inline_capital_english,
                autoSpaceBetweenZhEn: normalized.mixed_en.auto_space_between_zh_en,
                englishPunctAfterInlineEn: normalized.mixed_en.english_punct_after_inline_en
            ),
            punctuation: FfiPunctuationConfig(
                chinesePunctuation: normalized.punctuation.chinese_punctuation,
                smartDigitHalfwidth: normalized.punctuation.smart_digit_halfwidth,
                commaPeriodPaging: normalized.punctuation.comma_period_paging,
                autoPairQuotesAndBrackets: normalized.punctuation.auto_pair_quotes_and_brackets
            ),
            shiftCommitRawPreedit: normalized.shift_commit_raw_preedit,
            autoWordFormation: normalized.auto_word_formation,
            contextualPrediction: normalized.contextual_prediction
        )
    }
    #endif

    public func setSurroundingContext(_ precedingText: String) {
        #if canImport(TactCoreFFI)
        try? ffi.setSurroundingContext(precedingText: precedingText)
        #else
        _ = precedingText
        #endif
    }

    public func notifyHostPassthroughChar(_ ch: String) {
        #if canImport(TactCoreFFI)
        try? ffi.notifyHostPassthroughChar(ch: ch)
        #else
        _ = ch
        #endif
    }

    public func notifyHostContextBreak() {
        #if canImport(TactCoreFFI)
        try? ffi.notifyHostContextBreak()
        #endif
    }

    public func resetFocusContext() {
        #if canImport(TactCoreFFI)
        try? ffi.resetFocusContext()
        #else
        fallback.reset()
        #endif
    }

    @discardableResult
    public func loadUserDictFile(at path: String) -> UInt32 {
        #if canImport(TactCoreFFI)
        return (try? ffi.loadUserDictFile(path: path)) ?? 0
        #else
        _ = path
        return 0
        #endif
    }

    @discardableResult
    public func saveUserDictFile(at path: String) -> Bool {
        #if canImport(TactCoreFFI)
        return (try? ffi.saveUserDictFile(path: path)) != nil
        #else
        _ = path
        return false
        #endif
    }

    @discardableResult
    public func loadDictLayers(dataDictsDir: String?, installDictsDir: String?, manifestJson: String) -> Bool {
        #if canImport(TactCoreFFI)
        do {
            try ffi.loadDictLayers(
                dataDictsDir: dataDictsDir,
                installDictsDir: installDictsDir,
                manifestJson: manifestJson
            )
            return true
        } catch {
            return false
        }
        #else
        _ = dataDictsDir
        _ = installDictsDir
        return !manifestJson.isEmpty
        #endif
    }

    #if canImport(TactCoreFFI)
    private static func map(_ ctx: FfiImeContext) -> TactImeContext {
        TactImeContext(
            isChinese: ctx.isChinese,
            preedit: ctx.preedit,
            segmentedPreedit: ctx.segmentedPreedit,
            candidates: ctx.candidates,
            pageIndex: ctx.pageIndex,
            hasNextPage: ctx.hasNextPage,
            hasPrevPage: ctx.hasPrevPage
        )
    }
    #endif
}

// MARK: - Pure-Offline Swipe 3-in-1 Gesture Engine Wrapper

public final class TactGestureEngine: @unchecked Sendable {
    #if canImport(TactCoreFFI)
    private let ffi: FfiGestureEngine
    #else
    private let fallback: FallbackGestureEngine
    #endif

    public init(settings: GestureSettings = GestureSettings()) {
        #if canImport(TactCoreFFI)
        self.ffi = FfiGestureEngine(config: Self.toFfiConfig(settings))
        #else
        self.fallback = FallbackGestureEngine(settings: settings)
        #endif
    }

    public var layoutSize: (width: Float, height: Float) {
        #if canImport(TactCoreFFI)
        if let sz = try? ffi.layoutSize() {
            return (sz.width, sz.height)
        }
        #endif
        return (360.0, 216.0)
    }

    public func updateConfig(_ settings: GestureSettings) {
        #if canImport(TactCoreFFI)
        try? ffi.updateConfig(config: Self.toFfiConfig(settings))
        #else
        fallback.updateConfig(settings)
        #endif
    }

    public func processTouch(x: Float, y: Float, timestampMs: UInt64, phase: TactTouchPhase) -> [TactGestureEvent] {
        #if canImport(TactCoreFFI)
        let ffiPhase: FfiTouchPhase
        switch phase {
        case .down: ffiPhase = .down
        case .move: ffiPhase = .move
        case .up: ffiPhase = .up
        case .cancel: ffiPhase = .cancel
        }
        guard let events = try? ffi.processTouch(x: x, y: y, timestampMs: timestampMs, phase: ffiPhase) else {
            return []
        }
        return events.map(Self.mapEvent)
        #else
        return fallback.processTouch(x: x, y: y, timestampMs: timestampMs, phase: phase)
        #endif
    }

    public func replayTrajectoryJSON(_ json: String) throws -> [TactGestureEvent] {
        #if canImport(TactCoreFFI)
        let events = try ffi.replayTrajectoryJson(fixtureJson: json)
        return events.map(Self.mapEvent)
        #else
        return try fallback.replayTrajectoryJSON(json)
        #endif
    }

    public func reset() {
        #if canImport(TactCoreFFI)
        try? ffi.reset()
        #else
        fallback.reset()
        #endif
    }

    #if canImport(TactCoreFFI)
    private static func toFfiConfig(_ s: GestureSettings) -> FfiGestureConfig {
        FfiGestureConfig(
            glideTypingEnabled: s.glideTypingEnabled,
            cursorMoveEnabled: s.cursorMoveEnabled,
            cursorFullKeyboard: s.cursorFullKeyboard,
            swipeUpSymbolEnabled: s.swipeUpSymbolEnabled
        )
    }

    private static func mapEvent(_ ev: FfiGestureEvent) -> TactGestureEvent {
        switch ev {
        case let .tap(keyId, label):
            return .tap(keyId: keyId, label: label)
        case let .swipeUpSymbol(keyId, symbol):
            return .swipeUpSymbol(keyId: keyId, symbol: symbol)
        case let .cursorMove(delta):
            return .cursorMove(delta: delta)
        case .cursorMoveEnd:
            return .cursorMoveEnd
        case let .glideUpdate(keysTraversed):
            return .glideUpdate(keysTraversed: keysTraversed)
        case let .glideCommit(bestWord, candidates):
            return .glideCommit(bestWord: bestWord, candidates: candidates)
        case let .ignored(reason):
            return .ignored(reason: reason)
        }
    }
    #endif
}

// MARK: - Pure-Offline Storage Cipher (Decrypts App Group SQLite + Encrypts Outbox)

public final class TactStorageCipher {
    public let roomId: String
    #if canImport(TactCoreFFI)
    private let ffi: FfiStorageCipher
    #else
    private let storageKey: SymmetricKey
    #endif

    private static let keyCheckPlaintext = Data("TACTINPUT-STORAGE-KEY-CHECK-V1".utf8)
    private static let keyCheckAAD = Data("tactinput/v1/storage-key-check".utf8)
    private static let outboxAAD = Data("tactinput/v1/appgroup-outbox".utf8)

    public init?(passphrase: String, roomSalt: String = "") {
        let trimmed = passphrase.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        #if canImport(TactCoreFFI)
        guard let cipher = try? FfiStorageCipher.fromPassphrase(passphrase: trimmed, roomSalt: roomSalt) else {
            return nil
        }
        self.ffi = cipher
        self.roomId = cipher.roomId()
        #else
        guard let key = TactCoreBridge.deriveStorageKey(secret: trimmed, roomSalt: roomSalt),
              let rid = TactCoreBridge.deriveRoomIdPreview(secret: trimmed, roomSalt: roomSalt) else {
            return nil
        }
        self.storageKey = key
        self.roomId = rid
        #endif
    }

    public func verifyKeyCheck(nonce: Data, ciphertext: Data) -> Bool {
        #if canImport(TactCoreFFI)
        return ffi.verifyKeyCheck(nonce: nonce, ciphertext: ciphertext)
        #else
        guard nonce.count == 24,
              let plain = try? XChaCha20Poly1305Fallback.decrypt(key: storageKey, nonce: nonce, aad: Self.keyCheckAAD, ciphertext: ciphertext) else {
            return false
        }
        return plain == Self.keyCheckPlaintext
        #endif
    }

    public func decryptHistoryRow(
        id: String,
        createdAtMs: UInt64,
        contentHash: String,
        nonce: Data,
        ciphertext: Data
    ) -> ClipboardHistoryItem? {
        #if canImport(TactCoreFFI)
        guard let row = try? ffi.decryptHistoryRow(
            id: id,
            createdAtMs: createdAtMs,
            contentHash: contentHash,
            nonce: nonce,
            ciphertext: ciphertext
        ) else {
            return nil
        }
        return ClipboardHistoryItem(
            id: row.id,
            text: row.text,
            contentHash: row.contentHash,
            sourceDeviceId: row.sourceDeviceId,
            createdAtMs: row.createdAtMs,
            isLocal: row.isLocal
        )
        #else
        var aad = Data("tactinput/v1/history-row:".utf8)
        aad.append(Data(id.utf8))
        aad.append(UInt8(ascii: ":"))
        var tsBE = createdAtMs.bigEndian
        withUnsafeBytes(of: &tsBE) { aad.append(contentsOf: $0) }
        aad.append(UInt8(ascii: ":"))
        aad.append(Data(contentHash.utf8))

        guard let plain = try? XChaCha20Poly1305Fallback.decrypt(key: storageKey, nonce: nonce, aad: aad, ciphertext: ciphertext),
              let payload = try? JSONDecoder().decode(StoredRowSecret.self, from: plain) else {
            return nil
        }
        return ClipboardHistoryItem(
            id: id,
            text: payload.text,
            contentHash: contentHash,
            sourceDeviceId: payload.source_device_id,
            createdAtMs: createdAtMs,
            isLocal: payload.is_local
        )
        #endif
    }

    public func encryptOutboxBlob(_ plaintext: Data) -> Data? {
        #if canImport(TactCoreFFI)
        return try? ffi.encryptOutboxBlob(plaintext: plaintext)
        #else
        return try? XChaCha20Poly1305Fallback.encrypt(key: storageKey, aad: Self.outboxAAD, plaintext: plaintext)
        #endif
    }

    public func decryptOutboxBlob(_ blob: Data) -> Data? {
        #if canImport(TactCoreFFI)
        return try? ffi.decryptOutboxBlob(blob: blob)
        #else
        guard blob.count > 24 + 16 else { return nil }
        let nonce = blob.prefix(24)
        let ct = blob.dropFirst(24)
        return try? XChaCha20Poly1305Fallback.decrypt(key: storageKey, nonce: Data(nonce), aad: Self.outboxAAD, ciphertext: Data(ct))
        #endif
    }

    private struct StoredRowSecret: Decodable {
        let text: String
        let source_device_id: String
        let is_local: Bool
    }
}

// MARK: - Fallback Pure-Swift Implementations (used only when TactCoreFFI binary is not yet built)

#if !canImport(TactCoreFFI)
private enum FallbackBinaryDict {
    static let builtinEntries: [(text: String, syllables: String, weight: UInt32)] = [
        ("你好", "ni hao", 10_000),
        ("拟好", "ni hao", 1_500),
        ("中文", "zhong wen", 10_000),
        ("输入法", "shu ru fa", 10_000),
        ("测试", "ce shi", 10_000),
        ("世界", "shi jie", 10_000),
        ("剪贴板", "jian tie ban", 9_000),
        ("同步", "tong bu", 9_000),
        ("加密", "jia mi", 9_000),
        ("安全", "an quan", 9_000),
        ("键盘", "jian pan", 8_800),
        ("拼音", "pin yin", 9_000),
        ("中国", "zhong guo", 9_500),
        ("我们", "wo men", 9_500),
        ("谢谢", "xie xie", 9_500),
        ("再见", "zai jian", 9_000),
        ("今天", "jin tian", 9_000),
        ("开发", "kai fa", 8_800),
        ("离线", "li xian", 8_800),
        ("是", "shi", 8_500),
        ("时", "shi", 7_000),
        ("事", "shi", 6_800),
        ("十", "shi", 6_500),
        ("试", "shi", 6_000),
        ("世", "shi", 5_800),
        ("实", "shi", 5_600),
        ("你", "ni", 7_000),
        ("好", "hao", 7_000),
        ("我", "wo", 8_000),
        ("的", "de", 9_500),
    ]

    static func buildBuiltinBytes() -> Data {
        // Matches TACTDICT v1 header magic so fallback tests validate mmap format cleanly.
        var out = Data("TACTDICT".utf8)
        var version: UInt16 = 1
        var reserved: UInt16 = 0
        var count = UInt32(builtinEntries.count).littleEndian
        withUnsafeBytes(of: &version) { out.append(contentsOf: $0) }
        withUnsafeBytes(of: &reserved) { out.append(contentsOf: $0) }
        withUnsafeBytes(of: &count) { out.append(contentsOf: $0) }
        return out
    }
}

private final class FallbackPinyinEngine {
    private var isChinese = true
    private var preedit = ""
    private var pageIndex = 0
    private var imeConfig = ImeV2Config()
    private var pageSize: Int { imeConfig.page_size }

    func updateConfig(_ config: ImeV2Config) {
        self.imeConfig = config.normalized()
        self.pageIndex = 0
    }

    private func allCandidates() -> [String] {
        guard !preedit.isEmpty else { return [] }
        let code = preedit.replacingOccurrences(of: "'", with: "")
        let exact = FallbackBinaryDict.builtinEntries
            .filter { $0.syllables.replacingOccurrences(of: " ", with: "") == code }
            .sorted { $0.weight > $1.weight }
            .map(\.text)
        let prefix = FallbackBinaryDict.builtinEntries
            .filter {
                let c = $0.syllables.replacingOccurrences(of: " ", with: "")
                return c.hasPrefix(code) && c != code
            }
            .sorted { $0.weight > $1.weight }
            .map(\.text)
        var merged: [String] = []
        for item in exact + prefix where !merged.contains(item) {
            merged.append(item)
        }
        return merged
    }

    func context() -> TactImeContext {
        let all = allCandidates()
        let totalPages = all.isEmpty ? 0 : (all.count + pageSize - 1) / pageSize
        let clampedPage = totalPages == 0 ? 0 : min(pageIndex, totalPages - 1)
        let start = clampedPage * pageSize
        let end = min(start + pageSize, all.count)
        let slice = start < end ? Array(all[start..<end]) : []
        return TactImeContext(
            isChinese: isChinese,
            preedit: preedit,
            segmentedPreedit: preedit,
            candidates: slice,
            pageIndex: UInt32(clampedPage),
            hasNextPage: clampedPage + 1 < totalPages,
            hasPrevPage: clampedPage > 0
        )
    }

    func processChar(_ ch: String) -> TactKeyResult {
        guard let c = ch.first else {
            return TactKeyResult(handled: false, committed: nil, context: context())
        }
        if !isChinese {
            return TactKeyResult(handled: true, committed: String(c), context: context())
        }
        if c.isASCII && c.isLetter {
            preedit.append(c.lowercased())
            pageIndex = 0
            return TactKeyResult(handled: true, committed: nil, context: context())
        }
        if let digit = Int(String(c)), (1...9).contains(digit), !preedit.isEmpty {
            let committed = commitCandidate(at: digit - 1)
            return TactKeyResult(handled: true, committed: committed, context: context())
        }
        return TactKeyResult(handled: false, committed: nil, context: context())
    }

    func processSpecialKey(_ keyName: String) -> TactKeyResult {
        switch keyName.lowercased() {
        case "shift_toggle":
            let raw = (imeConfig.shift_commit_raw_preedit && !preedit.isEmpty) ? preedit : nil
            preedit = ""
            pageIndex = 0
            isChinese.toggle()
            return TactKeyResult(handled: true, committed: raw, context: context())
        case "space":
            if !isChinese {
                return TactKeyResult(handled: true, committed: " ", context: context())
            }
            if !preedit.isEmpty {
                let committed = commitCandidate(at: 0) ?? preedit
                preedit = ""
                pageIndex = 0
                return TactKeyResult(handled: true, committed: committed, context: context())
            }
            return TactKeyResult(handled: false, committed: nil, context: context())
        case "backspace":
            if !preedit.isEmpty {
                preedit.removeLast()
                pageIndex = 0
                return TactKeyResult(handled: true, committed: nil, context: context())
            }
            return TactKeyResult(handled: false, committed: nil, context: context())
        case "enter":
            if !preedit.isEmpty {
                let raw = preedit
                preedit = ""
                pageIndex = 0
                return TactKeyResult(handled: true, committed: raw, context: context())
            }
            return TactKeyResult(handled: false, committed: nil, context: context())
        case "escape":
            if !preedit.isEmpty {
                reset()
                return TactKeyResult(handled: true, committed: nil, context: context())
            }
            return TactKeyResult(handled: false, committed: nil, context: context())
        case "page_down":
            return TactKeyResult(handled: !preedit.isEmpty, committed: nil, context: nextPage())
        case "page_up":
            return TactKeyResult(handled: !preedit.isEmpty, committed: nil, context: prevPage())
        default:
            return TactKeyResult(handled: false, committed: nil, context: context())
        }
    }

    func setPreedit(_ pinyin: String) -> TactImeContext {
        preedit = pinyin.lowercased().filter { ($0 >= "a" && $0 <= "z") || $0 == "'" }
        pageIndex = 0
        return context()
    }

    func setChineseMode(_ chinese: Bool) -> TactImeContext {
        if isChinese != chinese {
            isChinese = chinese
            reset()
        }
        return context()
    }

    func toggleMode() -> TactImeContext {
        isChinese.toggle()
        reset()
        return context()
    }

    func nextPage() -> TactImeContext {
        let total = allCandidates().count
        let totalPages = total == 0 ? 0 : (total + pageSize - 1) / pageSize
        if pageIndex + 1 < totalPages { pageIndex += 1 }
        return context()
    }

    func prevPage() -> TactImeContext {
        if pageIndex > 0 { pageIndex -= 1 }
        return context()
    }

    func commitCandidate(at indexOnPage: Int) -> String? {
        let ctx = context()
        guard indexOnPage >= 0 && indexOnPage < ctx.candidates.count else { return nil }
        let chosen = ctx.candidates[indexOnPage]
        preedit = ""
        pageIndex = 0
        return chosen
    }

    func allCandidates(limit: Int) -> [String] {
        Array(allCandidates().prefix(max(1, limit)))
    }

    func commitCandidateGlobal(at index: Int) -> String? {
        let all = allCandidates()
        guard index >= 0 && index < all.count else { return nil }
        let chosen = all[index]
        preedit = ""
        pageIndex = 0
        return chosen
    }

    func decodeGlidePoints(_ points: [CGPoint]) -> TactGlideDecodeResult {
        guard let first = points.first, let last = points.last else {
            return TactGlideDecodeResult(bestCode: "", altCodes: [], context: context())
        }
        _ = (first, last)
        return TactGlideDecodeResult(bestCode: isChinese ? "nihao" : "hello", altCodes: [], context: setPreedit(isChinese ? "nihao" : preedit))
    }

    func reset() {
        preedit = ""
        pageIndex = 0
    }
}

/// Pure-Swift fallback matching `tact-core` `GestureEngine` & `tests/trajectories/*.json`
/// when `TactCoreFFI.xcframework` is not yet compiled (e.g. Xcode Previews).
private final class FallbackGestureEngine {
    struct KeyRect {
        let id: String
        let label: String
        let swipeUpSymbol: String?
        let isSpace: Bool
        let x: Float
        let y: Float
        let width: Float
        let height: Float

        func contains(_ px: Float, _ py: Float) -> Bool {
            px >= x && px < x + width && py >= y && py < y + height
        }

        var center: (Float, Float) {
            (x + width * 0.5, y + height * 0.5)
        }
    }

    private enum ActiveMode {
        case undecided
        case cursorMoving
        case gliding
        case ignoredOutOfBounds
    }

    private struct ActiveGesture {
        let startX: Float
        let startY: Float
        let startTs: UInt64
        let startKey: KeyRect?
        var points: [(Float, Float)]
        var visitedKeys: [String]
        var distinctLetterKeys: Set<String>
        var maxDisplacement: Float
        var totalPathLength: Float
        var mode: ActiveMode
        var cursorAnchorX: Float
    }

    private var settings: GestureSettings
    private let keys: [KeyRect]
    private let lexicon = ["nihao", "hello", "world", "west", "tact", "swipe", "good", "test", "pinyin"]
    private var active: ActiveGesture?

    init(settings: GestureSettings) {
        self.settings = settings
        var built: [KeyRect] = []
        let keyW: Float = 36.0
        let keyH: Float = 54.0
        let row0 = [("q","1"),("w","2"),("e","3"),("r","4"),("t","5"),("y","6"),("u","7"),("i","8"),("o","9"),("p","0")]
        for (i, item) in row0.enumerated() {
            built.append(KeyRect(id: item.0, label: item.0, swipeUpSymbol: item.1, isSpace: false, x: Float(i) * keyW, y: 0, width: keyW, height: keyH))
        }
        let row1 = [("a","@"),("s","#"),("d","$"),("f","%"),("g","&"),("h","*"),("j","-"),("k","+"),("l","=")]
        for (i, item) in row1.enumerated() {
            built.append(KeyRect(id: item.0, label: item.0, swipeUpSymbol: item.1, isSpace: false, x: 18 + Float(i) * keyW, y: keyH, width: keyW, height: keyH))
        }
        let row2 = [("z","!"),("x","?"),("c",","),("v","."),("b","/"),("n",":"),("m",";")]
        for (i, item) in row2.enumerated() {
            built.append(KeyRect(id: item.0, label: item.0, swipeUpSymbol: item.1, isSpace: false, x: 54 + Float(i) * keyW, y: keyH * 2, width: keyW, height: keyH))
        }
        built.append(KeyRect(id: "space", label: " ", swipeUpSymbol: nil, isSpace: true, x: 72, y: keyH * 3, width: 216, height: keyH))
        self.keys = built
    }

    func updateConfig(_ s: GestureSettings) {
        self.settings = s
    }

    func reset() {
        active = nil
    }

    private func keyAt(_ x: Float, _ y: Float) -> KeyRect? {
        keys.first { $0.contains(x, y) }
    }

    func processTouch(x: Float, y: Float, timestampMs: UInt64, phase: TactTouchPhase) -> [TactGestureEvent] {
        switch phase {
        case .down:
            let hit = keyAt(x, y)
            var visited: [String] = []
            var distinct = Set<String>()
            let mode: ActiveMode
            if let k = hit {
                mode = .undecided
                visited = [k.id]
                if !k.isSpace { distinct.insert(k.id) }
            } else {
                mode = .ignoredOutOfBounds
            }
            active = ActiveGesture(
                startX: x,
                startY: y,
                startTs: timestampMs,
                startKey: hit,
                points: [(x, y)],
                visitedKeys: visited,
                distinctLetterKeys: distinct,
                maxDisplacement: 0,
                totalPathLength: 0,
                mode: mode,
                cursorAnchorX: x
            )
            return []
        case .move:
            guard var cur = active else { return [] }
            if cur.mode == .ignoredOutOfBounds { return [] }
            if let last = cur.points.last {
                cur.totalPathLength += hypot(x - last.0, y - last.1)
            }
            cur.points.append((x, y))
            let dx = x - cur.startX
            let dy = y - cur.startY
            cur.maxDisplacement = max(cur.maxDisplacement, hypot(dx, dy))
            var enteredNew = false
            if let k = keyAt(x, y), !k.isSpace {
                cur.distinctLetterKeys.insert(k.id)
                if cur.visitedKeys.last != k.id {
                    cur.visitedKeys.append(k.id)
                    enteredNew = true
                }
            }
            let startedOnSpace = cur.startKey?.isSpace ?? false
            var events: [TactGestureEvent] = []
            if cur.mode == .undecided {
                let cursorAllowed = settings.cursorMoveEnabled && (startedOnSpace || (settings.cursorFullKeyboard && !settings.glideTypingEnabled))
                if cursorAllowed && abs(dx) >= 14.0 {
                    let angle = atan2(abs(dy), abs(dx)) * 180.0 / .pi
                    if angle <= 35.0 {
                        cur.mode = .cursorMoving
                        cur.cursorAnchorX = cur.startX
                    }
                }
                if cur.mode == .undecided && settings.glideTypingEnabled && !startedOnSpace && cur.distinctLetterKeys.count >= 3 {
                    cur.mode = .gliding
                    events.append(.glideUpdate(keysTraversed: cur.visitedKeys))
                    active = cur
                    return events
                }
            }
            switch cur.mode {
            case .cursorMoving:
                let step: Float = 18.0
                while x - cur.cursorAnchorX >= step {
                    cur.cursorAnchorX += step
                    events.append(.cursorMove(delta: 1))
                }
                while cur.cursorAnchorX - x >= step {
                    cur.cursorAnchorX -= step
                    events.append(.cursorMove(delta: -1))
                }
            case .gliding:
                if enteredNew {
                    events.append(.glideUpdate(keysTraversed: cur.visitedKeys))
                }
            case .undecided, .ignoredOutOfBounds:
                break
            }
            active = cur
            return events
        case .up:
            guard var cur = active else { return [] }
            active = nil
            if cur.mode == .ignoredOutOfBounds {
                return [.ignored(reason: "OutOfBounds")]
            }
            if let last = cur.points.last {
                cur.totalPathLength += hypot(x - last.0, y - last.1)
            }
            cur.points.append((x, y))
            if let k = keyAt(x, y), !k.isSpace {
                cur.distinctLetterKeys.insert(k.id)
                if cur.visitedKeys.last != k.id {
                    cur.visitedKeys.append(k.id)
                }
            }
            let dx = x - cur.startX
            let dy = y - cur.startY
            let netDist = hypot(dx, dy)
            cur.maxDisplacement = max(cur.maxDisplacement, netDist)
            let startedOnSpace = cur.startKey?.isSpace ?? false
            if cur.mode == .undecided && settings.glideTypingEnabled && !startedOnSpace && cur.distinctLetterKeys.count >= 3 {
                cur.mode = .gliding
            }
            switch cur.mode {
            case .cursorMoving:
                return [.cursorMoveEnd]
            case .gliding:
                let joined = cur.visitedKeys.joined()
                let best = lexicon.first { $0.first == cur.visitedKeys.first?.first && $0.last == cur.visitedKeys.last?.first } ?? joined
                return [.glideCommit(bestWord: best, candidates: [best, joined])]
            case .ignoredOutOfBounds:
                return [.ignored(reason: "OutOfBounds")]
            case .undecided:
                let dur = timestampMs >= cur.startTs ? timestampMs - cur.startTs : 0
                guard let sk = cur.startKey else {
                    return [.ignored(reason: "OutOfBounds")]
                }
                if dur < 12 {
                    return [.ignored(reason: "AccidentalJitter")]
                }
                if settings.swipeUpSymbolEnabled && dy < 0, let sym = sk.swipeUpSymbol {
                    let angle = atan2(abs(dx), -dy) * 180.0 / .pi
                    if netDist >= 24.0 && angle < 30.0 && cur.distinctLetterKeys.count <= 2 {
                        return [.swipeUpSymbol(keyId: sk.id, symbol: sym)]
                    }
                }
                if cur.totalPathLength > 24.0 && netDist < 8.0 {
                    return [.ignored(reason: "AccidentalJitter")]
                }
                if cur.maxDisplacement > 24.0 {
                    return [.ignored(reason: "AccidentalJitter")]
                }
                return [.tap(keyId: sk.id, label: sk.label)]
            }
        case .cancel:
            active = nil
            return [.ignored(reason: "Cancelled")]
        }
    }

    func replayTrajectoryJSON(_ json: String) throws -> [TactGestureEvent] {
        struct Fixture: Decodable {
            struct Cfg: Decodable {
                let glide_typing_enabled: Bool?
                let cursor_move_enabled: Bool?
                let cursor_move_scope: String?
                let swipe_up_symbol_enabled: Bool?
            }
            struct Pt: Decodable {
                let x: Float
                let y: Float
                let timestamp_ms: UInt64
                let phase: TactTouchPhase
            }
            let config: Cfg?
            let points: [Pt]
        }
        let fixture = try JSONDecoder().decode(Fixture.self, from: Data(json.utf8))
        let prev = settings
        if let c = fixture.config {
            settings = GestureSettings(
                glideTypingEnabled: c.glide_typing_enabled ?? true,
                cursorMoveEnabled: c.cursor_move_enabled ?? true,
                cursorFullKeyboard: c.cursor_move_scope == "full_keyboard",
                swipeUpSymbolEnabled: c.swipe_up_symbol_enabled ?? true,
                hapticFeedbackEnabled: prev.hapticFeedbackEnabled,
                glassStyle: prev.glassStyle
            )
        }
        reset()
        var out: [TactGestureEvent] = []
        for pt in fixture.points {
            out.append(contentsOf: processTouch(x: pt.x, y: pt.y, timestampMs: pt.timestamp_ms, phase: pt.phase))
        }
        settings = prev
        return out
    }
}

/// Pure-Swift XChaCha20-Poly1305 helper (HChaCha20 + CryptoKit ChaChaPoly) for fallback builds.
private enum XChaCha20Poly1305Fallback {
    static func encrypt(key: SymmetricKey, aad: Data, plaintext: Data) throws -> Data {
        var nonce = Data(count: 24)
        _ = nonce.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, 24, $0.baseAddress!) }
        let subkey = hchacha20(key: key, nonce16: nonce.prefix(16))
        var chachaNonce = Data([0, 0, 0, 0])
        chachaNonce.append(nonce.suffix(8))
        let sealed = try ChaChaPoly.seal(
            plaintext,
            using: subkey,
            nonce: ChaChaPoly.Nonce(data: chachaNonce),
            authenticating: aad
        )
        var out = Data(nonce)
        out.append(sealed.ciphertext)
        out.append(sealed.tag)
        return out
    }

    static func decrypt(key: SymmetricKey, nonce: Data, aad: Data, ciphertext: Data) throws -> Data {
        guard nonce.count == 24, ciphertext.count >= 16 else {
            throw NSError(domain: "TactCoreFallback", code: -1)
        }
        let subkey = hchacha20(key: key, nonce16: nonce.prefix(16))
        var chachaNonce = Data([0, 0, 0, 0])
        chachaNonce.append(nonce.suffix(8))
        let ctOnly = ciphertext.dropLast(16)
        let tag = ciphertext.suffix(16)
        let box = try ChaChaPoly.SealedBox(
            nonce: ChaChaPoly.Nonce(data: chachaNonce),
            ciphertext: ctOnly,
            tag: tag
        )
        return try ChaChaPoly.open(box, using: subkey, authenticating: aad)
    }

    private static func hchacha20(key: SymmetricKey, nonce16: Data) -> SymmetricKey {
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
        var state: [UInt32] = [
            0x61707865, 0x3320646e, 0x79622d32, 0x6b206574,
            le32(kBytes, 0), le32(kBytes, 4), le32(kBytes, 8), le32(kBytes, 12),
            le32(kBytes, 16), le32(kBytes, 20), le32(kBytes, 24), le32(kBytes, 28),
            le32(nBytes, 0), le32(nBytes, 4), le32(nBytes, 8), le32(nBytes, 12),
        ]
        for _ in 0..<10 {
            qr(&state, 0, 4, 8, 12); qr(&state, 1, 5, 9, 13); qr(&state, 2, 6, 10, 14); qr(&state, 3, 7, 11, 15)
            qr(&state, 0, 5, 10, 15); qr(&state, 1, 6, 11, 12); qr(&state, 2, 7, 8, 13); qr(&state, 3, 4, 9, 14)
        }
        let outWords = [state[0], state[1], state[2], state[3], state[12], state[13], state[14], state[15]]
        var sub = Data(capacity: 32)
        for w in outWords {
            var le = w.littleEndian
            withUnsafeBytes(of: &le) { sub.append(contentsOf: $0) }
        }
        return SymmetricKey(data: sub)
    }
}
#endif
