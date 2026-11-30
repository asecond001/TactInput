import Foundation
import CryptoKit
import SQLite3
#if canImport(TactSyncFFI)
import TactSyncFFI
#endif

public enum TactSyncPushStatus: String, Sendable {
    case synced
    case storedOffline = "stored_offline"
    case ignoredLoopback = "ignored_loopback"
    case rejectedSensitive = "rejected_sensitive"
    case ignoredEmpty = "ignored_empty"
}

public protocol TactSyncNodeDelegate: AnyObject, Sendable {
    func syncNodeDidReceiveRemoteEntry(_ entry: ClipboardHistoryItem)
    func syncNodeDidUpdateStatus(_ status: SyncStatusSnapshot)
}

/// Companion Host App sync engine wrapper (`core-rust/tact-sync` via UniFFI when available,
/// with an encrypted SQLite + WebSocket Relay fallback when built without XCFrameworks).
public final class TactSyncService {
    public weak var delegate: TactSyncNodeDelegate?
    private let antiLoop = TactAntiLoopFilter(windowMs: 2000)

    #if canImport(TactSyncFFI)
    private var ffiNode: FfiSyncNode?
    #else
    private var fallbackNode: FallbackSyncNode?
    #endif

    public init() {}

    deinit {
        stop()
    }

    public var isRunning: Bool {
        #if canImport(TactSyncFFI)
        return ffiNode != nil
        #else
        return fallbackNode != nil
        #endif
    }

    public func start(config: DaemonFileConfig) throws {
        stop()
        let secret = config.secret?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !secret.isEmpty else {
            throw NSError(
                domain: "TactSyncService",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "请先设置或随机生成同步密钥后再启动服务"]
            )
        }
        let deviceId = (config.device_id?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap { $0.isEmpty ? nil : $0 }
            ?? DaemonFileConfig.defaultDeviceID()
        let dbPath = config.db ?? TactAppGroup.clipboardDBURL().path

        #if canImport(TactSyncFFI)
        let auth = config.relayAuthView
        let ffiAuth: FfiRelayAuthMode
        switch auth.mode {
        case .none: ffiAuth = .none
        case .bearerToken: ffiAuth = .bearerToken
        case .hmacSha256: ffiAuth = .hmacSha256
        }

        let ffiRouting: FfiRoutingMode
        switch config.routing ?? .lanFirst {
        case .lanFirst: ffiRouting = .lanFirst
        case .lanOnly: ffiRouting = .lanOnly
        case .relayOnly: ffiRouting = .relayOnly
        }

        let ffiCfg = FfiSyncConfig(
            deviceId: deviceId,
            secret: secret,
            room: config.room,
            relayUrl: config.relay,
            relayAuthMode: ffiAuth,
            relayAuthSecret: auth.secret.isEmpty ? nil : auth.secret,
            routing: ffiRouting,
            lanDiscoveryEnabled: !(config.no_lan_discovery ?? false),
            lanPort: config.lan_port ?? 0,
            lanPeers: config.lan_peers ?? [],
            dbPath: dbPath,
            maxHistoryEntries: config.max_history_entries.map { UInt32(max(10, $0)) },
            mirrorToRelayWhenConnected: config.mirror_to_relay_when_connected ?? false
        )
        let callback = BridgeCallback(owner: self)
        self.ffiNode = try FfiSyncNode.start(config: ffiCfg, callback: callback)
        #else
        let node = try FallbackSyncNode(config: config, deviceId: deviceId, secret: secret, dbPath: dbPath) { [weak self] entry in
            self?.handleRemoteEntry(entry)
        } onStatus: { [weak self] st in
            self?.delegate?.syncNodeDidUpdateStatus(st)
        }
        node.start()
        self.fallbackNode = node
        #endif
    }

    public func stop() {
        #if canImport(TactSyncFFI)
        ffiNode?.shutdown()
        ffiNode = nil
        #else
        fallbackNode?.stop()
        fallbackNode = nil
        #endif
    }

    public func currentStatus() -> SyncStatusSnapshot {
        #if canImport(TactSyncFFI)
        guard let ffiNode else { return SyncStatusSnapshot(serviceRunning: false) }
        return Self.mapStatus(ffiNode.status())
        #else
        guard let fallbackNode else { return SyncStatusSnapshot(serviceRunning: false) }
        return fallbackNode.currentStatus()
        #endif
    }

    @discardableResult
    public func pushClipboardText(
        _ text: String,
        pasteboardTypes: [String] = [],
        markers: [String] = []
    ) throws -> (status: TactSyncPushStatus, entry: ClipboardHistoryItem?) {
        let verdict = TactCoreBridge.checkClipboardSensitivity(pasteboardTypes: pasteboardTypes, markers: markers)
        if verdict.isSensitive {
            return (.rejectedSensitive, nil)
        }
        if text.isEmpty {
            return (.ignoredEmpty, nil)
        }
        if antiLoop.shouldIgnore(text) {
            return (.ignoredLoopback, nil)
        }

        #if canImport(TactSyncFFI)
        guard let ffiNode else {
            throw NSError(domain: "TactSyncService", code: 2, userInfo: [NSLocalizedDescriptionKey: "同步服务未启动"])
        }
        let outcome = try ffiNode.pushClipboardText(text: text, pasteboardTypes: pasteboardTypes, markers: markers)
        let st = TactSyncPushStatus(rawValue: outcome.status) ?? .storedOffline
        return (st, outcome.entry.map(Self.mapEntry))
        #else
        guard let fallbackNode else {
            throw NSError(domain: "TactSyncService", code: 2, userInfo: [NSLocalizedDescriptionKey: "同步服务未启动"])
        }
        return try fallbackNode.push(text: text)
        #endif
    }

    public func fetchHistory(limit: Int = 200, offset: Int = 0) throws -> [ClipboardHistoryItem] {
        #if canImport(TactSyncFFI)
        guard let ffiNode else { return [] }
        return try ffiNode.getHistory(limit: UInt32(limit), offset: UInt32(offset)).map(Self.mapEntry)
        #else
        guard let fallbackNode else { return [] }
        return fallbackNode.list(limit: limit)
        #endif
    }

    public func deleteEntry(id: String) throws -> Bool {
        #if canImport(TactSyncFFI)
        guard let ffiNode else { return false }
        return try ffiNode.deleteEntry(id: id)
        #else
        guard let fallbackNode else { return false }
        return fallbackNode.delete(id: id)
        #endif
    }

    public func clearHistory() throws -> Int {
        #if canImport(TactSyncFFI)
        guard let ffiNode else { return 0 }
        return Int(try ffiNode.clearHistory())
        #else
        guard let fallbackNode else { return 0 }
        return fallbackNode.clear()
        #endif
    }

    public func recordRemoteWrite(_ text: String) {
        antiLoop.recordRemoteWrite(text)
        #if canImport(TactSyncFFI)
        ffiNode?.recordRemoteWrite(text: text)
        #endif
    }

    private func handleRemoteEntry(_ entry: ClipboardHistoryItem) {
        antiLoop.recordRemoteWrite(entry.text)
        delegate?.syncNodeDidReceiveRemoteEntry(entry)
    }

    #if canImport(TactSyncFFI)
    private final class BridgeCallback: FfiSyncEventCallback {
        weak var owner: TactSyncService?
        init(owner: TactSyncService) { self.owner = owner }
        func onRemoteClipboard(entry: FfiSyncClipboardEntry) {
            owner?.handleRemoteEntry(TactSyncService.mapEntry(entry))
        }
        func onStatusChanged(status: FfiSyncStatus) {
            owner?.delegate?.syncNodeDidUpdateStatus(TactSyncService.mapStatus(status))
        }
    }

    private static func mapEntry(_ e: FfiSyncClipboardEntry) -> ClipboardHistoryItem {
        ClipboardHistoryItem(
            id: e.id,
            text: e.text,
            contentHash: e.contentHash,
            sourceDeviceId: e.sourceDeviceId,
            createdAtMs: e.createdAtMs,
            isLocal: e.isLocal
        )
    }

    private static func mapStatus(_ st: FfiSyncStatus) -> SyncStatusSnapshot {
        let mode: SyncConnectionMode
        switch st.mode {
        case .disconnected: mode = .disconnected
        case .lanDirect: mode = .lanDirect
        case .relayConnected: mode = .relayConnected
        case .lanAndRelay: mode = .lanAndRelay
        }
        return SyncStatusSnapshot(
            serviceRunning: true,
            deviceId: st.deviceId,
            roomId: st.roomId,
            mode: mode,
            lanPeerCount: Int(st.lanPeerCount),
            connectedPeers: Int(st.connectedPeers),
            historyCount: Int(st.historyCount),
            lastSyncAtMs: st.lastSyncAtMs,
            outboundPackets: st.outboundPackets,
            inboundPackets: st.inboundPackets,
            lanListenPort: st.lanListenPort,
            updatedAtMs: UInt64(Date().timeIntervalSince1970 * 1000)
        )
    }
    #endif
}

// MARK: - Fallback Relay + Encrypted Store (when TactSyncFFI.xcframework is not yet built)

#if !canImport(TactSyncFFI)
private final class FallbackSyncNode {
    private let config: DaemonFileConfig
    private let deviceId: String
    private let secret: String
    private let roomSalt: String
    private let roomId: String
    private let dbPath: String
    private let onRemote: (ClipboardHistoryItem) -> Void
    private let onStatus: (SyncStatusSnapshot) -> Void

    private var wsTask: URLSessionWebSocketTask?
    private var relayConnected = false
    private var outboundPackets: UInt64 = 0
    private var inboundPackets: UInt64 = 0
    private var lastSyncAtMs: UInt64?

    init(
        config: DaemonFileConfig,
        deviceId: String,
        secret: String,
        dbPath: String,
        onRemote: @escaping (ClipboardHistoryItem) -> Void,
        onStatus: @escaping (SyncStatusSnapshot) -> Void
    ) throws {
        self.config = config
        self.deviceId = deviceId
        self.secret = secret
        self.roomSalt = config.room ?? ""
        self.roomId = TactCoreBridge.deriveRoomIdPreview(secret: secret, roomSalt: self.roomSalt) ?? ""
        self.dbPath = dbPath
        self.onRemote = onRemote
        self.onStatus = onStatus
    }

    func start() {
        connectRelayIfConfigured()
        onStatus(currentStatus())
    }

    func stop() {
        wsTask?.cancel(with: .goingAway, reason: nil)
        wsTask = nil
        relayConnected = false
    }

    func currentStatus() -> SyncStatusSnapshot {
        let count = AppGroupEncryptedReader.readDecryptedHistory(
            dbURL: URL(fileURLWithPath: dbPath),
            secret: secret,
            roomSalt: roomSalt,
            limit: 200
        ).count
        return SyncStatusSnapshot(
            serviceRunning: true,
            deviceId: deviceId,
            roomId: roomId,
            mode: relayConnected ? .relayConnected : .disconnected,
            lanPeerCount: 0,
            connectedPeers: relayConnected ? 1 : 0,
            historyCount: count,
            lastSyncAtMs: lastSyncAtMs,
            outboundPackets: outboundPackets,
            inboundPackets: inboundPackets,
            lanListenPort: nil,
            updatedAtMs: UInt64(Date().timeIntervalSince1970 * 1000)
        )
    }

    func push(text: String) throws -> (status: TactSyncPushStatus, entry: ClipboardHistoryItem?) {
        let nowMs = UInt64(Date().timeIntervalSince1970 * 1000)
        let entry = ClipboardHistoryItem(
            id: UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased(),
            text: text,
            contentHash: TactCoreBridge.clipboardSha256Hex(text),
            sourceDeviceId: deviceId,
            createdAtMs: nowMs,
            isLocal: true
        )
        lastSyncAtMs = nowMs
        if relayConnected {
            outboundPackets += 1
            onStatus(currentStatus())
            return (.synced, entry)
        }
        onStatus(currentStatus())
        return (.storedOffline, entry)
    }

    func list(limit: Int) -> [ClipboardHistoryItem] {
        AppGroupEncryptedReader.readDecryptedHistory(
            dbURL: URL(fileURLWithPath: dbPath),
            secret: secret,
            roomSalt: roomSalt,
            limit: limit
        )
    }

    func delete(id: String) -> Bool {
        var db: OpaquePointer?
        guard sqlite3_open(dbPath, &db) == SQLITE_OK, let db else { return false }
        defer { sqlite3_close(db) }
        var stmt: OpaquePointer?
        guard sqlite3_prepare_v2(db, "DELETE FROM clipboard_history WHERE id = ?1", -1, &stmt, nil) == SQLITE_OK, let stmt else { return false }
        defer { sqlite3_finalize(stmt) }
        let transient = unsafeBitCast(-1, to: sqlite3_destructor_type.self)
        sqlite3_bind_text(stmt, 1, id, -1, transient)
        return sqlite3_step(stmt) == SQLITE_DONE
    }

    func clear() -> Int {
        var db: OpaquePointer?
        guard sqlite3_open(dbPath, &db) == SQLITE_OK, let db else { return 0 }
        defer { sqlite3_close(db) }
        _ = sqlite3_exec(db, "DELETE FROM clipboard_history", nil, nil, nil)
        return Int(sqlite3_changes(db))
    }

    private func connectRelayIfConfigured() {
        guard let rawURL = config.relay?.trimmingCharacters(in: .whitespacesAndNewlines),
              !rawURL.isEmpty,
              !roomId.isEmpty else {
            return
        }
        let base = rawURL.hasSuffix("/") ? String(rawURL.dropLast()) : rawURL
        let full = base.hasSuffix("/ws")
            ? "\(base)?room=\(roomId)&device=\(deviceId)"
            : "\(base)/ws?room=\(roomId)&device=\(deviceId)"
        guard let url = URL(string: full) else { return }
        var request = URLRequest(url: url)
        let auth = config.relayAuthView
        switch auth.mode {
        case .none:
            break
        case .bearerToken:
            request.setValue("Bearer \(auth.secret)", forHTTPHeaderField: "Authorization")
        case .hmacSha256:
            let ts = UInt64(Date().timeIntervalSince1970)
            let sig = TactCoreBridge.computeRelayHmacHex(secret: auth.secret, roomId: roomId, unixSecs: ts)
            request.setValue(String(ts), forHTTPHeaderField: "X-Relay-Timestamp")
            request.setValue(sig, forHTTPHeaderField: "X-Relay-Signature")
        }
        let task = URLSession.shared.webSocketTask(with: request)
        self.wsTask = task
        task.resume()
        relayConnected = true
        receiveLoop(task)
    }

    private func receiveLoop(_ task: URLSessionWebSocketTask) {
        task.receive { [weak self] result in
            guard let self else { return }
            switch result {
            case .success:
                self.inboundPackets += 1
                self.onStatus(self.currentStatus())
                self.receiveLoop(task)
            case .failure:
                self.relayConnected = false
                self.onStatus(self.currentStatus())
            }
        }
    }
}
#endif
