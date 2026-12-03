import Foundation
import CryptoKit

public struct DictSyncReport: Equatable, Sendable {
    public let checkedCount: Int
    public let updatedNames: [String]
    public let skippedDisabledCount: Int
    public let alreadyLatestCount: Int

    public init(
        checkedCount: Int = 0,
        updatedNames: [String] = [],
        skippedDisabledCount: Int = 0,
        alreadyLatestCount: Int = 0
    ) {
        self.checkedCount = checkedCount
        self.updatedNames = updatedNames
        self.skippedDisabledCount = skippedDisabledCount
        self.alreadyLatestCount = alreadyLatestCount
    }
}

public enum DictPackManagerError: LocalizedError {
    case invalidURL(String)
    case httpStatus(Int)
    case invalidManifest(String)
    case invalidSha256(String)
    case sha256Mismatch(expected: String, actual: String)
    case invalidBinaryDictHeader
    case packNotFound(String)
    case cannotDeleteBuiltin

    public var errorDescription: String? {
        switch self {
        case let .invalidURL(url): return "词库源地址无效：\(url)"
        case let .httpStatus(code): return "下载词库失败（HTTP \(code)）"
        case let .invalidManifest(msg): return "词库清单格式无效：\(msg)"
        case let .invalidSha256(val): return "无效的 SHA-256 校验值：\(val)"
        case let .sha256Mismatch(expected, actual):
            return "词库 SHA-256 校验失败（期望 \(expected.prefix(12))，实际 \(actual.prefix(12))）"
        case .invalidBinaryDictHeader: return "下载的词库文件不是有效的 TACTDIC2 格式"
        case let .packNotFound(id): return "未找到词库：\(id)"
        case .cannotDeleteBuiltin: return "内置词库无法直接删除，可通过开关停用"
        }
    }
}

/// Host-App-only layered dictionary pack manager (`dicts_active.json` + bundled `builtin_manifest.json`).
///
/// Uses `URLSession` + `CryptoKit` SHA-256 verification and writes immutable content-addressed
/// `<id>_<sha8>.tactdict` files into the App Group container so the offline Keyboard Extension
/// can hot-reload via read-only `mmap` without ever touching the network.
public enum DictPackManagerService {
    public static let autoSyncIntervalSecs: UInt64 = 6 * 3600
    private static let tactDictV2Magic = Data("TACTDIC2".utf8)

    public static func defaultManifestURL(githubRepo: String = TactAppGroup.defaultGitHubRepo) -> String {
        let clean = githubRepo.trimmingCharacters(in: CharacterSet(charactersIn: "/ "))
        let repo = clean.isEmpty ? TactAppGroup.defaultGitHubRepo : clean
        return "https://github.com/\(repo)/releases/latest/download/dict-manifest.json"
    }

    public static func resolveManifestURL(overrideURL: String? = nil, settings: AppSettings) -> String {
        if let ov = overrideURL?.trimmingCharacters(in: .whitespacesAndNewlines), !ov.isEmpty {
            return ov
        }
        if let saved = settings.dict_manifest_url?.trimmingCharacters(in: .whitespacesAndNewlines), !saved.isEmpty {
            return saved
        }
        return defaultManifestURL(githubRepo: settings.github_repo)
    }

    public static func shouldRunAutoSync(settings: AppSettings, nowUnixSecs: UInt64, force: Bool) -> Bool {
        if force { return true }
        guard settings.auto_update_dicts else { return false }
        if settings.last_dict_sync_unix_secs == 0 { return true }
        return nowUnixSecs >= settings.last_dict_sync_unix_secs
            && (nowUnixSecs - settings.last_dict_sync_unix_secs) >= autoSyncIntervalSecs
    }

    public static func sanitizePackId(_ raw: String) -> String {
        let cleaned = raw
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
            .map { ch -> Character in
                if ch.isASCII && (ch.isLetter || ch.isNumber || ch == "-" || ch == "_") {
                    return ch
                }
                return "-"
            }
        let trimmed = String(cleaned).trimmingCharacters(in: CharacterSet(charactersIn: "-_"))
        if trimmed.isEmpty {
            return "custom-pack"
        }
        return String(trimmed.prefix(48))
    }

    public static func immutablePackFilename(packId: String, sha256Hex: String) -> String {
        let safeId = sanitizePackId(packId)
        let hexChars = sha256Hex.trimmingCharacters(in: .whitespacesAndNewlines)
            .filter { $0.isHexDigit }
            .prefix(8)
            .lowercased()
        let hash8 = hexChars.count == 8 ? String(hexChars) : "00000000"
        return "\(safeId)_\(hash8).tactdict"
    }

    public static func loadBuiltinManifest(bundleResourcePath: String? = Bundle.main.resourcePath) -> BuiltinDictManifestModel {
        guard let root = bundleResourcePath, !root.isEmpty else {
            return BuiltinDictManifestModel()
        }
        let manifestURL = URL(fileURLWithPath: root, isDirectory: true)
            .appendingPathComponent("packs", isDirectory: true)
            .appendingPathComponent("builtin_manifest.json", isDirectory: false)
        return BuiltinDictManifestModel.loadOrDefault(from: manifestURL)
    }

    public static func listEffectivePacks(
        containerURL: URL? = nil,
        bundleResourcePath: String? = Bundle.main.resourcePath
    ) -> [EffectivePackEntryModel] {
        let active = ActiveDictManifestModel.loadOrDefault(from: TactAppGroup.activeDictManifestURL(in: containerURL))
        let builtin = loadBuiltinManifest(bundleResourcePath: bundleResourcePath)
        var builtinById: [String: ActivePackRecordModel] = [:]
        for b in builtin.packs where !b.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            builtinById[b.id] = b
        }

        var seenIds = Set<String>()
        var out: [EffectivePackEntryModel] = []

        for pack in active.packs {
            if !pack.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                seenIds.insert(pack.id)
            }
            let builtinRec = builtinById[pack.id]
            let isBuiltin = builtinRec != nil || pack.id.hasPrefix("builtin-")

            if let b = builtinRec {
                if PackVersionComparator.compare(b.version, pack.version) == .orderedDescending {
                    var merged = b
                    merged.enabled = pack.enabled
                    merged.priority_bias = pack.priority_bias
                    out.append(EffectivePackEntryModel(record: merged, source: .builtin, isBuiltin: true))
                    continue
                }
                let src: EffectivePackSource = pack.sha256.caseInsensitiveCompare(b.sha256) == .orderedSame
                    ? .builtin
                    : .builtinUpdated
                out.append(EffectivePackEntryModel(record: pack, source: src, isBuiltin: true))
            } else {
                let src: EffectivePackSource
                if isBuiltin {
                    src = .builtinUpdated
                } else if pack.category == "local" {
                    src = .local
                } else {
                    src = .subscribed
                }
                out.append(EffectivePackEntryModel(record: pack, source: src, isBuiltin: isBuiltin))
            }
        }

        for b in builtin.packs where !b.id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !seenIds.contains(b.id) {
            out.append(EffectivePackEntryModel(record: b, source: .builtin, isBuiltin: true))
        }

        return out
    }

    @discardableResult
    public static func setPackEnabled(
        packId: String,
        enabled: Bool,
        containerURL: URL? = nil,
        bundleResourcePath: String? = Bundle.main.resourcePath
    ) throws -> ActiveDictManifestModel {
        let activeURL = TactAppGroup.activeDictManifestURL(in: containerURL)
        var active = ActiveDictManifestModel.loadOrDefault(from: activeURL)
        if !materializeBuiltinOverride(&active, packId: packId, bundleResourcePath: bundleResourcePath) {
            throw DictPackManagerError.packNotFound(packId)
        }
        guard let idx = active.packs.firstIndex(where: { $0.id == packId }) else {
            throw DictPackManagerError.packNotFound(packId)
        }
        active.packs[idx].enabled = enabled
        active.generation &+= 1
        try active.save(to: activeURL)
        DarwinNotificationBridge.post(TactDarwinNotification.settingsUpdated)
        return active
    }

    @discardableResult
    public static func resetPackToBuiltin(
        packId: String,
        containerURL: URL? = nil,
        bundleResourcePath: String? = Bundle.main.resourcePath
    ) throws -> ActiveDictManifestModel {
        let activeURL = TactAppGroup.activeDictManifestURL(in: containerURL)
        var active = ActiveDictManifestModel.loadOrDefault(from: activeURL)
        let builtin = loadBuiltinManifest(bundleResourcePath: bundleResourcePath)
        let isBundled = builtin.packs.contains(where: { $0.id == packId })
        let before = active.packs.count
        active.packs.removeAll { $0.id == packId }
        if active.packs.count == before {
            if isBundled {
                throw DictPackManagerError.cannotDeleteBuiltin
            }
            throw DictPackManagerError.packNotFound(packId)
        }
        active.generation &+= 1
        try active.save(to: activeURL)
        gcUnusedPacks(containerURL: containerURL, activeManifest: active)
        DarwinNotificationBridge.post(TactDarwinNotification.settingsUpdated)
        return active
    }

    public static func syncPacks(
        containerURL: URL? = nil,
        bundleResourcePath: String? = Bundle.main.resourcePath,
        manifestURL rawManifestURL: String
    ) async throws -> DictSyncReport {
        let trimmed = rawManifestURL.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: trimmed), url.scheme?.hasPrefix("http") == true else {
            throw DictPackManagerError.invalidURL(rawManifestURL)
        }

        var req = URLRequest(url: url)
        req.setValue("application/json, */*", forHTTPHeaderField: "Accept")
        req.setValue("TactInput-iOS/\(TactAppGroup.appVersion)", forHTTPHeaderField: "User-Agent")

        let (data, response) = try await URLSession.shared.data(for: req)
        if let http = response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
            throw DictPackManagerError.httpStatus(http.statusCode)
        }

        let remoteManifest: DictSubscriptionManifestModel
        do {
            remoteManifest = try JSONDecoder().decode(DictSubscriptionManifestModel.self, from: data)
        } catch {
            throw DictPackManagerError.invalidManifest(error.localizedDescription)
        }
        if remoteManifest.schema_version == 0 {
            throw DictPackManagerError.invalidManifest("schema_version 必须 >= 1")
        }

        let activeURL = TactAppGroup.activeDictManifestURL(in: containerURL)
        var active = ActiveDictManifestModel.loadOrDefault(from: activeURL)
        let builtin = loadBuiltinManifest(bundleResourcePath: bundleResourcePath)

        var checked = 0
        var updatedNames: [String] = []
        var skippedDisabled = 0
        var alreadyLatest = 0

        for remote in remoteManifest.packs {
            let remoteId = sanitizePackId(remote.id)
            let activeRec = active.packs.first(where: { $0.id == remoteId })
            let builtinRec = builtin.packs.first(where: { $0.id == remoteId })
            let isBuiltin = remoteId.hasPrefix("builtin-") || builtinRec != nil
            if !isBuiltin && activeRec == nil {
                continue
            }
            checked += 1

            if let activeRec, !activeRec.enabled {
                skippedDisabled += 1
                continue
            }

            let effectiveLocal: ActivePackRecordModel?
            switch (activeRec, builtinRec) {
            case let (a?, b?):
                effectiveLocal = PackVersionComparator.compare(b.version, a.version) == .orderedDescending ? b : a
            case let (a?, nil):
                effectiveLocal = a
            case let (nil, b?):
                effectiveLocal = b
            case (nil, nil):
                effectiveLocal = nil
            }

            if let cur = effectiveLocal {
                let sameHash = !cur.sha256.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    && cur.sha256.caseInsensitiveCompare(remote.sha256.trimmingCharacters(in: .whitespacesAndNewlines)) == .orderedSame
                let localNewer = PackVersionComparator.compare(cur.version, remote.version) == .orderedDescending
                if sameHash || localNewer {
                    alreadyLatest += 1
                    continue
                }
            }

            let installed = try await installOrUpdatePack(
                remote,
                defaultBias: isBuiltin ? -1000 : -1500,
                containerURL: containerURL
            )
            active.packs.removeAll { $0.id == installed.id }
            active.packs.append(installed)
            updatedNames.append(installed.name)
        }

        if !updatedNames.isEmpty {
            active.generation &+= 1
            try active.save(to: activeURL)
            gcUnusedPacks(containerURL: containerURL, activeManifest: active)
            DarwinNotificationBridge.post(TactDarwinNotification.settingsUpdated)
        }

        return DictSyncReport(
            checkedCount: checked,
            updatedNames: updatedNames,
            skippedDisabledCount: skippedDisabled,
            alreadyLatestCount: alreadyLatest
        )
    }

    private static func installOrUpdatePack(
        _ pack: DictSubscriptionPackModel,
        defaultBias: Int16,
        containerURL: URL?
    ) async throws -> ActivePackRecordModel {
        let packId = sanitizePackId(pack.id)
        let expectedSha = pack.sha256.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard expectedSha.count == 64, expectedSha.allSatisfy(\.isHexDigit) else {
            throw DictPackManagerError.invalidSha256(pack.sha256)
        }

        let packsDir = TactAppGroup.dictPacksDirectory(in: containerURL)
        let filename = immutablePackFilename(packId: packId, sha256Hex: expectedSha)
        let finalURL = packsDir.appendingPathComponent(filename, isDirectory: false)

        let alreadyValid: Bool = {
            guard FileManager.default.fileExists(atPath: finalURL.path),
                  let sha = try? sha256Hex(of: finalURL),
                  sha == expectedSha,
                  let _ = try? validateTactDictV2Header(at: finalURL) else {
                return false
            }
            return true
        }()

        if !alreadyValid {
            guard let downloadURL = URL(string: pack.download_url.trimmingCharacters(in: .whitespacesAndNewlines)) else {
                throw DictPackManagerError.invalidURL(pack.download_url)
            }
            var req = URLRequest(url: downloadURL)
            req.setValue("TactInput-iOS/\(TactAppGroup.appVersion)", forHTTPHeaderField: "User-Agent")
            let (tempDownloadedURL, response) = try await URLSession.shared.download(for: req)
            defer { try? FileManager.default.removeItem(at: tempDownloadedURL) }

            if let http = response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
                throw DictPackManagerError.httpStatus(http.statusCode)
            }

            let actualSha = try sha256Hex(of: tempDownloadedURL)
            guard actualSha == expectedSha else {
                throw DictPackManagerError.sha256Mismatch(expected: expectedSha, actual: actualSha)
            }
            _ = try validateTactDictV2Header(at: tempDownloadedURL)

            let fm = FileManager.default
            try fm.createDirectory(at: packsDir, withIntermediateDirectories: true)
            if fm.fileExists(atPath: finalURL.path) {
                _ = try? fm.replaceItemAt(finalURL, withItemAt: tempDownloadedURL)
            } else {
                try fm.moveItem(at: tempDownloadedURL, to: finalURL)
            }
        }

        let verifiedEntries = try validateTactDictV2Header(at: finalURL)
        let active = ActiveDictManifestModel.loadOrDefault(from: TactAppGroup.activeDictManifestURL(in: containerURL))
        let prev = active.packs.first(where: { $0.id == packId })

        let trimmedName = pack.name.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedCat = pack.category.trimmingCharacters(in: .whitespacesAndNewlines)
        return ActivePackRecordModel(
            id: packId,
            name: trimmedName.isEmpty ? packId : trimmedName,
            category: trimmedCat.isEmpty ? "topic" : trimmedCat,
            version: pack.version,
            updated_at: pack.updated_at,
            filename: filename,
            sha256: expectedSha,
            entry_count: max(verifiedEntries, pack.entry_count),
            enabled: prev?.enabled ?? true,
            priority_bias: prev?.priority_bias ?? defaultBias,
            license: pack.license,
            source_url: pack.download_url
        )
    }

    private static func materializeBuiltinOverride(
        _ active: inout ActiveDictManifestModel,
        packId: String,
        bundleResourcePath: String?
    ) -> Bool {
        if active.packs.contains(where: { $0.id == packId }) {
            return true
        }
        let builtin = loadBuiltinManifest(bundleResourcePath: bundleResourcePath)
        if let found = builtin.packs.first(where: { $0.id == packId }) {
            active.packs.append(found)
            return true
        }
        return false
    }

    private static func sha256Hex(of fileURL: URL) throws -> String {
        let handle = try FileHandle(forReadingFrom: fileURL)
        defer { try? handle.close() }
        var hasher = SHA256()
        while true {
            let chunk = try handle.read(upToCount: 64 * 1024) ?? Data()
            if chunk.isEmpty { break }
            hasher.update(data: chunk)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    private static func validateTactDictV2Header(at fileURL: URL) throws -> UInt32 {
        let handle = try FileHandle(forReadingFrom: fileURL)
        defer { try? handle.close() }
        guard let header = try handle.read(upToCount: 64),
              header.count == 64,
              header.prefix(8) == tactDictV2Magic else {
            throw DictPackManagerError.invalidBinaryDictHeader
        }
        // Bytes [16..20] hold little-endian u32 lexicon_count.
        let b0 = UInt32(header[16])
        let b1 = UInt32(header[17]) << 8
        let b2 = UInt32(header[18]) << 16
        let b3 = UInt32(header[19]) << 24
        return b0 | b1 | b2 | b3
    }

    public static func gcUnusedPacks(containerURL: URL?, activeManifest: ActiveDictManifestModel) {
        let packsDir = TactAppGroup.dictPacksDirectory(in: containerURL)
        let activeFilenames = Set(activeManifest.packs.map(\.filename).filter { !$0.isEmpty })
        guard let contents = try? FileManager.default.contentsOfDirectory(at: packsDir, includingPropertiesForKeys: nil) else {
            return
        }
        for url in contents where url.pathExtension == "tactdict" {
            if !activeFilenames.contains(url.lastPathComponent) {
                try? FileManager.default.removeItem(at: url)
            }
        }
    }
}
