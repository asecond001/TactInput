import UIKit

/// Pure UIKit Keyboard Extension root controller (`UIInputViewController`).
///
/// Enforces:
/// - Zero `SwiftUI` and zero networking (`RequestsOpenAccess = NO` retains 100% typing).
/// - Native iOS 26 Liquid Glass chassis + capsule toolbar + single reused key-press loupe.
/// - Read-only `mmap` RIME/Pinyin dictionary & `< 35 MB` physical memory footprint.
public final class KeyboardViewController: UIInputViewController {
    public let sessionController: KeyboardSessionController
    public let chromeView: LiquidGlassKeyboardChrome
    public let toolbarView: CandidateToolbarView
    public let gridView: KeyboardGridView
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
        let started = CFAbsoluteTimeGetCurrent()
        self.sessionController = KeyboardSessionController()
        let sessionReady = CFAbsoluteTimeGetCurrent()
        self.chromeView = LiquidGlassKeyboardChrome(style: sessionController.settings.glassStyle)
        let chromeReady = CFAbsoluteTimeGetCurrent()
        self.toolbarView = CandidateToolbarView()
        let toolbarReady = CFAbsoluteTimeGetCurrent()
        self.gridView = KeyboardGridView()
        let gridReady = CFAbsoluteTimeGetCurrent()
        super.init(nibName: nibNameOrNil, bundle: nibBundleOrNil)
        let proxy = TextDocumentHostProxy(controller: self)
        self.documentHostProxy = proxy
        self.sessionController.hostProxy = proxy
        if ProcessInfo.processInfo.environment["TACT_STARTUP_DIAGNOSTICS"] == "1" {
            print("Keyboard init: session=\((sessionReady - started) * 1000)ms chrome=\((chromeReady - sessionReady) * 1000)ms toolbar=\((toolbarReady - chromeReady) * 1000)ms grid=\((gridReady - toolbarReady) * 1000)ms controller=\((CFAbsoluteTimeGetCurrent() - gridReady) * 1000)ms")
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    public override func viewDidLoad() {
        super.viewDidLoad()
        view.isOpaque = false
        view.backgroundColor = .clear

        setupLayout()
        wireDelegates()
        registerDarwinObservers()
        refreshAllUI()
    }

    public override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        sessionController.reloadSettingsFromAppGroup()
        chromeView.updateGlassStyle(sessionController.settings.glassStyle)
        refreshAllUI()
    }

    public override func textDidChange(_ textInput: UITextInput?) {
        super.textDidChange(textInput)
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
        let ctx = sessionController.currentContext
        toolbarView.updateContext(ctx)
        toolbarView.updateStatusBadge(sessionController.statusSnapshot.keyboardBadgeText)
        gridView.configure(
            layer: sessionController.layer,
            shift: sessionController.shiftState,
            isChinese: ctx.isChinese,
            needsGlobeKey: needsInputModeSwitchKey
        )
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
