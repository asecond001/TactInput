import UIKit

/// Pure UIKit Keyboard Extension root controller (`UIInputViewController`).
///
/// Enforces:
/// - Zero `SwiftUI` and zero networking (core typing works 100% offline even with Full Access off;
///   optional Full Access unlocks Taptic haptics, independent key clicks, and Host App shortcuts).
/// - Unified iOS 26 Liquid Glass chassis + customizable capsule toolbar + single reused key-press loupe.
/// - Read-only `mmap` RIME/Pinyin dictionary & `< 35 MB` physical memory footprint.
///
/// Cold start: `init` only starts two background `KeyboardStartupTask`s (the small App Group
/// preference files, then the dictionary-backed FFI session) and returns. The first frame is
/// drawn from the preferences alone; the session attaches when its engine is ready, or sooner
/// if a key press needs it. SF Symbols are decoded after the first frame.
public final class KeyboardViewController: UIInputViewController, UIInputViewAudioFeedback {
    public var enableInputClicksWhenVisible: Bool {
        readySession?.settings.soundFeedbackEnabled ?? startupPreferences.settings.soundFeedbackEnabled
    }
    private let preferencesStartup: KeyboardStartupTask<KeyboardSessionPreferences>
    private let sessionStartup: KeyboardStartupTask<KeyboardSessionBootstrap>
    /// Started only after the first frame: decoding SF Symbols on a background thread holds
    /// system asset-catalog locks that the main thread also needs to build glass buttons, so
    /// running it during cold start stalled toolbar construction for the whole decode.
    private var symbolStartup: KeyboardStartupTask<KeyboardSymbolImages>?
    private let initStartedAt: CFAbsoluteTime
    private var hasAppeared = false
    /// Wall time spent in `UIInputViewController.init` (Apple's code) for this instance.
    /// Reported separately by the cold-start test: on the CI simulator it swings from ~60 ms
    /// to ~700 ms between runs regardless of keyboard code.
    public private(set) var systemInitDuration: CFTimeInterval = 0

    // Lazy bodies live in non-inlined factory methods: Swift 6.2.4's optimizer crashed
    // (SIL CSE on a metatype) inlining a startup-logging lazy getter into Release test code.
    private var attachedSession: KeyboardSessionController?

    /// The IME session. Blocks until the dictionary-backed engine is ready, so only input
    /// handling (which needs the engine) uses it; first-frame code uses `readySession`.
    public var sessionController: KeyboardSessionController {
        attachedSession ?? attachSession(sessionStartup.wait())
    }

    /// The session if its engine has finished loading, without waiting for it.
    private var readySession: KeyboardSessionController? {
        attachedSession ?? sessionStartup.peek().map { attachSession($0) }
    }

    /// True once the engine-backed session is attached to the keyboard.
    public var isSessionAttached: Bool { attachedSession != nil }

    public private(set) lazy var chromeView: LiquidGlassKeyboardChrome = makeChromeView()
    public private(set) lazy var toolbarView: CandidateToolbarView = makeToolbarView()
    public private(set) lazy var gridView: KeyboardGridView = makeGridView()

    @inline(never)
    private func attachSession(_ bootstrap: KeyboardSessionBootstrap) -> KeyboardSessionController {
        if let attachedSession { return attachedSession }
        let session = KeyboardSessionController(bootstrap: bootstrap)
        let proxy = TextDocumentHostProxy(controller: self)
        documentHostProxy = proxy
        session.hostProxy = proxy
        session.delegate = self
        attachedSession = session
        logStartup("session attached")
        return session
    }

    /// Whether the host wants a globe key. The host is not asked before the first
    /// `viewWillAppear`: in `viewDidLoad` the answer is not settled yet (Xcode's keyboard
    /// template reads it in `viewWillLayoutSubviews`), and asking there blocked the main
    /// thread for ~400 ms on the CI simulator. Until then the layout assumes no globe key,
    /// as on Face ID iPhones; the first `viewWillAppear` refresh applies the real answer
    /// before anything is shown.
    private var globeKeyRequirement: Bool {
        hasAppeared ? needsInputModeSwitchKey : false
    }

    private var currentReturnKeyType: UIReturnKeyType {
        hasAppeared ? (textDocumentProxy.returnKeyType ?? .default) : .default
    }

    /// Glass style, typing settings and sync status for drawing before the session attaches.
    private var startupPreferences: KeyboardSessionPreferences {
        preferencesStartup.wait()
    }

    private static func topBarHeight(for mode: PinyinDisplayMode) -> CGFloat {
        switch mode {
        case .aboveCandidates: return 44
        case .inlineInInputBox: return 36
        }
    }

    @inline(never)
    private func makeChromeView() -> LiquidGlassKeyboardChrome {
        let started = CFAbsoluteTimeGetCurrent()
        let prefs = attachedSession?.settings ?? startupPreferences.settings
        let chrome = LiquidGlassKeyboardChrome(
            style: prefs.glassStyle,
            topBarHeight: Self.topBarHeight(for: prefs.pinyinDisplayMode)
        )
        logStartup("chrome=\(StartupDiagnostics.ms(since: started))ms")
        return chrome
    }

    @inline(never)
    private func makeToolbarView() -> CandidateToolbarView {
        let started = CFAbsoluteTimeGetCurrent()
        // Never wait for SF Symbols here: the catalog load alone exceeds the cold-start budget.
        let prefs = attachedSession?.settings ?? startupPreferences.settings
        let toolbar = CandidateToolbarView(
            symbols: symbolStartup?.peek() ?? .empty,
            actions: prefs.toolbarActions,
            pinyinDisplayMode: prefs.pinyinDisplayMode
        )
        logStartup("toolbar=\(StartupDiagnostics.ms(since: started))ms")
        return toolbar
    }

    @inline(never)
    private func makeGridView() -> KeyboardGridView {
        let started = CFAbsoluteTimeGetCurrent()
        let prefs = attachedSession?.settings ?? startupPreferences.settings
        let grid = KeyboardGridView(symbols: symbolStartup?.peek() ?? .empty, glassStyle: prefs.glassStyle)
        grid.updateGestureModes(
            swipeUpEnabled: prefs.swipeUpSymbolEnabled,
            glideEnabled: prefs.glideTypingEnabled
        )
        logStartup("grid=\(StartupDiagnostics.ms(since: started))ms")
        return grid
    }

    private var loadedHistoryPanel: ClipboardHistoryPanelView?
    private var loadedQuickMenuPanel: QuickMenuPanelView?
    private var loadedCandidateDropdownPanel: CandidateDropdownPanelView?

    public private(set) lazy var historyPanelView: ClipboardHistoryPanelView = {
        let panel = ClipboardHistoryPanelView()
        let style = (attachedSession?.settings ?? startupPreferences.settings).glassStyle
        panel.updateGlassStyle(style)
        panel.delegate = self
        loadedHistoryPanel = panel
        return panel
    }()

    public private(set) lazy var quickMenuPanelView: QuickMenuPanelView = {
        let panel = QuickMenuPanelView()
        let style = (attachedSession?.settings ?? startupPreferences.settings).glassStyle
        panel.updateGlassStyle(style)
        panel.delegate = self
        loadedQuickMenuPanel = panel
        return panel
    }()

    public private(set) lazy var candidateDropdownPanelView: CandidateDropdownPanelView = {
        let panel = CandidateDropdownPanelView()
        let style = (attachedSession?.settings ?? startupPreferences.settings).glassStyle
        panel.updateGlassStyle(style)
        panel.delegate = self
        loadedCandidateDropdownPanel = panel
        return panel
    }()

    private enum ActivePanel {
        case keyboard
        case history
        case quickMenu
        case candidates
    }

    public var isHistoryVisible: Bool { activePanel == .history }
    public var isQuickMenuVisible: Bool { activePanel == .quickMenu }
    public var isCandidateDropdownVisible: Bool { activePanel == .candidates }

    private let darwinBridge = DarwinNotificationBridge()
    private var documentHostProxy: TextDocumentHostProxy?
    private var activePanel: ActivePanel = .keyboard
    private var heightConstraint: NSLayoutConstraint?

    public override init(nibName nibNameOrNil: String?, bundle nibBundleOrNil: Bundle?) {
        let initStartedAt = CFAbsoluteTimeGetCurrent()
        self.initStartedAt = initStartedAt
        let preferencesStartup = KeyboardStartupTask { KeyboardSessionPreferences.load() }
        self.preferencesStartup = preferencesStartup
        self.sessionStartup = KeyboardStartupTask {
            let started = CFAbsoluteTimeGetCurrent()
            let bootstrap = KeyboardSessionBootstrap.load(preferences: preferencesStartup.wait())
            let now = CFAbsoluteTimeGetCurrent()
            StartupDiagnostics.log(
                "session loaded in background=\(StartupDiagnostics.ms(since: started, until: now))ms (t+\(StartupDiagnostics.ms(since: initStartedAt, until: now))ms)"
            )
            return bootstrap
        }
        let superStarted = CFAbsoluteTimeGetCurrent()
        super.init(nibName: nibNameOrNil, bundle: nibBundleOrNil)
        systemInitDuration = CFAbsoluteTimeGetCurrent() - superStarted
        logStartup("controller=\(StartupDiagnostics.ms(since: initStartedAt))ms (UIInputViewController.init=\(StartupDiagnostics.ms(since: superStarted))ms)")
    }

    private func logStartup(_ message: @autoclosure () -> String) {
        guard StartupDiagnostics.isEnabled else { return }
        StartupDiagnostics.log("\(message()) (t+\(StartupDiagnostics.ms(since: initStartedAt))ms)")
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    public override func viewDidLoad() {
        super.viewDidLoad()
        view.isOpaque = false
        view.backgroundColor = .clear

        // Build symbol-only views first so the background preferences read has the most
        // time to finish before chromeView (which needs the glass style) waits on it.
        _ = toolbarView
        _ = gridView
        var step = CFAbsoluteTimeGetCurrent()
        setupLayout()
        logStartup("setupLayout=\(StartupDiagnostics.ms(since: step))ms")
        step = CFAbsoluteTimeGetCurrent()
        wireDelegates()
        registerDarwinObservers()
        logStartup("delegates+observers=\(StartupDiagnostics.ms(since: step))ms")
        step = CFAbsoluteTimeGetCurrent()
        refreshAllUI()
        logStartup("refreshAllUI=\(StartupDiagnostics.ms(since: step))ms")
        if attachedSession == nil {
            // The first frame never waits for the dictionary-backed engine. Candidates and
            // mode come from the session once it attaches (a key press attaches it sooner).
            sessionStartup.whenReady { [weak self] bootstrap in
                guard let self, self.attachedSession == nil else { return }
                let session = self.attachSession(bootstrap)
                session.prepareFeedback()
                self.applySessionPreferencesToChrome(session.settings)
                self.refreshAllUI()
            }
        }
        // Decoration (swipe hints, key loupe, Liquid Glass button styles, then SF Symbols) is finished on later
        // main-queue turns, after the first layout/commit.
        DispatchQueue.main.async { [weak self] in
            self?.continueDeferredStartup()
        }
        logStartup("viewDidLoad done")
    }

    /// Runs one deferred-decoration chunk per main-queue turn so no single turn blocks touch
    /// handling for long. The symbol decode starts last: on a background thread it holds
    /// asset-catalog locks that the glass setup on the main thread would otherwise wait for.
    private func continueDeferredStartup() {
        let started = CFAbsoluteTimeGetCurrent()
        if gridView.enableSwipeHints() {
            logStartup("deferred swipe hints=\(StartupDiagnostics.ms(since: started))ms")
            DispatchQueue.main.async { [weak self] in
                self?.continueDeferredStartup()
            }
            return
        }
        if chromeView.prepareKeyLoupe() {
            logStartup("deferred key loupe=\(StartupDiagnostics.ms(since: started))ms")
            DispatchQueue.main.async { [weak self] in
                self?.continueDeferredStartup()
            }
            return
        }
        if toolbarView.upgradeGlassStep() {
            logStartup("deferred glass step=\(StartupDiagnostics.ms(since: started))ms")
            DispatchQueue.main.async { [weak self] in
                self?.continueDeferredStartup()
            }
            return
        }
        startSymbolDecode()
    }

    private func startSymbolDecode() {
        guard symbolStartup == nil else { return }
        let task = KeyboardStartupTask {
            let started = CFAbsoluteTimeGetCurrent()
            let symbols = KeyboardSymbolImages.load()
            StartupDiagnostics.log("symbols decoded in background=\(StartupDiagnostics.ms(since: started))ms")
            return symbols
        }
        symbolStartup = task
        logStartup("symbol decode started")
        task.whenReady { [weak self] symbols in
            guard let self else { return }
            self.toolbarView.applySymbols(symbols)
            self.gridView.applySymbols(symbols)
            self.logStartup("symbols applied")
        }
    }

    public override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        // The first appearance follows session loading directly; re-reading every App Group
        // file (and previously rebuilding dictionary layers) here only delayed the first frame.
        // Later appearances still pick up changes made while the keyboard was hidden.
        guard hasAppeared else {
            hasAppeared = true
            // First point where the host is asked for its globe-key requirement.
            let started = CFAbsoluteTimeGetCurrent()
            refreshAllUI()
            StartupDiagnostics.log("first viewWillAppear refresh (asks host for globe key)=\(StartupDiagnostics.ms(since: started))ms")
            return
        }
        sessionController.reloadSettingsFromAppGroup()
        sessionController.prepareFeedback()
        applySessionPreferencesToChrome(sessionController.settings)
        refreshAllUI()
    }

    public override func textWillChange(_ textInput: UITextInput?) {
        super.textWillChange(textInput)
        guard isViewLoaded, let session = readySession else { return }
        gridView.configure(
            layer: session.layer,
            shift: session.shiftState,
            isChinese: session.currentContext.isChinese,
            needsGlobeKey: globeKeyRequirement,
            returnKeyType: currentReturnKeyType
        )
    }

    public override func textDidChange(_ textInput: UITextInput?) {
        super.textDidChange(textInput)
        // Before the session attaches, attaching runs refreshAllUI with the same inputs.
        guard isViewLoaded, let session = readySession else { return }
        session.handleHostTextDidChange()
        gridView.configure(
            layer: session.layer,
            shift: session.shiftState,
            isChinese: session.currentContext.isChinese,
            needsGlobeKey: globeKeyRequirement,
            returnKeyType: currentReturnKeyType
        )
    }

    public override func didReceiveMemoryWarning() {
        super.didReceiveMemoryWarning()
        guard let session = attachedSession else { return }
        session.resetComposition()
        if activePanel == .history {
            historyPanelView.updateEntries([], badge: session.statusSnapshot.keyboardBadgeText)
        }
    }

    private func setupLayout() {
        view.addSubview(chromeView)
        NSLayoutConstraint.activate([
            chromeView.topAnchor.constraint(equalTo: view.topAnchor),
            chromeView.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            chromeView.trailingAnchor.constraint(equalTo: view.trailingAnchor),
            chromeView.bottomAnchor.constraint(equalTo: view.bottomAnchor),
        ])

        let mode = (attachedSession?.settings ?? startupPreferences.settings).pinyinDisplayMode
        let desiredHeight = Self.topBarHeight(for: mode) + 232
        let hc = view.heightAnchor.constraint(equalToConstant: desiredHeight)
        hc.priority = .defaultHigh
        hc.isActive = true
        self.heightConstraint = hc

        let topBarContent = TactGlassUIKitFactory.containerContentView(chromeView.topBarContainer)
        topBarContent.addSubview(toolbarView)
        NSLayoutConstraint.activate([
            toolbarView.topAnchor.constraint(equalTo: topBarContent.topAnchor),
            toolbarView.leadingAnchor.constraint(equalTo: topBarContent.leadingAnchor),
            toolbarView.trailingAnchor.constraint(equalTo: topBarContent.trailingAnchor),
            toolbarView.bottomAnchor.constraint(equalTo: topBarContent.bottomAnchor),
        ])

        let bodyHost = chromeView.hostContentView
        bodyHost.addSubview(gridView)

        NSLayoutConstraint.activate([
            gridView.topAnchor.constraint(equalTo: chromeView.topBarContainer.bottomAnchor, constant: 6),
            gridView.leadingAnchor.constraint(equalTo: bodyHost.leadingAnchor),
            gridView.trailingAnchor.constraint(equalTo: bodyHost.trailingAnchor),
            gridView.bottomAnchor.constraint(equalTo: bodyHost.bottomAnchor, constant: -4),

        ])
    }

    private func wireDelegates() {
        // The session sets its delegate when it attaches (see attachSession).
        toolbarView.delegate = self
        gridView.delegate = self
    }

    private func registerDarwinObservers() {
        // Before the session attaches there is nothing to update: it loads its own state.
        darwinBridge.observe(TactDarwinNotification.settingsUpdated) { [weak self] in
            guard let self, let session = self.attachedSession else { return }
            session.reloadSettingsFromAppGroup()
            self.applySessionPreferencesToChrome(session.settings)
            if self.activePanel == .quickMenu {
                self.refreshQuickMenuState()
            }
        }
        darwinBridge.observe(TactDarwinNotification.statusUpdated) { [weak self] in
            self?.attachedSession?.refreshStatusFromAppGroup()
        }
        darwinBridge.observe(TactDarwinNotification.clipboardUpdated) { [weak self] in
            guard let self, self.attachedSession != nil else { return }
            self.sessionController.refreshStatusFromAppGroup()
            if self.activePanel == .history {
                let items = self.sessionController.loadDecryptedClipboardHistory()
                self.historyPanelView.updateEntries(items, badge: self.sessionController.statusSnapshot.keyboardBadgeText)
            }
        }
    }

    private func applySessionPreferencesToChrome(_ settings: GestureSettings) {
        let topBarHeight = Self.topBarHeight(for: settings.pinyinDisplayMode)
        chromeView.updateGlassStyle(settings.glassStyle)
        chromeView.setTopBarHeight(topBarHeight)
        heightConstraint?.constant = topBarHeight + 232
        chromeView.soundFeedbackEnabled = settings.soundFeedbackEnabled
        gridView.updateGlassStyle(settings.glassStyle)
        loadedHistoryPanel?.updateGlassStyle(settings.glassStyle)
        loadedQuickMenuPanel?.updateGlassStyle(settings.glassStyle)
        loadedCandidateDropdownPanel?.updateGlassStyle(settings.glassStyle)
        gridView.updateGestureModes(
            swipeUpEnabled: settings.swipeUpSymbolEnabled,
            glideEnabled: settings.glideTypingEnabled
        )
        gridView.soundFeedbackEnabled = settings.soundFeedbackEnabled
        toolbarView.updatePinyinDisplayMode(settings.pinyinDisplayMode)
        toolbarView.updateToolbarActions(settings.toolbarActions)
        toolbarView.updateChineseScript(attachedSession?.imeConfig.chinese_script ?? startupPreferences.imeConfig.chinese_script)
        toolbarView.updateFeedbackStates(
            hapticEnabled: settings.hapticFeedbackEnabled,
            soundEnabled: settings.soundFeedbackEnabled
        )
    }

    private func refreshAllUI() {
        let timed = !hasAppeared && StartupDiagnostics.isEnabled
        var step = CFAbsoluteTimeGetCurrent()
        // Until the engine-backed session attaches, draw the engine's starting state: no
        // composition, Chinese mode (the engine's default), letters layer, shift off.
        let session = readySession
        let prefs = session?.settings ?? startupPreferences.settings
        let topBarHeight = Self.topBarHeight(for: prefs.pinyinDisplayMode)
        chromeView.updateGlassStyle(prefs.glassStyle)
        chromeView.setTopBarHeight(topBarHeight)
        heightConstraint?.constant = topBarHeight + 232
        chromeView.soundFeedbackEnabled = prefs.soundFeedbackEnabled
        gridView.soundFeedbackEnabled = prefs.soundFeedbackEnabled
        gridView.updateGlassStyle(prefs.glassStyle)
        loadedHistoryPanel?.updateGlassStyle(prefs.glassStyle)
        loadedQuickMenuPanel?.updateGlassStyle(prefs.glassStyle)
        loadedCandidateDropdownPanel?.updateGlassStyle(prefs.glassStyle)
        gridView.updateGestureModes(
            swipeUpEnabled: prefs.swipeUpSymbolEnabled,
            glideEnabled: prefs.glideTypingEnabled
        )
        toolbarView.updatePinyinDisplayMode(prefs.pinyinDisplayMode)
        toolbarView.updateToolbarActions(prefs.toolbarActions)
        toolbarView.updateChineseScript(session?.imeConfig.chinese_script ?? startupPreferences.imeConfig.chinese_script)
        toolbarView.updateFeedbackStates(
            hapticEnabled: prefs.hapticFeedbackEnabled,
            soundEnabled: prefs.soundFeedbackEnabled
        )
        let ctx = session?.currentContext ?? TactImeContext()
        let all = (!ctx.preedit.isEmpty ? session?.allCandidates(limit: activePanel == .candidates ? 120 : 24) : nil)
        toolbarView.updateContext(ctx, allCandidates: all)
        let status = session?.statusSnapshot ?? startupPreferences.statusSnapshot
        toolbarView.updateStatusBadge(status.keyboardBadgeText)
        if timed {
            logStartup("  refresh.context+toolbar=\(StartupDiagnostics.ms(since: step))ms")
            step = CFAbsoluteTimeGetCurrent()
        }
        gridView.configure(
            layer: session?.layer ?? .letters,
            shift: session?.shiftState ?? .off,
            isChinese: ctx.isChinese,
            needsGlobeKey: globeKeyRequirement,
            returnKeyType: currentReturnKeyType
        )
        if activePanel == .quickMenu {
            refreshQuickMenuState()
        }
        if timed {
            logStartup("  refresh.grid=\(StartupDiagnostics.ms(since: step))ms")
        }
    }

    // Startup diagnostics only: brackets UIKit's first layout pass of the keyboard view.
    private var layoutPassStartedAt: CFAbsoluteTime?
    private var loggedFirstLayout = false

    public override func viewWillLayoutSubviews() {
        super.viewWillLayoutSubviews()
        if !loggedFirstLayout, StartupDiagnostics.isEnabled {
            layoutPassStartedAt = CFAbsoluteTimeGetCurrent()
            logStartup("layout pass begins")
        }
    }

    public override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        if !loggedFirstLayout, let started = layoutPassStartedAt {
            logStartup("root layout (constraints + root layoutSubviews)=\(StartupDiagnostics.ms(since: started))ms")
            if view.bounds.width > 0 {
                loggedFirstLayout = true
            }
        }
    }

    private func setActivePanel(_ panel: ActivePanel) {
        if panel == .history && historyPanelView.superview == nil {
            embedPanelView(historyPanelView)
        }
        if panel == .quickMenu && quickMenuPanelView.superview == nil {
            embedPanelView(quickMenuPanelView)
        }
        if panel == .candidates && candidateDropdownPanelView.superview == nil {
            embedPanelView(candidateDropdownPanelView)
        }

        activePanel = panel
        gridView.isHidden = panel != .keyboard
        if let history = loadedHistoryPanel, history.superview != nil {
            history.isHidden = panel != .history
        }
        if let quickMenu = loadedQuickMenuPanel, quickMenu.superview != nil {
            quickMenu.isHidden = panel != .quickMenu
        }
        if let dropdown = loadedCandidateDropdownPanel, dropdown.superview != nil {
            dropdown.isHidden = panel != .candidates
        }

        toolbarView.updateHistoryActive(panel == .history)
        toolbarView.updateMenuActive(panel == .quickMenu)
        toolbarView.updateCandidateDropdownExpanded(panel == .candidates)

        switch panel {
        case .keyboard:
            break
        case .history:
            let items = sessionController.loadDecryptedClipboardHistory()
            historyPanelView.updateEntries(items, badge: sessionController.statusSnapshot.keyboardBadgeText)
        case .quickMenu:
            refreshQuickMenuState()
        case .candidates:
            candidateDropdownPanelView.updateCandidates(sessionController.allCandidates(limit: 120))
        }
    }

    private func embedPanelView(_ panelView: UIView) {
        let bodyHost = chromeView.hostContentView
        bodyHost.addSubview(panelView)
        NSLayoutConstraint.activate([
            panelView.topAnchor.constraint(equalTo: chromeView.topBarContainer.bottomAnchor, constant: 6),
            panelView.leadingAnchor.constraint(equalTo: bodyHost.leadingAnchor),
            panelView.trailingAnchor.constraint(equalTo: bodyHost.trailingAnchor),
            panelView.bottomAnchor.constraint(equalTo: bodyHost.bottomAnchor, constant: -4),
        ])
    }

    private func refreshQuickMenuState() {
        quickMenuPanelView.updateState(
            settings: sessionController.settings,
            imeConfig: sessionController.imeConfig,
            isChinese: sessionController.currentContext.isChinese,
            badge: sessionController.statusSnapshot.keyboardBadgeText
        )
    }

    private func openHostAppSettings() {
        guard sessionController.hostProxy?.hasFullAccess ?? false else {
            setActivePanel(.quickMenu)
            toolbarView.showToast("请开启「允许完全访问」以跳转主 App")
            return
        }
        let dispatched = TactOpenURLFromResponder(self, TactAppGroup.settingsDeepLinkURL) { [weak self] success in
            guard !success else { return }
            Task { @MainActor [weak self] in
                self?.setActivePanel(.quickMenu)
                self?.toolbarView.showToast("无法自动跳转，请从主屏幕打开 TactInput")
            }
        }
        if !dispatched {
            setActivePanel(.quickMenu)
            toolbarView.showToast("请从主屏幕打开 TactInput 设置")
        }
    }
}

// MARK: - KeyboardSessionDelegate

extension KeyboardViewController: KeyboardSessionDelegate {
    public func sessionDidUpdateContext(_ context: TactImeContext) {
        let all = !context.preedit.isEmpty
            ? sessionController.allCandidates(limit: activePanel == .candidates ? 120 : 24)
            : []
        toolbarView.updateContext(context, allCandidates: all)
        if activePanel == .candidates {
            if context.preedit.isEmpty {
                setActivePanel(.keyboard)
            } else {
                candidateDropdownPanelView.updateCandidates(all)
            }
        }
        gridView.configure(
            layer: sessionController.layer,
            shift: sessionController.shiftState,
            isChinese: context.isChinese,
            needsGlobeKey: globeKeyRequirement,
            returnKeyType: currentReturnKeyType
        )
        if activePanel == .quickMenu {
            refreshQuickMenuState()
        }
    }

    public func sessionDidUpdateGlideTrail(keys: [String]) {
        gridView.updateGlideTrail(active: !keys.isEmpty)
    }

    public func sessionDidUpdateLayer(_ layer: KeyboardLayer, shift: KeyboardShiftState) {
        gridView.configure(
            layer: layer,
            shift: shift,
            isChinese: sessionController.currentContext.isChinese,
            needsGlobeKey: globeKeyRequirement,
            returnKeyType: currentReturnKeyType
        )
    }

    public func sessionDidShowToast(_ message: String) {
        toolbarView.showToast(message)
    }

    public func sessionDidUpdateStatusBadge(_ badge: String) {
        toolbarView.updateStatusBadge(badge)
        if activePanel == .quickMenu {
            refreshQuickMenuState()
        }
    }

    public func sessionDidReloadClipboardHistory(_ items: [ClipboardHistoryItem]) {
        if activePanel == .history {
            historyPanelView.updateEntries(items, badge: sessionController.statusSnapshot.keyboardBadgeText)
        }
    }
}

// MARK: - CandidateToolbarDelegate

extension KeyboardViewController: CandidateToolbarDelegate {
    public func toolbarDidTapMenu() {
        setActivePanel(activePanel == .quickMenu ? .keyboard : .quickMenu)
    }

    public func toolbarDidTapSettings() {
        openHostAppSettings()
    }

    public func toolbarDidTapToggleHaptic() {
        let next = !sessionController.settings.hapticFeedbackEnabled
        sessionController.setHapticFeedbackEnabled(next)
        applySessionPreferencesToChrome(sessionController.settings)
        if activePanel == .quickMenu { refreshQuickMenuState() }
        toolbarView.showToast(next ? "按键振动已开启" : "按键振动已关闭")
    }

    public func toolbarDidTapToggleSound() {
        let next = !sessionController.settings.soundFeedbackEnabled
        sessionController.setSoundFeedbackEnabled(next)
        applySessionPreferencesToChrome(sessionController.settings)
        if activePanel == .quickMenu { refreshQuickMenuState() }
        toolbarView.showToast(next ? "按键音效已开启" : "按键音效已关闭")
    }

    public func toolbarDidTapDismissKeyboard() {
        dismissKeyboard()
    }

    public func toolbarDidTapPullClipboard() {
        sessionController.pullLatestEncryptedClipboard()
    }

    public func toolbarDidTapPushClipboard() {
        sessionController.pushCurrentPasteboardToOutbox()
    }

    public func toolbarDidTapToggleHistory() {
        setActivePanel(activePanel == .history ? .keyboard : .history)
    }

    public func toolbarDidTapToggleLanguage() {
        sessionController.toggleLanguageMode()
    }

    public func toolbarDidTapToggleScript() {
        let next = sessionController.toggleChineseScriptMode()
        toolbarView.updateChineseScript(next)
        if activePanel == .quickMenu { refreshQuickMenuState() }
        toolbarView.showToast("已切换：\(next.label)")
    }

    public func toolbarDidSelectCandidate(at index: Int) {
        sessionController.selectCandidateGlobal(at: index)
    }

    public func toolbarDidLongPressCandidate(at index: Int) {
        if let deleted = sessionController.removeLearnedCandidate(atGlobalIndex: index) {
            toolbarView.showToast("已删除自造词「\(deleted)」")
        } else {
            toolbarView.showToast("系统词条无法删除")
        }
    }

    public func toolbarDidTapToggleCandidateDropdown() {
        if activePanel == .candidates {
            setActivePanel(.keyboard)
        } else if !sessionController.currentContext.preedit.isEmpty {
            setActivePanel(.candidates)
        }
    }
}

// MARK: - CandidateDropdownPanelDelegate

extension KeyboardViewController: CandidateDropdownPanelDelegate {
    public func candidateDropdownDidSelectCandidate(at globalIndex: Int) {
        sessionController.selectCandidateGlobal(at: globalIndex)
    }

    public func candidateDropdownDidLongPressCandidate(at globalIndex: Int) {
        if let deleted = sessionController.removeLearnedCandidate(atGlobalIndex: globalIndex) {
            toolbarView.showToast("已删除自造词「\(deleted)」")
        } else {
            toolbarView.showToast("系统词条无法删除")
        }
    }

    public func candidateDropdownDidTapBackspace() {
        sessionController.playTouchDownFeedback(.delete)
        sessionController.handleBackspace()
    }

    public func candidateDropdownDidTapCollapse() {
        setActivePanel(.keyboard)
    }
}

// MARK: - QuickMenuPanelDelegate

extension KeyboardViewController: QuickMenuPanelDelegate {
    public func quickMenuDidTapToggleHaptic() {
        toolbarDidTapToggleHaptic()
    }

    public func quickMenuDidTapCycleHapticStrength() {
        let next = sessionController.cycleHapticStrength()
        applySessionPreferencesToChrome(sessionController.settings)
        if activePanel == .quickMenu { refreshQuickMenuState() }
        toolbarView.showToast("振动档位：\(next.label)")
    }

    public func quickMenuDidTapToggleSound() {
        toolbarDidTapToggleSound()
    }

    public func quickMenuDidTapTogglePinyinDisplayMode() {
        let next: PinyinDisplayMode = sessionController.settings.pinyinDisplayMode == .aboveCandidates
            ? .inlineInInputBox
            : .aboveCandidates
        sessionController.setPinyinDisplayMode(next)
        applySessionPreferencesToChrome(sessionController.settings)
        if activePanel == .quickMenu { refreshQuickMenuState() }
        toolbarView.showToast("拼音显示：\(next.label)")
    }

    public func quickMenuDidTapToggleChineseScript() {
        let next = sessionController.toggleChineseScriptMode()
        toolbarView.updateChineseScript(next)
        if activePanel == .quickMenu { refreshQuickMenuState() }
        toolbarView.showToast("简繁输出：\(next.label)")
    }

    public func quickMenuDidTapToggleFuzzy() {
        let next = !sessionController.imeConfig.fuzzy.enabled
        sessionController.setFuzzyPinyinEnabled(next)
        refreshQuickMenuState()
        toolbarView.showToast(next ? "模糊音已开启" : "模糊音已关闭")
    }

    public func quickMenuDidTapOpenClipboard() {
        setActivePanel(.history)
    }

    public func quickMenuDidTapOpenAppSettings() {
        openHostAppSettings()
    }

    public func quickMenuDidTapClose() {
        setActivePanel(.keyboard)
    }
}

// MARK: - KeyboardGridDelegate

extension KeyboardViewController: KeyboardGridDelegate {
    public func gridDidBeginKeyPress(_ kind: KeyboardPressFeedbackKind) {
        sessionController.playTouchDownFeedback(kind)
    }

    public func gridDidProcessTouch(normalizedPoint: CGPoint, timestampMs: UInt64, phase: TactTouchPhase) {
        sessionController.processLetterGridTouch(normalizedPoint: normalizedPoint, timestampMs: timestampMs, phase: phase)
    }

    public func gridDidTapDirectKey(_ text: String) {
        sessionController.handleCharacterInput(text)
    }

    public func gridDidTapShift() {
        sessionController.handleShiftTap()
    }

    public func gridDidTapBackspace() {
        sessionController.handleBackspace()
    }

    public func gridDidTapLayerSwitch(_ layer: KeyboardLayer) {
        sessionController.switchLayer(to: layer)
    }

    public func gridDidTapToggleLanguage() {
        sessionController.toggleLanguageMode()
    }

    public func gridDidTapReturn() {
        sessionController.handleReturnKey()
    }

    public func gridDidTapGlobe() {
        advanceToNextInputMode()
    }

    public func gridDidRequestLoupe(frameInGrid: CGRect, primary: String, swipeSymbol: String?, swipeHighlighted: Bool) {
        let converted = gridView.convert(frameInGrid, to: chromeView)
        chromeView.showKeyLoupe(
            above: converted,
            primary: primary,
            swipeSymbol: swipeSymbol,
            swipeHighlighted: swipeHighlighted
        )
    }

    public func gridDidHideLoupe() {
        chromeView.hideKeyLoupe()
    }

    public func gridDidUpdateSwipeVariantPopup(anchorFrameInGrid: CGRect, variants: [String], selectedIndex: Int, alignRight: Bool) -> CGRect {
        let anchorInChrome = gridView.convert(anchorFrameInGrid, to: chromeView)
        let popupInChrome = chromeView.showSwipeVariantPopup(
            above: anchorInChrome,
            variants: variants,
            selectedIndex: selectedIndex,
            alignRight: alignRight
        )
        return chromeView.convert(popupInChrome, to: gridView)
    }

    public func gridDidChangeSwipeVariantSelection() {
        sessionController.playSelectionTick()
    }

    public func gridDidSelectSwipeVariant(_ symbol: String) {
        chromeView.hideSwipeVariantPopup()
        sessionController.handleSwipeVariantSymbol(symbol)
    }
}

// MARK: - ClipboardHistoryPanelDelegate

extension KeyboardViewController: ClipboardHistoryPanelDelegate {
    public func historyPanelDidSelectEntry(_ entry: ClipboardHistoryItem) {
        sessionController.insertHistoryEntry(entry)
        setActivePanel(.keyboard)
    }

    public func historyPanelDidTapRefresh() {
        let items = sessionController.loadDecryptedClipboardHistory()
        historyPanelView.updateEntries(items, badge: sessionController.statusSnapshot.keyboardBadgeText)
    }

    public func historyPanelDidTapPushClipboard() {
        sessionController.pushCurrentPasteboardToOutbox()
        historyPanelDidTapRefresh()
    }

    public func historyPanelDidTapClose() {
        setActivePanel(.keyboard)
    }
}
