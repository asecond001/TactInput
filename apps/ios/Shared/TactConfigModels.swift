import Foundation

/// Network routing strategy matching PC `apps/windows-app/src/config.rs::RoutingMode`.
public enum RoutingMode: String, Codable, CaseIterable, Sendable {
    case lanFirst = "lan-first"
    case lanOnly = "lan-only"
    case relayOnly = "relay-only"

    public var label: String {
        switch self {
        case .lanFirst: return "局域网直连优先（中继回退）"
        case .lanOnly: return "仅局域网直连"
        case .relayOnly: return "仅通过中继服务器"
        }
    }
}

/// Relay authentication mode matching PC `apps/windows-app/src/config.rs::RelayAuthMode`.
public enum RelayAuthMode: String, Codable, CaseIterable, Sendable {
    case none
    case bearerToken
    case hmacSha256

    public var label: String {
        switch self {
        case .none: return "无认证"
        case .bearerToken: return "静态令牌 (Bearer Token)"
        case .hmacSha256: return "HMAC-SHA256 签名密钥"
        }
    }
}

/// Exact field-for-field contract with PC `%LOCALAPPDATA%\TactInput\data\config.json`
/// (`apps/windows-app/src/config.rs::DaemonFileConfig`).
public struct DaemonFileConfig: Codable, Equatable, Sendable {
    public var device_id: String?
    public var pipe: String?
    public var relay: String?
    public var relay_token: String?
    public var relay_hmac_secret: String?
    public var room: String?
    public var secret: String?
    public var lan_port: UInt16?
    public var lan_peers: [String]?
    public var no_lan_discovery: Bool?
    public var routing: RoutingMode?
    public var db: String?
    public var headless: Bool?
    public var max_history_entries: Int?
    public var mirror_to_relay_when_connected: Bool?
    public var shutdown_event: String?

    public init(
        device_id: String? = nil,
        pipe: String? = nil,
        relay: String? = nil,
        relay_token: String? = nil,
        relay_hmac_secret: String? = nil,
        room: String? = nil,
        secret: String? = nil,
        lan_port: UInt16? = 0,
        lan_peers: [String]? = nil,
        no_lan_discovery: Bool? = false,
        routing: RoutingMode? = .lanFirst,
        db: String? = nil,
        headless: Bool? = nil,
        max_history_entries: Int? = 500,
        mirror_to_relay_when_connected: Bool? = false,
        shutdown_event: String? = nil
    ) {
        self.device_id = device_id
        self.pipe = pipe
        self.relay = relay
        self.relay_token = relay_token
        self.relay_hmac_secret = relay_hmac_secret
        self.room = room
        self.secret = secret
        self.lan_port = lan_port
        self.lan_peers = lan_peers
        self.no_lan_discovery = no_lan_discovery
        self.routing = routing
        self.db = db
        self.headless = headless
        self.max_history_entries = max_history_entries
        self.mirror_to_relay_when_connected = mirror_to_relay_when_connected
        self.shutdown_event = shutdown_event
    }

    public static func recommendedDefaults(dbPath: String? = nil) -> DaemonFileConfig {
        DaemonFileConfig(
            device_id: defaultDeviceID(),
            pipe: nil,
            relay: nil,
            relay_token: nil,
            relay_hmac_secret: nil,
            room: nil,
            secret: nil,
            lan_port: 0,
            lan_peers: [],
            no_lan_discovery: false,
            routing: .lanFirst,
            db: dbPath ?? TactAppGroup.clipboardDBURL().path,
            headless: nil,
            max_history_entries: 500,
            mirror_to_relay_when_connected: false,
            shutdown_event: nil
        )
    }

    public static func defaultDeviceID() -> String {
        let host = ProcessInfo.processInfo.hostName
            .replacingOccurrences(of: ".local", with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
            .filter { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" }
        if !host.isEmpty {
            return "ios-\(host.prefix(24))"
        }
        return "ios-\(UUID().uuidString.prefix(8).lowercased())"
    }

    public var relayAuthView: (mode: RelayAuthMode, secret: String) {
        if let hmac = relay_hmac_secret?.trimmingCharacters(in: .whitespacesAndNewlines), !hmac.isEmpty {
            return (.hmacSha256, hmac)
        }
        if let token = relay_token?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            return (.bearerToken, token)
        }
        return (.none, "")
    }

    public mutating func setRelayAuth(mode: RelayAuthMode, value: String) {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        switch mode {
        case .none:
            relay_token = nil
            relay_hmac_secret = nil
        case .bearerToken:
            relay_hmac_secret = nil
            relay_token = trimmed.isEmpty ? nil : trimmed
        case .hmacSha256:
            relay_token = nil
            relay_hmac_secret = trimmed.isEmpty ? nil : trimmed
        }
    }

    public static func loadOrDefault(from url: URL, defaultDBPath: String? = nil) -> DaemonFileConfig {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(DaemonFileConfig.self, from: data) else {
            return recommendedDefaults(dbPath: defaultDBPath)
        }
        return parsed
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(self, to: url)
    }
}

/// Update & Host App preferences matching PC `app_settings.json`.
public struct AppSettings: Codable, Equatable, Sendable {
    public var auto_check_updates: Bool
    public var update_manifest_url: String?
    public var github_repo: String
    public var auto_start_sync: Bool

    public init(
        auto_check_updates: Bool = true,
        update_manifest_url: String? = nil,
        github_repo: String = TactAppGroup.defaultGitHubRepo,
        auto_start_sync: Bool = true
    ) {
        self.auto_check_updates = auto_check_updates
        self.update_manifest_url = update_manifest_url
        self.github_repo = github_repo.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? TactAppGroup.defaultGitHubRepo
            : github_repo
        self.auto_start_sync = auto_start_sync
    }

    public static func loadOrDefault(from url: URL) -> AppSettings {
        guard let data = try? Data(contentsOf: url),
              var parsed = try? JSONDecoder().decode(AppSettings.self, from: data) else {
            return AppSettings()
        }
        if parsed.github_repo.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            parsed.github_repo = TactAppGroup.defaultGitHubRepo
        }
        return parsed
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(self, to: url)
    }
}

/// Liquid Glass material style selectable for the Keyboard Extension and Host UI.
public enum KeyboardGlassStyle: String, Codable, CaseIterable, Sendable {
    case regular
    case clear

    public var label: String {
        switch self {
        case .regular: return "标准液态玻璃"
        case .clear: return "通透液态玻璃"
        }
    }
}

/// Swipe 3-in-1 & Liquid Glass keyboard preferences shared via App Group.
public struct GestureSettings: Codable, Equatable, Sendable {
    public var glideTypingEnabled: Bool
    public var cursorMoveEnabled: Bool
    public var cursorFullKeyboard: Bool
    public var swipeUpSymbolEnabled: Bool
    public var hapticFeedbackEnabled: Bool
    public var glassStyle: KeyboardGlassStyle

    public init(
        glideTypingEnabled: Bool = true,
        cursorMoveEnabled: Bool = true,
        cursorFullKeyboard: Bool = false,
        swipeUpSymbolEnabled: Bool = true,
        hapticFeedbackEnabled: Bool = true,
        glassStyle: KeyboardGlassStyle = .regular
    ) {
        self.glideTypingEnabled = glideTypingEnabled
        self.cursorMoveEnabled = cursorMoveEnabled
        self.cursorFullKeyboard = cursorFullKeyboard
        self.swipeUpSymbolEnabled = swipeUpSymbolEnabled
        self.hapticFeedbackEnabled = hapticFeedbackEnabled
        self.glassStyle = glassStyle
    }

    public static func loadOrDefault(from url: URL) -> GestureSettings {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(GestureSettings.self, from: data) else {
            return GestureSettings()
        }
        return parsed
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(self, to: url)
    }
}

/// Connection mode matching PC `SyncConnectionState`.
public enum SyncConnectionMode: String, Codable, Equatable, Sendable {
    case disconnected
    case lanDirect
    case relayConnected
    case lanAndRelay
}

/// Persisted sync status snapshot written by Host App and read by the offline Keyboard Extension.
public struct SyncStatusSnapshot: Codable, Equatable, Sendable {
    public var serviceRunning: Bool
    public var deviceId: String
    public var roomId: String
    public var mode: SyncConnectionMode
    public var lanPeerCount: Int
    public var connectedPeers: Int
    public var historyCount: Int
    public var lastSyncAtMs: UInt64?
    public var outboundPackets: UInt64
    public var inboundPackets: UInt64
    public var lanListenPort: UInt16?
    public var updatedAtMs: UInt64

    public init(
        serviceRunning: Bool = false,
        deviceId: String = "",
        roomId: String = "",
        mode: SyncConnectionMode = .disconnected,
        lanPeerCount: Int = 0,
        connectedPeers: Int = 0,
        historyCount: Int = 0,
        lastSyncAtMs: UInt64? = nil,
        outboundPackets: UInt64 = 0,
        inboundPackets: UInt64 = 0,
        lanListenPort: UInt16? = nil,
        updatedAtMs: UInt64 = 0
    ) {
        self.serviceRunning = serviceRunning
        self.deviceId = deviceId
        self.roomId = roomId
        self.mode = mode
        self.lanPeerCount = lanPeerCount
        self.connectedPeers = connectedPeers
        self.historyCount = historyCount
        self.lastSyncAtMs = lastSyncAtMs
        self.outboundPackets = outboundPackets
        self.inboundPackets = inboundPackets
        self.lanListenPort = lanListenPort
        self.updatedAtMs = updatedAtMs
    }

    /// Matches PC `ClipboardViewModel::status_badge()` strings.
    public var keyboardBadgeText: String {
        guard serviceRunning else { return "离线模式" }
        switch mode {
        case .disconnected:
            return "E2EE 待连"
        case .lanDirect:
            return "E2EE 局域网 · \(lanPeerCount)设备"
        case .relayConnected:
            return "E2EE 中继加密"
        case .lanAndRelay:
            return "E2EE 局域网+中继 · \(lanPeerCount)设备"
        }
    }

    /// Matches PC `Overview` card status label.
    public var overviewStatusText: String {
        guard serviceRunning else { return "未启动 · 离线输入法仍可独立使用" }
        switch mode {
        case .disconnected:
            return "运行中 · 仅本地加密缓存"
        case .lanDirect:
            return "运行中 · 局域网直连（\(lanPeerCount) 台设备）"
        case .relayConnected:
            return "运行中 · 中继服务器已连接（E2EE）"
        case .lanAndRelay:
            return "运行中 · 局域网（\(lanPeerCount) 台）+ 中继在线"
        }
    }

    public static func loadOrDefault(from url: URL) -> SyncStatusSnapshot {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(SyncStatusSnapshot.self, from: data) else {
            return SyncStatusSnapshot()
        }
        return parsed
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(self, to: url)
    }
}

/// Decrypted clipboard history item displayed in both Host App and Keyboard Extension.
public struct ClipboardHistoryItem: Identifiable, Codable, Equatable, Sendable {
    public let id: String
    public let text: String
    public let contentHash: String
    public let sourceDeviceId: String
    public let createdAtMs: UInt64
    public let isLocal: Bool

    public init(
        id: String,
        text: String,
        contentHash: String,
        sourceDeviceId: String,
        createdAtMs: UInt64,
        isLocal: Bool
    ) {
        self.id = id
        self.text = text
        self.contentHash = contentHash
        self.sourceDeviceId = sourceDeviceId
        self.createdAtMs = createdAtMs
        self.isLocal = isLocal
    }

    public var singleLinePreview: String {
        let collapsed = text
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\t", with: " ")
            .split(whereSeparator: { $0.isWhitespace })
            .joined(separator: " ")
        if collapsed.count > 48 {
            return String(collapsed.prefix(48)) + "…"
        }
        return collapsed
    }

    public var sourceLabel: String {
        if isLocal { return "本机" }
        let trimmed = sourceDeviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return "远端" }
        return trimmed.count > 16 ? String(trimmed.prefix(16)) + "…" : trimmed
    }
}

/// Encrypted App Group outbox entry written by Keyboard Extension and drained by Host App.
public struct OutboxClipboardRequest: Codable, Equatable, Sendable {
    public let id: String
    public let text: String
    public let createdAtMs: UInt64

    public init(id: String = UUID().uuidString, text: String, createdAtMs: UInt64 = UInt64(Date().timeIntervalSince1970 * 1000)) {
        self.id = id
        self.text = text
        self.createdAtMs = createdAtMs
    }
}

public enum AtomicJSONStorage {
    public static func write<T: Encodable>(_ value: T, to url: URL) throws {
        let fm = FileManager.default
        let dir = url.deletingLastPathComponent()
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(value)

        let tmp = url.appendingPathExtension("tmp")
        try data.write(to: tmp, options: [.atomic])
        if fm.fileExists(atPath: url.path) {
            _ = try? fm.replaceItemAt(url, withItemAt: tmp)
        } else {
            try fm.moveItem(at: tmp, to: url)
        }
    }
}
