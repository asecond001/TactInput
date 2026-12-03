import UIKit

@MainActor public protocol KeyboardHostProxy: AnyObject {
    func insertText(_ text: String)
    func deleteBackward()
    func adjustTextPosition(byCharacterOffset offset: Int)
    func advanceToNextInputMode()
    var hasFullAccess: Bool { get }
    var needsInputModeSwitchKey: Bool { get }
    var documentContextBeforeInput: String? { get }
}

public extension KeyboardHostProxy {
    var documentContextBeforeInput: String? { nil }
}

@MainActor public final class TextDocumentHostProxy: KeyboardHostProxy {
    private weak var controller: UIInputViewController?

    public init(controller: UIInputViewController) {
        self.controller = controller
    }

    public func insertText(_ text: String) {
        controller?.textDocumentProxy.insertText(text)
    }

    public func deleteBackward() {
        controller?.textDocumentProxy.deleteBackward()
    }

    public func adjustTextPosition(byCharacterOffset offset: Int) {
        controller?.textDocumentProxy.adjustTextPosition(byCharacterOffset: offset)
    }

    public func advanceToNextInputMode() {
        controller?.advanceToNextInputMode()
    }

    public var hasFullAccess: Bool {
        controller?.hasFullAccess ?? false
    }

    public var needsInputModeSwitchKey: Bool {
        controller?.needsInputModeSwitchKey ?? true
    }

    public var documentContextBeforeInput: String? {
        guard let controller, controller.extensionContext != nil else { return nil }
        return controller.textDocumentProxy.documentContextBeforeInput
    }
}

public enum KeyboardShiftState: Equatable {
    case off
    case shifted
    case capsLock
}

public enum KeyboardLayer: Equatable {
    case letters
    case numbers
    case symbols
}

@MainActor public protocol KeyboardSessionDelegate: AnyObject {
    func sessionDidUpdateContext(_ context: TactImeContext)
    func sessionDidUpdateGlideTrail(keys: [String])
    func sessionDidUpdateLayer(_ layer: KeyboardLayer, shift: KeyboardShiftState)
    func sessionDidShowToast(_ message: String)
    func sessionDidUpdateStatusBadge(_ badge: String)
    func sessionDidReloadClipboardHistory(_ items: [ClipboardHistoryItem])
}

/// The small App Group files a keyboard session starts from (settings, IME config, sync
/// status, dictionary manifest). Cheap to read, so the first frame can be drawn from them
/// while the dictionary-backed engine in `KeyboardSessionBootstrap` is still being built.
public struct KeyboardSessionPreferences: Sendable {
    public let containerURL: URL?
    public let settings: GestureSettings
    public let imeConfig: ImeV2Config
    public let statusSnapshot: SyncStatusSnapshot
    let dictManifestJson: String

    /// Thread-safe: uses only Foundation file APIs.
    public static func load(containerURL explicitURL: URL? = nil) -> KeyboardSessionPreferences {
        // Resolve once per keyboard session. Every settings/dictionary helper
        // otherwise repeats the entitlement/container lookup.
        let containerURL = explicitURL ?? TactAppGroup.containerURL()
        return KeyboardSessionPreferences(
            containerURL: containerURL,
            settings: GestureSettings.loadOrDefault(from: TactAppGroup.gestureSettingsURL(in: containerURL)),
            imeConfig: ImeV2Config.loadOrDefault(from: TactAppGroup.imeConfigURL(in: containerURL)),
            statusSnapshot: SyncStatusSnapshot.loadOrDefault(from: TactAppGroup.syncStatusURL(in: containerURL)),
            dictManifestJson: KeyboardSessionBootstrap.readDictManifest(containerURL: containerURL)
        )
    }
}

/// Everything a keyboard session needs from disk, loaded without touching UIKit.
///
/// Building it is the expensive part of session startup (dictionary layer resolution and
/// FFI engine construction), so cold start runs it on a background queue and the keyboard
/// draws its first frame without waiting for it. See `KeyboardStartupTask`.
public struct KeyboardSessionBootstrap {
    public let containerURL: URL?
    public let imeEngine: TactImeEngine
    public let gestureEngine: TactGestureEngine
    public let settings: GestureSettings
    public let imeConfig: ImeV2Config
    public let statusSnapshot: SyncStatusSnapshot
    let dictManifestJson: String

    /// Thread-safe: uses only Foundation file APIs and the internally locked FFI engines.
    public static func load(containerURL explicitURL: URL? = nil) -> KeyboardSessionBootstrap {
        load(preferences: KeyboardSessionPreferences.load(containerURL: explicitURL))
    }

    /// Thread-safe: uses only Foundation file APIs and the internally locked FFI engines.
    public static func load(preferences: KeyboardSessionPreferences) -> KeyboardSessionBootstrap {
        let containerURL = preferences.containerURL
        // One FFI call resolves the production layers with the config applied. The legacy
        // path compiled the App Group v1 dictionary and then discarded it in loadDictLayers.
        let imeEngine = TactImeEngine(
            dataDictsDir: TactAppGroup.dictsDirectory(in: containerURL).path,
            installDictsDir: Bundle.main.resourcePath,
            manifestJson: preferences.dictManifestJson,
            config: preferences.imeConfig
        )
        _ = imeEngine.loadUserDictFile(at: TactAppGroup.userDictURL(in: containerURL).path)
        return KeyboardSessionBootstrap(
            containerURL: containerURL,
            imeEngine: imeEngine,
            gestureEngine: TactGestureEngine(settings: preferences.settings),
            settings: preferences.settings,
            imeConfig: preferences.imeConfig,
            statusSnapshot: preferences.statusSnapshot,
            dictManifestJson: preferences.dictManifestJson
        )
    }

    static func readDictManifest(containerURL: URL?) -> String {
        let manifestURL = TactAppGroup.activeDictManifestURL(in: containerURL)
        return (try? String(contentsOf: manifestURL, encoding: .utf8)) ?? "{}"
    }
}

/// Runs startup work on a background queue and hands the result to whoever waits first.
///
/// Used for keyboard cold start so disk/FFI loading and SF Symbol decoding overlap with
/// `UIInputViewController` setup on the main thread instead of serializing in front of it.
public final class KeyboardStartupTask<Value>: @unchecked Sendable {
    private let condition = NSCondition()
    private let work: @Sendable () -> Value
    private var result: Value?
    @MainActor private var readyHandlers: [@MainActor (Value) -> Void] = []

    public init(_ work: @escaping @Sendable () -> Value) {
        self.work = work
        DispatchQueue.global(qos: .userInteractive).async { [self] in
            let value = work()
            condition.lock()
            if result == nil {
                result = value
            }
            condition.broadcast()
            condition.unlock()
            Task { @MainActor [self] in
                deliverReadyHandlers()
            }
        }
    }

    /// The delivered result, or nil while the work is still running. Never blocks.
    public func peek() -> Value? {
        condition.lock()
        defer { condition.unlock() }
        return result
    }

    /// Runs `handler` on the main thread with the result: immediately when it is already
    /// available, otherwise on a later main-queue turn once the background run finishes.
    /// Lets optional work (icons) arrive after the first frame instead of blocking it.
    @MainActor public func whenReady(_ handler: @escaping @MainActor (Value) -> Void) {
        if let value = peek() {
            handler(value)
        } else {
            readyHandlers.append(handler)
        }
    }

    @MainActor private func deliverReadyHandlers() {
        guard !readyHandlers.isEmpty, let value = peek() else { return }
        let handlers = readyHandlers
        readyHandlers.removeAll()
        for handler in handlers {
            handler(value)
        }
    }

    /// Blocks until the work finishes; returns immediately once it has.
    ///
    /// If the background run has not finished within `timeout` (a stalled queue must never
    /// hang the keyboard), the work runs again synchronously on the caller's thread.
    public func wait(timeout: TimeInterval = 1.0) -> Value {
        condition.lock()
        let deadline = Date(timeIntervalSinceNow: timeout)
        while result == nil {
            if !condition.wait(until: deadline) { break }
        }
        if let result {
            condition.unlock()
            return result
        }
        condition.unlock()

        let value = work()
        condition.lock()
        defer { condition.unlock() }
        if let result {
            return result
        }
        result = value
        // Handlers registered before this fallback still need the result.
        Task { @MainActor [self] in
            deliverReadyHandlers()
        }
        return value
    }
}

private final class DebouncedUserDictSaver: @unchecked Sendable {
    private let queue = DispatchQueue(label: "com.tactinput.ios.userDictSave", qos: .utility)
    private let lock = NSLock()
    private var workItem: DispatchWorkItem?

    func schedule(engine: TactImeEngine, path: String) {
        let item = DispatchWorkItem { [weak engine] in
            _ = engine?.saveUserDictFile(at: path)
        }
        lock.lock()
        workItem?.cancel()
        workItem = item
        lock.unlock()
        queue.asyncAfter(deadline: .now() + 1.5, execute: item)
    }

    deinit {
        lock.lock()
        workItem?.cancel()
        workItem = nil
        lock.unlock()
    }
}

/// Pure-offline session controller powering the UIKit Keyboard Extension.
/// Bridges `TactImeEngine` + `TactGestureEngine` + App Group encrypted storage.
@MainActor public final class KeyboardSessionController {
    public let imeEngine: TactImeEngine
    public let gestureEngine: TactGestureEngine
    public private(set) var settings: GestureSettings
    public private(set) var imeConfig: ImeV2Config
    public private(set) var shiftState: KeyboardShiftState = .off
    public private(set) var layer: KeyboardLayer = .letters
    public private(set) var statusSnapshot: SyncStatusSnapshot

    public weak var hostProxy: KeyboardHostProxy?
    public weak var delegate: KeyboardSessionDelegate?

    private let containerURL: URL?
    private var dictManifestJson: String
    private let antiLoop = TactAntiLoopFilter(windowMs: 2000)
    private let feedbackManager = KeyboardFeedbackManager()
    private var lastClipboardPushTime: Date = .distantPast
    private let userDictSaver = DebouncedUserDictSaver()

    private static let mappableAsciiPunctuation: Set<Character> = [
        ",", ".", "?", "!", ";", ":", "(", ")", "[", "]", "<", ">", "\\", "^", "_", "'", "\"", "$", "~",
    ]

    public convenience init(
        containerURL: URL? = nil,
        hostProxy: KeyboardHostProxy? = nil
    ) {
        self.init(bootstrap: KeyboardSessionBootstrap.load(containerURL: containerURL), hostProxy: hostProxy)
    }

    public init(bootstrap: KeyboardSessionBootstrap, hostProxy: KeyboardHostProxy? = nil) {
        self.containerURL = bootstrap.containerURL
        self.hostProxy = hostProxy
        self.imeEngine = bootstrap.imeEngine
        self.gestureEngine = bootstrap.gestureEngine
        self.settings = bootstrap.settings
        self.imeConfig = bootstrap.imeConfig
        self.statusSnapshot = bootstrap.statusSnapshot
        self.dictManifestJson = bootstrap.dictManifestJson
    }

    public var currentContext: TactImeContext {
        imeEngine.context()
    }

    /// Re-reads shared settings, pushing only what actually changed into the engines.
    /// Rebuilding dictionary layers resets candidate state, so it only happens when the
    /// active manifest changes, not on every keyboard appearance.
    public func reloadSettingsFromAppGroup() {
        let newSettings = GestureSettings.loadOrDefault(from: TactAppGroup.gestureSettingsURL(in: containerURL))
        if newSettings != settings {
            settings = newSettings
            gestureEngine.updateConfig(newSettings)
        }
        let newImeConfig = ImeV2Config.loadOrDefault(from: TactAppGroup.imeConfigURL(in: containerURL))
        if newImeConfig != imeConfig {
            imeConfig = newImeConfig
            imeEngine.updateConfig(newImeConfig)
        }
        let manifestJson = KeyboardSessionBootstrap.readDictManifest(containerURL: containerURL)
        if manifestJson != dictManifestJson {
            dictManifestJson = manifestJson
            imeEngine.loadDictLayers(
                dataDictsDir: TactAppGroup.dictsDirectory(in: containerURL).path,
                installDictsDir: Bundle.main.resourcePath,
                manifestJson: manifestJson
            )
        }
        statusSnapshot = SyncStatusSnapshot.loadOrDefault(from: TactAppGroup.syncStatusURL(in: containerURL))
        delegate?.sessionDidUpdateStatusBadge(statusSnapshot.keyboardBadgeText)
        delegate?.sessionDidUpdateContext(imeEngine.context())
    }

    public func refreshStatusFromAppGroup() {
        statusSnapshot = SyncStatusSnapshot.loadOrDefault(from: TactAppGroup.syncStatusURL(in: containerURL))
        delegate?.sessionDidUpdateStatusBadge(statusSnapshot.keyboardBadgeText)
    }

    public func loadDecryptedClipboardHistory(limit: Int = 40) -> [ClipboardHistoryItem] {
        let cfg = DaemonFileConfig.loadOrDefault(
            from: TactAppGroup.configURL(in: containerURL),
            defaultDBPath: TactAppGroup.clipboardDBURL(in: containerURL).path
        )
        guard let secret = cfg.secret?.trimmingCharacters(in: .whitespacesAndNewlines), !secret.isEmpty else {
            return []
        }
        let items = AppGroupEncryptedReader.readDecryptedHistory(
            dbURL: TactAppGroup.clipboardDBURL(in: containerURL),
            secret: secret,
            roomSalt: cfg.room ?? "",
            limit: limit
        )
        delegate?.sessionDidReloadClipboardHistory(items)
        return items
    }

    /// Explicit user-triggered pull from encrypted App Group history (zero passive pasteboard polling).
    public func pullLatestEncryptedClipboard() {
        let items = loadDecryptedClipboardHistory(limit: 1)
        if let latest = items.first {
            hostProxy?.insertText(latest.text)
            triggerHaptic(.light)
            delegate?.sessionDidShowToast("已拉取最新剪贴板")
        } else {
            delegate?.sessionDidShowToast("暂无已同步的剪贴板记录")
        }
    }

    /// Explicit user-triggered push of the current iOS pasteboard into the encrypted App Group outbox.
    /// Respects `RequestsOpenAccess` & iOS sensitive pasteboard rules (`org.nspasteboard.ConcealedType` / `TransientType`).
    public func pushCurrentPasteboardToOutbox() {
        let now = Date()
        guard now.timeIntervalSince(lastClipboardPushTime) > 0.35 else { return }
        lastClipboardPushTime = now

        let pb = UIPasteboard.general
        let itemTypes = pb.items.flatMap { Array($0.keys) }
        let sensitivity = TactCoreBridge.checkClipboardSensitivity(pasteboardTypes: itemTypes)
        if sensitivity.isSensitive {
            delegate?.sessionDidShowToast("检测到敏感密码内容，已拦截")
            return
        }

        guard let text = pb.string, !text.isEmpty else {
            delegate?.sessionDidShowToast("系统剪贴板为空")
            return
        }
        if antiLoop.shouldIgnore(text) {
            delegate?.sessionDidShowToast("防回环窗口内，已跳过重复推送")
            return
        }

        let cfg = DaemonFileConfig.loadOrDefault(
            from: TactAppGroup.configURL(in: containerURL),
            defaultDBPath: TactAppGroup.clipboardDBURL(in: containerURL).path
        )
        guard let secret = cfg.secret?.trimmingCharacters(in: .whitespacesAndNewlines), !secret.isEmpty else {
            delegate?.sessionDidShowToast("请先在 TactInput App 配置同步密钥")
            return
        }

        let ok = AppGroupEncryptedReader.enqueueOutbox(
            text: text,
            outboxURL: TactAppGroup.outboxURL(in: containerURL),
            secret: secret,
            roomSalt: cfg.room ?? ""
        )
        if ok {
            DarwinNotificationBridge.post(TactDarwinNotification.outboxUpdated)
            triggerHaptic(.light)
            delegate?.sessionDidShowToast("已加密加入同步队列")
        } else {
            delegate?.sessionDidShowToast("写入加密队列失败")
        }
    }

    public func insertHistoryEntry(_ entry: ClipboardHistoryItem) {
        antiLoop.recordRemoteWrite(entry.text)
        hostProxy?.insertText(entry.text)
        triggerHaptic(.light)
    }

    // MARK: - Touch Routing (Normalized 360x216 Gesture Space)

    public func processLetterGridTouch(
        normalizedPoint: CGPoint,
        timestampMs: UInt64,
        phase: TactTouchPhase
    ) {
        let events = gestureEngine.processTouch(
            x: Float(normalizedPoint.x),
            y: Float(normalizedPoint.y),
            timestampMs: timestampMs,
            phase: phase
        )
        for event in events {
            handleGestureEvent(event)
        }
    }

    private func handleGestureEvent(_ event: TactGestureEvent) {
        switch event {
        case let .tap(keyId, label):
            if keyId == "space" {
                handleSpaceKey()
            } else {
                handleCharacterInput(label)
            }
        case let .swipeUpSymbol(_, symbol):
            handleSwipeUpSymbol(symbol)
        case let .cursorMove(delta):
            imeEngine.notifyHostContextBreak()
            hostProxy?.adjustTextPosition(byCharacterOffset: Int(delta))
            feedbackManager.playSelectionHaptic(hapticEnabled: settings.hapticFeedbackEnabled)
        case .cursorMoveEnd:
            break
        case let .glideUpdate(keys):
            delegate?.sessionDidUpdateGlideTrail(keys: keys)
        case let .glideCommit(bestWord, _):
            delegate?.sessionDidUpdateGlideTrail(keys: [])
            if imeEngine.context().isChinese {
                syncSurroundingContextIfStartingPreedit()
                let ctx = imeEngine.setPreedit(bestWord)
                delegate?.sessionDidUpdateContext(ctx)
            } else {
                let output = shiftState == .capsLock ? bestWord.uppercased() : bestWord
                hostProxy?.insertText(output + " ")
                if shiftState == .shifted {
                    shiftState = .off
                    delegate?.sessionDidUpdateLayer(layer, shift: shiftState)
                }
            }
            triggerHaptic(.light)
        case .ignored:
            delegate?.sessionDidUpdateGlideTrail(keys: [])
        }
    }

    private func handleSwipeUpSymbol(_ symbol: String) {
        let ctx = imeEngine.context()
        if ctx.isChinese, symbol.count == 1, let ch = symbol.first {
            if Self.mappableAsciiPunctuation.contains(ch) {
                let res = imeEngine.processChar(symbol)
                if res.handled {
                    applyKeyResult(res)
                    triggerHaptic(.light)
                    delegate?.sessionDidUpdateContext(res.context)
                    return
                }
            } else if ch.isASCII && ch.isNumber {
                commitPreeditIfNeeded()
                hostProxy?.insertText(symbol)
                imeEngine.notifyHostPassthroughChar(symbol)
                triggerHaptic(.light)
                delegate?.sessionDidUpdateContext(imeEngine.context())
                return
            }
        }
        commitPreeditIfNeeded()
        hostProxy?.insertText(symbol)
        imeEngine.notifyHostContextBreak()
        triggerHaptic(.light)
        delegate?.sessionDidUpdateContext(imeEngine.context())
    }

    public func handleCharacterInput(_ raw: String) {
        let ctx = imeEngine.context()
        if ctx.isChinese, raw.count == 1, let ch = raw.first {
            if layer == .letters && ch.isASCII && ch.isLetter {
                syncSurroundingContextIfStartingPreedit()
                let inputChar = shiftState == .off ? raw.lowercased() : raw.uppercased()
                let res = imeEngine.processChar(inputChar)
                if shiftState == .shifted {
                    shiftState = .off
                    delegate?.sessionDidUpdateLayer(layer, shift: shiftState)
                }
                if res.handled {
                    applyKeyResult(res)
                    delegate?.sessionDidUpdateContext(res.context)
                } else {
                    commitPreeditIfNeeded()
                    hostProxy?.insertText(inputChar)
                    imeEngine.notifyHostPassthroughChar(inputChar)
                    delegate?.sessionDidUpdateContext(imeEngine.context())
                }
                return
            }

            if Self.mappableAsciiPunctuation.contains(ch) {
                let res = imeEngine.processChar(raw)
                if res.handled {
                    applyKeyResult(res)
                    delegate?.sessionDidUpdateContext(res.context)
                    return
                }
                commitPreeditIfNeeded()
                hostProxy?.insertText(raw)
                imeEngine.notifyHostContextBreak()
                delegate?.sessionDidUpdateContext(imeEngine.context())
                return
            }

            if ch.isASCII && ch.isNumber {
                commitPreeditIfNeeded()
                hostProxy?.insertText(raw)
                imeEngine.notifyHostPassthroughChar(raw)
                delegate?.sessionDidUpdateContext(imeEngine.context())
                return
            }
        }

        // English mode or numeric/symbol layer
        commitPreeditIfNeeded()
        var out = raw
        if layer == .letters && !ctx.isChinese {
            out = shiftState == .off ? raw.lowercased() : raw.uppercased()
            if shiftState == .shifted {
                shiftState = .off
                delegate?.sessionDidUpdateLayer(layer, shift: shiftState)
            }
        }
        hostProxy?.insertText(out)
        if out.count == 1, let ch = out.first, ch.isASCII && (ch.isLetter || ch.isNumber) {
            imeEngine.notifyHostPassthroughChar(out)
        } else {
            imeEngine.notifyHostContextBreak()
        }
        delegate?.sessionDidUpdateContext(imeEngine.context())
    }

    public func handleBackspace() {
        let res = imeEngine.processSpecialKey("backspace")
        if !res.handled {
            imeEngine.notifyHostContextBreak()
            hostProxy?.deleteBackward()
        }
        delegate?.sessionDidUpdateContext(res.context)
    }

    public func handleSpaceKey() {
        let res = imeEngine.processSpecialKey("space")
        if res.handled {
            applyKeyResult(res)
        } else {
            imeEngine.notifyHostPassthroughChar(" ")
            hostProxy?.insertText(" ")
        }
        delegate?.sessionDidUpdateContext(res.context)
    }

    public func handleReturnKey() {
        let res = imeEngine.processSpecialKey("enter")
        if res.handled {
            applyKeyResult(res)
            delegate?.sessionDidUpdateContext(res.context)
        } else {
            imeEngine.notifyHostContextBreak()
            hostProxy?.insertText("\n")
        }
    }

    public func handleShiftTap() {
        switch shiftState {
        case .off: shiftState = .shifted
        case .shifted: shiftState = .capsLock
        case .capsLock: shiftState = .off
        }
        delegate?.sessionDidUpdateLayer(layer, shift: shiftState)
    }

    public func switchLayer(to newLayer: KeyboardLayer) {
        layer = newLayer
        delegate?.sessionDidUpdateLayer(layer, shift: shiftState)
    }

    public func toggleLanguageMode() {
        triggerHaptic(.light)
        let res = imeEngine.processSpecialKey("shift_toggle")
        applyKeyResult(res)
        shiftState = .off
        layer = .letters
        delegate?.sessionDidUpdateLayer(layer, shift: shiftState)
        delegate?.sessionDidUpdateContext(res.context)
    }

    public func selectCandidate(at index: Int) {
        guard index >= 0 else { return }
        if let committed = imeEngine.commitCandidate(at: UInt32(index)) {
            hostProxy?.insertText(committed)
            triggerHaptic(.light)
            scheduleUserDictSave()
        }
        delegate?.sessionDidUpdateContext(imeEngine.context())
    }

    public func nextCandidatePage() {
        let ctx = imeEngine.nextPage()
        delegate?.sessionDidUpdateContext(ctx)
    }

    public func prevCandidatePage() {
        let ctx = imeEngine.prevPage()
        delegate?.sessionDidUpdateContext(ctx)
    }

    public func handleHostTextDidChange() {
        if imeEngine.context().preedit.isEmpty {
            imeEngine.notifyHostContextBreak()
        }
    }

    public func resetComposition() {
        imeEngine.reset()
        gestureEngine.reset()
        delegate?.sessionDidUpdateGlideTrail(keys: [])
        delegate?.sessionDidUpdateContext(imeEngine.context())
    }

    private func syncSurroundingContextIfStartingPreedit() {
        guard imeEngine.context().preedit.isEmpty else { return }
        if let before = hostProxy?.documentContextBeforeInput {
            imeEngine.setSurroundingContext(String(before.suffix(16)))
        }
    }

    private func applyKeyResult(_ res: TactKeyResult) {
        if let committed = res.committed {
            hostProxy?.insertText(committed)
            if res.caretBack > 0 {
                hostProxy?.adjustTextPosition(byCharacterOffset: -res.caretBack)
            }
            scheduleUserDictSave()
        }
    }

    private func scheduleUserDictSave() {
        userDictSaver.schedule(
            engine: imeEngine,
            path: TactAppGroup.userDictURL(in: containerURL).path
        )
    }

    private func commitPreeditIfNeeded() {
        let ctx = imeEngine.context()
        if !ctx.preedit.isEmpty {
            let res = imeEngine.processSpecialKey("enter")
            applyKeyResult(res)
        }
    }

    public func prepareFeedback() {
        feedbackManager.prepare(hapticEnabled: settings.hapticFeedbackEnabled, strength: settings.hapticStrength)
    }

    public func playTouchDownFeedback(_ kind: KeyboardPressFeedbackKind) {
        feedbackManager.playKeyPress(
            kind: kind,
            hapticEnabled: settings.hapticFeedbackEnabled,
            strength: settings.hapticStrength,
            soundEnabled: settings.soundFeedbackEnabled,
            hasFullAccess: hostProxy?.hasFullAccess ?? false
        )
    }

    public func setHapticFeedbackEnabled(_ enabled: Bool) {
        guard settings.hapticFeedbackEnabled != enabled else { return }
        settings.hapticFeedbackEnabled = enabled
        persistGestureSettings()
        if enabled {
            prepareFeedback()
            feedbackManager.playLightConfirmHaptic(hapticEnabled: true, strength: settings.hapticStrength)
        }
    }

    public func setSoundFeedbackEnabled(_ enabled: Bool) {
        guard settings.soundFeedbackEnabled != enabled else { return }
        settings.soundFeedbackEnabled = enabled
        persistGestureSettings()
        if enabled {
            playTouchDownFeedback(.modifier)
        } else {
            feedbackManager.playLightConfirmHaptic(hapticEnabled: settings.hapticFeedbackEnabled, strength: settings.hapticStrength)
        }
    }

    public func setFuzzyPinyinEnabled(_ enabled: Bool) {
        guard imeConfig.fuzzy.enabled != enabled else { return }
        imeConfig.fuzzy.enabled = enabled
        persistImeConfig()
        feedbackManager.playLightConfirmHaptic(hapticEnabled: settings.hapticFeedbackEnabled, strength: settings.hapticStrength)
    }

    public func setGlideTypingEnabled(_ enabled: Bool) {
        guard settings.glideTypingEnabled != enabled else { return }
        settings.glideTypingEnabled = enabled
        gestureEngine.updateConfig(settings)
        persistGestureSettings()
        feedbackManager.playLightConfirmHaptic(hapticEnabled: settings.hapticFeedbackEnabled, strength: settings.hapticStrength)
    }

    public func setSwipeUpSymbolEnabled(_ enabled: Bool) {
        guard settings.swipeUpSymbolEnabled != enabled else { return }
        settings.swipeUpSymbolEnabled = enabled
        gestureEngine.updateConfig(settings)
        persistGestureSettings()
        feedbackManager.playLightConfirmHaptic(hapticEnabled: settings.hapticFeedbackEnabled, strength: settings.hapticStrength)
    }

    public func setContextualPredictionEnabled(_ enabled: Bool) {
        guard imeConfig.contextual_prediction != enabled else { return }
        imeConfig.contextual_prediction = enabled
        persistImeConfig()
        feedbackManager.playLightConfirmHaptic(hapticEnabled: settings.hapticFeedbackEnabled, strength: settings.hapticStrength)
    }

    private func persistGestureSettings() {
        try? settings.save(to: TactAppGroup.gestureSettingsURL(in: containerURL))
        DarwinNotificationBridge.post(TactDarwinNotification.settingsUpdated)
    }

    private func persistImeConfig() {
        imeEngine.updateConfig(imeConfig)
        try? imeConfig.save(to: TactAppGroup.imeConfigURL(in: containerURL))
        DarwinNotificationBridge.post(TactDarwinNotification.settingsUpdated)
        delegate?.sessionDidUpdateContext(imeEngine.context())
    }

    private enum HapticKind {
        case light
        case selection
    }

    private func triggerHaptic(_ kind: HapticKind) {
        switch kind {
        case .light:
            feedbackManager.playLightConfirmHaptic(hapticEnabled: settings.hapticFeedbackEnabled, strength: settings.hapticStrength)
        case .selection:
            feedbackManager.playSelectionHaptic(hapticEnabled: settings.hapticFeedbackEnabled)
        }
    }
}
