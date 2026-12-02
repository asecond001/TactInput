import UIKit

/// Pure UIKit Keyboard Extension root controller (`UIInputViewController`).
///
/// Enforces:
/// - Zero `SwiftUI` and zero networking (`RequestsOpenAccess = NO` retains 100% typing).
/// - Native iOS 26 Liquid Glass chassis + capsule toolbar + single reused key-press loupe.
/// - Read-only `mmap` RIME/Pinyin dictionary & `< 35 MB` physical memory footprint.
///
/// Cold start: `init` only starts the background App Group + FFI session `KeyboardStartupTask`
/// and returns; SF Symbols are decoded after the first frame. Views and the session are created lazily
/// on first use — normally in `viewDidLoad` — by which time that work has overlapped with
/// `UIInputViewController`'s own setup instead of running serially in front of it.
public final class KeyboardViewController: UIInputViewController {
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
    public private(set) lazy var sessionController: KeyboardSessionController = makeSessionController()
    public private(set) lazy var chromeView: LiquidGlassKeyboardChrome = makeChromeView()
    public private(set) lazy var toolbarView: CandidateToolbarView = makeToolbarView()
    public private(set) lazy var gridView: KeyboardGridView = makeGridView()

    @inline(never)
    private func makeSessionController() -> KeyboardSessionController {
        let waitStarted = CFAbsoluteTimeGetCurrent()
        let session = KeyboardSessionController(bootstrap: sessionStartup.wait())
        let proxy = TextDocumentHostProxy(controller: self)
        documentHostProxy = proxy
        session.hostProxy = proxy
        logStartup("session wait=\(StartupDiagnostics.ms(since: waitStarted))ms")
        return session
    }

    @inline(never)
    private func makeChromeView() -> LiquidGlassKeyboardChrome {
        let started = CFAbsoluteTimeGetCurrent()
        let chrome = LiquidGlassKeyboardChrome(style: sessionController.settings.glassStyle)
        logStartup("chrome=\(StartupDiagnostics.ms(since: started))ms")
        return chrome
    }

    @inline(never)
    private func makeToolbarView() -> CandidateToolbarView {
        let started = CFAbsoluteTimeGetCurrent()
        // Never wait for SF Symbols here: the catalog load alone exceeds the cold-start budget.
        let toolbar = CandidateToolbarView(symbols: symbolStartup?.peek() ?? .empty)
        logStartup("toolbar=\(StartupDiagnostics.ms(since: started))ms")
        return toolbar
    }

    @inline(never)
    private func makeGridView() -> KeyboardGridView {
        let started = CFAbsoluteTimeGetCurrent()
        let grid = KeyboardGridView(symbols: symbolStartup?.peek() ?? .empty)
        logStartup("grid=\(StartupDiagnostics.ms(since: started))ms")
        return grid
    }

    public private(set) lazy var historyPanelView: ClipboardHistoryPanelView = {
        let panel = ClipboardHistoryPanelView()
        panel.delegate = self
        return panel
    }()

    private let darwinBridge = DarwinNotificationBridge()
    private var documentHostProxy: TextDocumentHostProxy?
    private var showingHistory = false
    private var heightConstraint: NSLayoutConstraint?

    public override init(nibName nibNameOrNil: String?, bundle nibBundleOrNil: Bundle?) {
        let initStartedAt = CFAbsoluteTimeGetCurrent()
        self.initStartedAt = initStartedAt
        self.sessionStartup = KeyboardStartupTask {
            let started = CFAbsoluteTimeGetCurrent()
            let bootstrap = KeyboardSessionBootstrap.load()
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

        // Build symbol-only views first so background session loading gets the most
        // time to finish before chromeView (which needs settings) waits on it.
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
            // Cheap and idempotent: picks up the host's final globe-key requirement.
            refreshAllUI()
            return
        }
        sessionController.reloadSettingsFromAppGroup()
        chromeView.updateGlassStyle(sessionController.settings.glassStyle)
        refreshAllUI()
    }

    public override func textDidChange(_ textInput: UITextInput?) {
        super.textDidChange(textInput)
        guard isViewLoaded else { return }
        gridView.configure(
            layer: sessionController.layer,
            shift: sessionController.shiftState,
            isChinese: sessionController.currentContext.isChinese,
            needsGlobeKey: needsInputModeSwitchKey
        )
    }

    public override func didReceiveMemoryWarning() {
        super.didReceiveMemoryWarning()
        sessionController.resetComposition()
        if showingHistory {
            historyPanelView.updateEntries([], badge: sessionController.statusSnapshot.keyboardBadgeText)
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

        let desiredHeight: CGFloat = 268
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
            gridView.topAnchor.constraint(equalTo: chromeView.topBarContainer.bottomAnchor, constant: 4),
            gridView.leadingAnchor.constraint(equalTo: bodyHost.leadingAnchor),
            gridView.trailingAnchor.constraint(equalTo: bodyHost.trailingAnchor),
            gridView.bottomAnchor.constraint(equalTo: bodyHost.bottomAnchor, constant: -4),

        ])
    }

    private func wireDelegates() {
        sessionController.delegate = self
        toolbarView.delegate = self
        gridView.delegate = self
    }

    private func registerDarwinObservers() {
        darwinBridge.observe(TactDarwinNotification.settingsUpdated) { [weak self] in
            guard let self else { return }
            self.sessionController.reloadSettingsFromAppGroup()
            self.chromeView.updateGlassStyle(self.sessionController.settings.glassStyle)
        }
        darwinBridge.observe(TactDarwinNotification.statusUpdated) { [weak self] in
            self?.sessionController.refreshStatusFromAppGroup()
        }
        darwinBridge.observe(TactDarwinNotification.clipboardUpdated) { [weak self] in
            guard let self else { return }
            self.sessionController.refreshStatusFromAppGroup()
            if self.showingHistory {
                let items = self.sessionController.loadDecryptedClipboardHistory()
                self.historyPanelView.updateEntries(items, badge: self.sessionController.statusSnapshot.keyboardBadgeText)
            }
        }
    }

    private func refreshAllUI() {
        let timed = !hasAppeared && StartupDiagnostics.isEnabled
        var step = CFAbsoluteTimeGetCurrent()
        let ctx = sessionController.currentContext
        toolbarView.updateContext(ctx)
        toolbarView.updateStatusBadge(sessionController.statusSnapshot.keyboardBadgeText)
        if timed {
            logStartup("  refresh.context+toolbar=\(StartupDiagnostics.ms(since: step))ms")
            step = CFAbsoluteTimeGetCurrent()
        }
        gridView.configure(
            layer: sessionController.layer,
            shift: sessionController.shiftState,
            isChinese: ctx.isChinese,
            needsGlobeKey: needsInputModeSwitchKey
        )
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

    private func setHistoryVisible(_ visible: Bool) {
        guard visible || showingHistory else { return }
        if visible && historyPanelView.superview == nil {
            let bodyHost = chromeView.hostContentView
            bodyHost.addSubview(historyPanelView)
            NSLayoutConstraint.activate([
                historyPanelView.topAnchor.constraint(equalTo: chromeView.topBarContainer.bottomAnchor, constant: 4),
                historyPanelView.leadingAnchor.constraint(equalTo: bodyHost.leadingAnchor),
                historyPanelView.trailingAnchor.constraint(equalTo: bodyHost.trailingAnchor),
                historyPanelView.bottomAnchor.constraint(equalTo: bodyHost.bottomAnchor, constant: -4),
            ])
        }
        showingHistory = visible
        gridView.isHidden = visible
        historyPanelView.isHidden = !visible
        toolbarView.updateHistoryActive(visible)
        if visible {
            let items = sessionController.loadDecryptedClipboardHistory()
            historyPanelView.updateEntries(items, badge: sessionController.statusSnapshot.keyboardBadgeText)
        }
    }
}

// MARK: - KeyboardSessionDelegate

extension KeyboardViewController: KeyboardSessionDelegate {
    public func sessionDidUpdateContext(_ context: TactImeContext) {
        toolbarView.updateContext(context)
        gridView.configure(
            layer: sessionController.layer,
            shift: sessionController.shiftState,
            isChinese: context.isChinese,
            needsGlobeKey: needsInputModeSwitchKey
        )
    }

    public func sessionDidUpdateGlideTrail(keys: [String]) {
        gridView.updateGlideTrail(active: !keys.isEmpty)
    }

    public func sessionDidUpdateLayer(_ layer: KeyboardLayer, shift: KeyboardShiftState) {
        gridView.configure(
            layer: layer,
            shift: shift,
            isChinese: sessionController.currentContext.isChinese,
            needsGlobeKey: needsInputModeSwitchKey
        )
    }

    public func sessionDidShowToast(_ message: String) {
        toolbarView.showToast(message)
    }

    public func sessionDidUpdateStatusBadge(_ badge: String) {
        toolbarView.updateStatusBadge(badge)
    }

    public func sessionDidReloadClipboardHistory(_ items: [ClipboardHistoryItem]) {
        if showingHistory {
            historyPanelView.updateEntries(items, badge: sessionController.statusSnapshot.keyboardBadgeText)
        }
    }
}

// MARK: - CandidateToolbarDelegate

extension KeyboardViewController: CandidateToolbarDelegate {
    public func toolbarDidTapPullClipboard() {
        sessionController.pullLatestEncryptedClipboard()
    }

    public func toolbarDidTapPushClipboard() {
        sessionController.pushCurrentPasteboardToOutbox()
    }

    public func toolbarDidTapToggleHistory() {
        setHistoryVisible(!showingHistory)
    }

    public func toolbarDidTapToggleLanguage() {
        sessionController.toggleLanguageMode()
    }

    public func toolbarDidSelectCandidate(at index: Int) {
        sessionController.selectCandidate(at: index)
    }

    public func toolbarDidTapPrevPage() {
        sessionController.prevCandidatePage()
    }

    public func toolbarDidTapNextPage() {
        sessionController.nextCandidatePage()
    }
}

// MARK: - KeyboardGridDelegate

extension KeyboardViewController: KeyboardGridDelegate {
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
}

// MARK: - ClipboardHistoryPanelDelegate

extension KeyboardViewController: ClipboardHistoryPanelDelegate {
    public func historyPanelDidSelectEntry(_ entry: ClipboardHistoryItem) {
        sessionController.insertHistoryEntry(entry)
        setHistoryVisible(false)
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
        setHistoryVisible(false)
    }
}
