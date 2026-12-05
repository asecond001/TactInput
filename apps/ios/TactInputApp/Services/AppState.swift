import Foundation
import UIKit

@MainActor
public final class AppState: ObservableObject, TactSyncNodeDelegate {
    @Published public var daemonConfig: DaemonFileConfig
    @Published public var appSettings: AppSettings
    @Published public var gestureSettings: GestureSettings
    @Published public var imeConfig: ImeV2Config
    @Published public var syncStatus: SyncStatusSnapshot
    @Published public var historyItems: [ClipboardHistoryItem] = []
    @Published public var historySearchQuery: String = ""
    @Published public var keyboardInstalled: Bool = false
    @Published public var mmapDictReady: Bool = false
    @Published public var mmapDictEntriesCount: UInt32 = 0
    @Published public var statusMessage: String = "就绪"
    @Published public var selectedTab: Int = 0

    // Update tab state
    @Published public var isCheckingUpdate: Bool = false
    @Published public var updateStatusText: String = "点击「检查更新」获取最新官方版本"
    @Published public var updateShaText: String = "SHA-256 校验：待检查"
    @Published public var updateNotesText: String = ""
    @Published public var availableManifest: ReleaseManifest?

    // Built-in & subscribed dictionary packs state
    @Published public var installedDictPacks: [EffectivePackEntryModel] = []
    @Published public var isSyncingDicts: Bool = false
    @Published public var dictSyncStatusText: String = "已内置游戏、科技数码、AI 与大模型词库"

    // One-click Cloudflare Workers relay provision state
    @Published public var isProvisioningRelay: Bool = false
    @Published public var relayProvisionStepText: String = ""

    public let syncService = TactSyncService()
    private let darwinBridge = DarwinNotificationBridge()
    private var lastPersistedGestureSettings: GestureSettings
    private var lastPersistedImeConfig: ImeV2Config
    private var lastSelfPostedSettingsAt: Date = .distantPast
    public private(set) var suppressedHapticPreviewStrength: KeyboardHapticStrength?

    public init() {
        let loadedDaemon = DaemonFileConfig.loadOrDefault(from: TactAppGroup.configURL())
        let loadedApp = AppSettings.loadOrDefault(from: TactAppGroup.appSettingsURL())
        let loadedGesture = GestureSettings.loadOrDefault(from: TactAppGroup.gestureSettingsURL())
        let loadedIme = ImeV2Config.loadOrDefault(from: TactAppGroup.imeConfigURL())
        let loadedStatus = SyncStatusSnapshot.loadOrDefault(from: TactAppGroup.syncStatusURL())
        self.daemonConfig = loadedDaemon
        self.appSettings = loadedApp
        self.gestureSettings = loadedGesture
        self.imeConfig = loadedIme
        self.syncStatus = loadedStatus
        self.lastPersistedGestureSettings = loadedGesture
        self.lastPersistedImeConfig = loadedIme

        syncService.delegate = self
        prepareOfflineBinaryDict()
        refreshInstalledDictPacks()
        refreshKeyboardStatus()
        observeKeyboardNotifications()

        if appSettings.auto_start_sync,
           let secret = daemonConfig.secret?.trimmingCharacters(in: .whitespacesAndNewlines),
           !secret.isEmpty {
            startSyncService()
        } else {
            reloadHistoryFromDisk()
        }

        let nowSecs = UInt64(Date().timeIntervalSince1970)
        if DictPackManagerService.shouldRunAutoSync(settings: appSettings, nowUnixSecs: nowSecs, force: false) {
            Task { [weak self] in
                await self?.syncDictPacks(force: false)
            }
        }
    }

    public var filteredHistory: [ClipboardHistoryItem] {
        let q = historySearchQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !q.isEmpty else { return historyItems }
        return historyItems.filter {
            $0.text.lowercased().contains(q) || $0.sourceDeviceId.lowercased().contains(q)
        }
    }

    public var derivedRoomIdPreview: String? {
        guard let secret = daemonConfig.secret else { return nil }
        return TactCoreBridge.deriveRoomIdPreview(secret: secret, roomSalt: daemonConfig.room ?? "")
    }

    // MARK: - Keyboard & Offline RIME Dict

    public func refreshKeyboardStatus() {
        let active = UITextInputMode.activeInputModes
        keyboardInstalled = active.contains { mode in
            let desc = String(describing: mode).lowercased()
            return desc.contains("tactinput")
        }
    }

    public func openSystemKeyboardSettings() {
        guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
        UIApplication.shared.open(url)
    }

    public func handleDeepLink(_ url: URL) {
        guard url.scheme?.lowercased() == "tactinput" else { return }
        switch url.host?.lowercased() {
        case "settings":
            selectedTab = 3
        case "history":
            selectedTab = 1
        case "sync":
            selectedTab = 2
        case "pair":
            selectedTab = 2
            _ = importPairingPayload(url.absoluteString)
        default:
            break
        }
    }

    private func prepareOfflineBinaryDict() {
        _ = TactAppGroup.dictPacksDirectory()
        let dictURL = TactAppGroup.binaryDictURL()
        if FileManager.default.fileExists(atPath: dictURL.path) {
            mmapDictReady = true
            return
        }
        if let count = try? TactCoreBridge.compileBuiltinBinaryDict(to: dictURL.path) {
            mmapDictReady = true
            mmapDictEntriesCount = count
        }
    }

    // MARK: - Sync Service Lifecycle

    public func startSyncService() {
        do {
            try daemonConfig.save(to: TactAppGroup.configURL())
            try syncService.start(config: daemonConfig)
            let snap = syncService.currentStatus()
            syncStatus = snap
            try? snap.save(to: TactAppGroup.syncStatusURL())
            DarwinNotificationBridge.post(TactDarwinNotification.statusUpdated)
            drainKeyboardOutbox()
            reloadHistoryFromDisk()
            statusMessage = "后台端到端加密同步服务已启动"
        } catch {
            statusMessage = "启动同步服务失败：\(error.localizedDescription)"
        }
    }

    public func stopSyncService() {
        syncService.stop()
        syncStatus.serviceRunning = false
        syncStatus.mode = .disconnected
        syncStatus.connectedPeers = 0
        syncStatus.lanPeerCount = 0
        try? syncStatus.save(to: TactAppGroup.syncStatusURL())
        DarwinNotificationBridge.post(TactDarwinNotification.statusUpdated)
        statusMessage = "同步服务已停止，离线键盘仍可独立使用"
    }

    public func toggleSyncService() {
        if syncService.isRunning {
            stopSyncService()
        } else {
            startSyncService()
        }
    }

    public func saveSyncConfiguration(restartIfRunning: Bool = true) {
        do {
            try daemonConfig.save(to: TactAppGroup.configURL())
            if restartIfRunning && syncService.isRunning {
                startSyncService()
                statusMessage = "配置已保存并自动重启同步服务"
            } else {
                statusMessage = "同步配置已保存"
            }
        } catch {
            statusMessage = "保存配置失败：\(error.localizedDescription)"
        }
    }

    public func generateAndApplyRandomSecret() {
        daemonConfig.secret = TactCoreBridge.generateRoomSecret()
        statusMessage = "已生成 256 位随机同步密钥，请点击「保存并应用」"
    }

    public func oneClickEnableSync() {
        let existing = daemonConfig.secret?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if existing.isEmpty {
            daemonConfig.secret = TactCoreBridge.generateRoomSecret()
        }
        daemonConfig.no_lan_discovery = false
        if daemonConfig.routing == nil {
            daemonConfig.routing = .lanFirst
        }
        saveSyncConfiguration(restartIfRunning: false)
        startSyncService()
    }

    public func currentPairingURI() -> String {
        guard let secret = daemonConfig.secret?.trimmingCharacters(in: .whitespacesAndNewlines),
              !secret.isEmpty else {
            return ""
        }
        let bundle = TactSyncPairingBundle(
            version: 1,
            secret: secret,
            room: daemonConfig.room,
            relayUrl: daemonConfig.relay,
            relayToken: daemonConfig.relay_token,
            routing: daemonConfig.routing?.rawValue
        )
        return (try? TactCoreBridge.encodePairingURI(bundle)) ?? secret
    }

    @discardableResult
    public func importPairingPayload(_ raw: String) -> Bool {
        do {
            let bundle = try TactCoreBridge.decodePairingURI(raw)
            daemonConfig.secret = bundle.secret
            if let room = bundle.room?.trimmingCharacters(in: .whitespacesAndNewlines), !room.isEmpty {
                daemonConfig.room = room
            }
            if let relay = bundle.relayUrl?.trimmingCharacters(in: .whitespacesAndNewlines), !relay.isEmpty {
                daemonConfig.relay = relay
                daemonConfig.mirror_to_relay_when_connected = true
            }
            if let token = bundle.relayToken?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
                daemonConfig.setRelayAuth(mode: .bearerToken, value: token)
            }
            if let routing = bundle.routing.flatMap(RoutingMode.init(rawValue:)) {
                daemonConfig.routing = routing
            } else if daemonConfig.routing == nil {
                daemonConfig.routing = .lanFirst
            }
            daemonConfig.no_lan_discovery = false
            try daemonConfig.save(to: TactAppGroup.configURL())
            startSyncService()
            statusMessage = "已导入配对配置并启动同步"
            return true
        } catch {
            statusMessage = "导入配对失败：\(error.localizedDescription)"
            return false
        }
    }

    public func connectExistingRelay(rawURL: String, token: String) {
        do {
            let wsURL = try CloudflareRelayProvisioner.toRelayWebSocketURL(rawURL)
            daemonConfig.relay = wsURL
            let trimmedToken = token.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedToken.isEmpty {
                daemonConfig.setRelayAuth(mode: .bearerToken, value: trimmedToken)
            }
            let secret = daemonConfig.secret?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            if secret.isEmpty {
                daemonConfig.secret = TactCoreBridge.generateRoomSecret()
            }
            daemonConfig.no_lan_discovery = false
            if daemonConfig.routing == nil {
                daemonConfig.routing = .lanFirst
            }
            daemonConfig.mirror_to_relay_when_connected = true
            try daemonConfig.save(to: TactAppGroup.configURL())
            startSyncService()
            statusMessage = "已连接云端中继：\(wsURL)"
        } catch {
            statusMessage = "连接中继失败：\(error.localizedDescription)"
        }
    }

    public func provisionCloudflareRelay(apiToken: String, workerName: String, accountId: String) async {
        guard !isProvisioningRelay else { return }
        isProvisioningRelay = true
        relayProvisionStepText = CloudflareRelayProvisioner.ProvisionStep.preparing.statusLabel
        defer { isProvisioningRelay = false }

        do {
            let artifacts = try await CloudflareRelayProvisioner.provision(
                cfApiToken: apiToken,
                workerName: workerName,
                cfAccountId: accountId,
                existingRelayToken: daemonConfig.relay_token,
                existingRoomSecret: daemonConfig.secret
            ) { [weak self] step in
                self?.relayProvisionStepText = step.statusLabel
            }
            daemonConfig.secret = artifacts.roomSecret
            daemonConfig.relay = artifacts.wsURL
            daemonConfig.setRelayAuth(mode: .bearerToken, value: artifacts.relayToken)
            daemonConfig.no_lan_discovery = false
            if daemonConfig.routing == nil {
                daemonConfig.routing = .lanFirst
            }
            daemonConfig.mirror_to_relay_when_connected = true
            try daemonConfig.save(to: TactAppGroup.configURL())
            startSyncService()
            let healthNote = artifacts.healthOK ? "健康检查正常" : "Worker 刚发布，请稍候重试连通性"
            relayProvisionStepText = "部署完成（\(artifacts.wsURL)）"
            statusMessage = "云端中继已部署并启用（\(healthNote)）"
        } catch {
            relayProvisionStepText = ""
            statusMessage = "Cloudflare 部署失败：\(error.localizedDescription)"
        }
    }

    public func saveGestureSettings() {
        let current = gestureSettings
        guard current != lastPersistedGestureSettings else { return }
        do {
            try current.save(to: TactAppGroup.gestureSettingsURL())
            lastPersistedGestureSettings = current
            lastSelfPostedSettingsAt = Date()
            DarwinNotificationBridge.post(TactDarwinNotification.settingsUpdated)
            statusMessage = "手势与液态玻璃外观设置已实时同步至键盘"
        } catch {
            statusMessage = "保存键盘设置失败：\(error.localizedDescription)"
        }
    }

    public func consumeSuppressedHapticPreview(for strength: KeyboardHapticStrength) -> Bool {
        if suppressedHapticPreviewStrength == strength {
            suppressedHapticPreviewStrength = nil
            return true
        }
        suppressedHapticPreviewStrength = nil
        return false
    }

    public func saveImeConfig() {
        let normalized = imeConfig.normalized()
        guard normalized != lastPersistedImeConfig else { return }
        do {
            imeConfig = normalized
            try normalized.save(to: TactAppGroup.imeConfigURL())
            lastPersistedImeConfig = normalized
            lastSelfPostedSettingsAt = Date()
            DarwinNotificationBridge.post(TactDarwinNotification.settingsUpdated)
            statusMessage = "拼音 V2 引擎设置已实时同步至键盘"
        } catch {
            statusMessage = "保存拼音设置失败：\(error.localizedDescription)"
        }
    }

    public func reloadSharedSettingsFromDisk() {
        let diskGesture = GestureSettings.loadOrDefault(from: TactAppGroup.gestureSettingsURL())
        if diskGesture != lastPersistedGestureSettings {
            lastPersistedGestureSettings = diskGesture
            if diskGesture != gestureSettings {
                if diskGesture.hapticStrength != gestureSettings.hapticStrength {
                    suppressedHapticPreviewStrength = diskGesture.hapticStrength
                }
                gestureSettings = diskGesture
            }
        }
        let diskIme = ImeV2Config.loadOrDefault(from: TactAppGroup.imeConfigURL())
        if diskIme != lastPersistedImeConfig {
            lastPersistedImeConfig = diskIme
            if diskIme != imeConfig {
                imeConfig = diskIme
            }
        }
    }

    public func applySouthernFuzzyPreset() {
        imeConfig.fuzzy = .southernPreset
        saveImeConfig()
    }

    public func saveAppSettings() {
        do {
            try appSettings.save(to: TactAppGroup.appSettingsURL())
            statusMessage = "应用设置已保存"
        } catch {
            statusMessage = "保存应用设置失败：\(error.localizedDescription)"
        }
    }

    // MARK: - Clipboard Sync & History

    public func pushSystemPasteboardNow() {
        let pb = UIPasteboard.general
        let types = pb.items.flatMap { Array($0.keys) }
        let sensitivity = TactCoreBridge.checkClipboardSensitivity(pasteboardTypes: types)
        if sensitivity.isSensitive {
            statusMessage = "检测到密码管理器敏感标记，已拒绝读取与同步"
            return
        }
        guard let text = pb.string, !text.isEmpty else {
            statusMessage = "当前系统剪贴板为空"
            return
        }
        pushManualText(text, pasteboardTypes: types)
    }

    public func pushManualText(_ text: String, pasteboardTypes: [String] = []) {
        guard syncService.isRunning else {
            statusMessage = "请先启动同步服务（需先配置同步密钥）"
            return
        }
        do {
            let res = try syncService.pushClipboardText(text, pasteboardTypes: pasteboardTypes)
            switch res.status {
            case .synced:
                statusMessage = "已端到端加密并同步至已连接设备"
            case .storedOffline:
                statusMessage = "已加密写入本地历史（当前无在线设备，联网后可查看）"
            case .ignoredLoopback:
                statusMessage = "命中 2 秒防回环保护，已跳过重复推送"
            case .rejectedSensitive:
                statusMessage = "检测到敏感内容，已拦截"
            case .ignoredEmpty:
                statusMessage = "空内容已忽略"
            }
            reloadHistoryFromDisk()
        } catch {
            statusMessage = "推送失败：\(error.localizedDescription)"
        }
    }

    public func copyEntryToSystemPasteboard(_ entry: ClipboardHistoryItem) {
        syncService.recordRemoteWrite(entry.text)
        UIPasteboard.general.string = entry.text
        statusMessage = "已复制到系统剪贴板（已记录 2 秒防回环）"
    }

    public func deleteHistoryEntry(_ entry: ClipboardHistoryItem) {
        do {
            _ = try syncService.deleteEntry(id: entry.id)
            reloadHistoryFromDisk()
            statusMessage = "已删除该条剪贴板记录"
        } catch {
            statusMessage = "删除失败：\(error.localizedDescription)"
        }
    }

    public func clearAllHistory() {
        do {
            let removed = try syncService.clearHistory()
            reloadHistoryFromDisk()
            statusMessage = "已清空全部本地加密剪贴板历史（\(removed) 条）"
        } catch {
            statusMessage = "清空失败：\(error.localizedDescription)"
        }
    }

    public func reloadHistoryFromDisk() {
        if syncService.isRunning, let list = try? syncService.fetchHistory(limit: 200, offset: 0) {
            historyItems = list
            return
        }
        guard let secret = daemonConfig.secret?.trimmingCharacters(in: .whitespacesAndNewlines),
              !secret.isEmpty else {
            historyItems = []
            return
        }
        historyItems = AppGroupEncryptedReader.readDecryptedHistory(
            dbURL: TactAppGroup.clipboardDBURL(),
            secret: secret,
            roomSalt: daemonConfig.room ?? "",
            limit: 200
        )
    }

    public func drainKeyboardOutbox() {
        guard syncService.isRunning,
              let secret = daemonConfig.secret?.trimmingCharacters(in: .whitespacesAndNewlines),
              !secret.isEmpty else {
            return
        }
        let pending = AppGroupEncryptedReader.drainOutbox(
            outboxURL: TactAppGroup.outboxURL(),
            secret: secret,
            roomSalt: daemonConfig.room ?? "",
            removeFile: true
        )
        guard !pending.isEmpty else { return }
        for req in pending {
            _ = try? syncService.pushClipboardText(req.text)
        }
        reloadHistoryFromDisk()
        DarwinNotificationBridge.post(TactDarwinNotification.clipboardUpdated)
    }

    private func observeKeyboardNotifications() {
        darwinBridge.observe(TactDarwinNotification.outboxUpdated) { [weak self] in
            Task { @MainActor in
                self?.drainKeyboardOutbox()
            }
        }
        darwinBridge.observe(TactDarwinNotification.settingsUpdated) { [weak self] in
            Task { @MainActor in
                guard let self else { return }
                guard Date().timeIntervalSince(self.lastSelfPostedSettingsAt) >= 0.35 else { return }
                self.reloadSharedSettingsFromDisk()
            }
        }
    }

    // MARK: - Dictionary Packs

    public func refreshInstalledDictPacks() {
        installedDictPacks = DictPackManagerService.listEffectivePacks()
    }

    public func toggleDictPack(id: String, enabled: Bool) {
        do {
            try DictPackManagerService.setPackEnabled(packId: id, enabled: enabled)
            refreshInstalledDictPacks()
            statusMessage = enabled ? "已启用词库 \(id)" : "已停用词库 \(id)"
        } catch {
            statusMessage = "切换词库失败：\(error.localizedDescription)"
        }
    }

    public func resetDictPackToBuiltin(id: String) {
        do {
            try DictPackManagerService.resetPackToBuiltin(packId: id)
            refreshInstalledDictPacks()
            statusMessage = "已恢复随程序内置版本"
        } catch {
            statusMessage = "恢复内置词库失败：\(error.localizedDescription)"
        }
    }

    public func syncDictPacks(force: Bool) async {
        let nowSecs = UInt64(Date().timeIntervalSince1970)
        guard DictPackManagerService.shouldRunAutoSync(settings: appSettings, nowUnixSecs: nowSecs, force: force) else {
            return
        }
        isSyncingDicts = true
        dictSyncStatusText = "正在检查词库更新..."
        defer { isSyncingDicts = false }

        let url = DictPackManagerService.resolveManifestURL(settings: appSettings)
        do {
            let report = try await DictPackManagerService.syncPacks(manifestURL: url)
            appSettings.last_dict_sync_unix_secs = nowSecs
            try? appSettings.save(to: TactAppGroup.appSettingsURL())
            refreshInstalledDictPacks()
            if report.updatedNames.isEmpty {
                dictSyncStatusText = "词库已是最新（共检查 \(report.checkedCount) 个）"
            } else {
                dictSyncStatusText = "已更新 \(report.updatedNames.joined(separator: "、"))"
                statusMessage = dictSyncStatusText
            }
        } catch {
            if force {
                dictSyncStatusText = "词库检查失败：\(error.localizedDescription)"
            } else {
                dictSyncStatusText = "离线使用随包内置词库（\(installedDictPacks.count) 个）"
            }
        }
    }

    // MARK: - Software Updates

    public func checkForUpdates() async {
        isCheckingUpdate = true
        updateStatusText = "正在检查新版本..."
        defer { isCheckingUpdate = false }

        do {
            let outcome = try await ReleaseUpdateService.checkForUpdate(
                currentVersion: TactAppGroup.appVersion,
                manifestURL: appSettings.update_manifest_url,
                githubRepo: appSettings.github_repo
            )
            switch outcome {
            case let .upToDate(current, latest):
                availableManifest = nil
                updateStatusText = "已是最新版本（当前 v\(current)，最新 v\(latest)）"
                updateShaText = "SHA-256 校验：无需下载"
                updateNotesText = "当前安装的已是最新官方版本。"
            case let .updateAvailable(manifest):
                availableManifest = manifest
                updateStatusText = "发现新版本 v\(manifest.version)（\(manifest.installer_name)）"
                updateShaText = "预期 SHA-256：\(manifest.installer_sha256)"
                updateNotesText = manifest.notes.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                    ? "版本 v\(manifest.version)（发布于 \(manifest.published_at)）"
                    : manifest.notes
            }
        } catch {
            availableManifest = nil
            updateStatusText = "检查更新失败：\(error.localizedDescription)"
        }
    }

    // MARK: - TactSyncNodeDelegate (nonisolated callbacks hopped to MainActor)

    nonisolated public func syncNodeDidReceiveRemoteEntry(_ entry: ClipboardHistoryItem) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.reloadHistoryFromDisk()
            DarwinNotificationBridge.post(TactDarwinNotification.clipboardUpdated)
            self.statusMessage = "收到来自 \(entry.sourceLabel) 的 E2EE 剪贴板更新"
        }
    }

    nonisolated public func syncNodeDidUpdateStatus(_ status: SyncStatusSnapshot) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            self.syncStatus = status
            try? status.save(to: TactAppGroup.syncStatusURL())
            DarwinNotificationBridge.post(TactDarwinNotification.statusUpdated)
        }
    }
}
