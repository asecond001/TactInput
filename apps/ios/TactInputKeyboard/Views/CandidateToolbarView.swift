import UIKit

@MainActor public protocol CandidateToolbarDelegate: AnyObject {
    func toolbarDidTapPullClipboard()
    func toolbarDidTapPushClipboard()
    func toolbarDidTapToggleHistory()
    func toolbarDidTapToggleLanguage()
    func toolbarDidSelectCandidate(at index: Int)
    func toolbarDidTapPrevPage()
    func toolbarDidTapNextPage()
}

/// Top 42pt Liquid Glass toolbar / composing candidate bar.
///
/// Cold start only builds the idle bar (4 glass buttons). The composing bar — 9 candidate
/// pills plus paging buttons — is created the first time a preedit appears, so it no longer
/// sits on the keyboard's first-frame path.
public final class CandidateToolbarView: UIView {
    public weak var delegate: CandidateToolbarDelegate?

    private var symbols: KeyboardSymbolImages
    private let idleStack = UIStackView()
    private let statusPill = UILabel()
    private let pullButton: UIButton
    private let pushButton: UIButton
    private let historyButton: UIButton
    private let langButton: UIButton

    private var composingBar: ComposingBar?

    private enum GlassUpgrade {
        case pending
        case regularDone
        case done
    }
    private var glassUpgrade: GlassUpgrade = .pending

    private let toastLabel = UILabel()
    private var toastResetWorkItem: DispatchWorkItem?
    private var currentIsChinese = true

    /// Lazily built candidate/paging row; see `ensureComposingBar()`.
    private struct ComposingBar {
        let container: UIView
        let preeditPill: UILabel
        let candidatesScroll: UIScrollView
        let candidateButtons: [UIButton]
        let prevPageButton: UIButton
        let nextPageButton: UIButton
    }

    /// Cold start passes `.empty`: the buttons show text only and gain their icons in
    /// `applySymbols(_:)`, so construction never waits for the SF Symbols catalog.
    public init(symbols: KeyboardSymbolImages = .empty) {
        let timer = StepTimer()
        self.symbols = symbols
        // Labelled buttons need no placeholder glyph; the icon is decoration that arrives later.
        // Classic configurations for the first frame; `upgradeGlassStep()` swaps in Liquid
        // Glass afterwards, since the first glass configurations cost ~180 ms to set up.
        self.pullButton = TactGlassUIKitFactory.makeLightweightButton(title: "拉取", image: symbols[.pull], pointSize: 12)
        timer.mark("first button")
        self.pushButton = TactGlassUIKitFactory.makeLightweightButton(title: "推送", image: symbols[.push], pointSize: 12)
        self.historyButton = TactGlassUIKitFactory.makeLightweightButton(title: "剪贴板", image: symbols[.clipboard], pointSize: 12)
        timer.mark("2 more buttons")
        self.langButton = TactGlassUIKitFactory.makeLightweightButton(title: "中", prominent: true, tint: UIColor.systemBlue.withAlphaComponent(0.82), pointSize: 13)
        timer.mark("prominent button")
        super.init(frame: .zero)
        timer.mark("UIView init")
        setupViews()
        timer.mark("setupViews")
    }

    /// Prints per-step toolbar construction cost when `TACT_STARTUP_DIAGNOSTICS=1`.
    /// Logging is asynchronous, and the next step's clock starts after it returns, so a slow
    /// log write is never attributed to the following step.
    private final class StepTimer {
        private let enabled = StartupDiagnostics.isEnabled
        private var last = CFAbsoluteTimeGetCurrent()

        func mark(_ step: String) {
            guard enabled else { return }
            let now = CFAbsoluteTimeGetCurrent()
            StartupDiagnostics.log("  toolbar.\(step)=\(StartupDiagnostics.ms(since: last, until: now))ms")
            last = CFAbsoluteTimeGetCurrent()
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func setupViews() {
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear

        // Idle mode toolbar
        idleStack.translatesAutoresizingMaskIntoConstraints = false
        idleStack.axis = .horizontal
        idleStack.alignment = .center
        idleStack.spacing = 6

        statusPill.translatesAutoresizingMaskIntoConstraints = false
        statusPill.font = .systemFont(ofSize: 11, weight: .semibold)
        statusPill.textColor = .secondaryLabel
        statusPill.text = "离线模式"
        statusPill.lineBreakMode = .byTruncatingTail
        statusPill.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        pullButton.addTarget(self, action: #selector(onPull), for: .touchUpInside)
        pushButton.addTarget(self, action: #selector(onPush), for: .touchUpInside)
        historyButton.addTarget(self, action: #selector(onHistory), for: .touchUpInside)
        langButton.addTarget(self, action: #selector(onToggleLang), for: .touchUpInside)

        let spacer = UIView()
        spacer.translatesAutoresizingMaskIntoConstraints = false
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)

        idleStack.addArrangedSubview(statusPill)
        idleStack.addArrangedSubview(spacer)
        idleStack.addArrangedSubview(pullButton)
        idleStack.addArrangedSubview(pushButton)
        idleStack.addArrangedSubview(historyButton)
        idleStack.addArrangedSubview(langButton)

        addSubview(idleStack)
        NSLayoutConstraint.activate([
            idleStack.topAnchor.constraint(equalTo: topAnchor),
            idleStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            idleStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            idleStack.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        // Transient toast banner
        toastLabel.translatesAutoresizingMaskIntoConstraints = false
        toastLabel.font = .systemFont(ofSize: 12, weight: .semibold)
        toastLabel.textColor = .white
        toastLabel.backgroundColor = UIColor.label.withAlphaComponent(0.84)
        toastLabel.textAlignment = .center
        toastLabel.layer.cornerRadius = 14
        toastLabel.layer.masksToBounds = true
        toastLabel.isHidden = true
        addSubview(toastLabel)
        NSLayoutConstraint.activate([
            toastLabel.centerXAnchor.constraint(equalTo: centerXAnchor),
            toastLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            toastLabel.heightAnchor.constraint(equalToConstant: 28),
            toastLabel.widthAnchor.constraint(greaterThanOrEqualToConstant: 140),
        ])
    }

    private func ensureComposingBar() -> ComposingBar {
        if let composingBar { return composingBar }

        let container = UIView()
        container.translatesAutoresizingMaskIntoConstraints = false
        container.isHidden = true

        let preeditPill = UILabel()
        preeditPill.translatesAutoresizingMaskIntoConstraints = false
        preeditPill.font = .monospacedSystemFont(ofSize: 12, weight: .semibold)
        preeditPill.textColor = .systemBlue
        preeditPill.backgroundColor = UIColor.systemBlue.withAlphaComponent(0.12)
        preeditPill.layer.cornerRadius = 10
        preeditPill.layer.masksToBounds = true
        preeditPill.textAlignment = .center

        let candidatesScroll = UIScrollView()
        candidatesScroll.translatesAutoresizingMaskIntoConstraints = false
        candidatesScroll.showsHorizontalScrollIndicator = false

        let candidatesStack = UIStackView()
        candidatesStack.translatesAutoresizingMaskIntoConstraints = false
        candidatesStack.axis = .horizontal
        candidatesStack.alignment = .center
        candidatesStack.spacing = 6

        candidatesScroll.addSubview(candidatesStack)
        NSLayoutConstraint.activate([
            candidatesStack.topAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.topAnchor),
            candidatesStack.bottomAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.bottomAnchor),
            candidatesStack.leadingAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.leadingAnchor),
            candidatesStack.trailingAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.trailingAnchor),
            candidatesStack.heightAnchor.constraint(equalTo: candidatesScroll.frameLayoutGuide.heightAnchor),
        ])

        // 9 reusable candidate pills, allocated once per session on first composition.
        var candidateButtons: [UIButton] = []
        for idx in 0..<9 {
            let btn = makeButton(title: "", pointSize: 15)
            btn.tag = idx
            btn.isHidden = true
            btn.addTarget(self, action: #selector(onCandidateTap(_:)), for: .touchUpInside)
            candidateButtons.append(btn)
            candidatesStack.addArrangedSubview(btn)
        }

        let prevPageButton = makeIconButton(.prevPage)
        let nextPageButton = makeIconButton(.nextPage)
        prevPageButton.addTarget(self, action: #selector(onPrevPage), for: .touchUpInside)
        nextPageButton.addTarget(self, action: #selector(onNextPage), for: .touchUpInside)

        container.addSubview(preeditPill)
        container.addSubview(candidatesScroll)
        container.addSubview(prevPageButton)
        container.addSubview(nextPageButton)

        NSLayoutConstraint.activate([
            preeditPill.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 4),
            preeditPill.centerYAnchor.constraint(equalTo: container.centerYAnchor),
            preeditPill.heightAnchor.constraint(equalToConstant: 26),
            preeditPill.widthAnchor.constraint(greaterThanOrEqualToConstant: 44),

            candidatesScroll.leadingAnchor.constraint(equalTo: preeditPill.trailingAnchor, constant: 6),
            candidatesScroll.topAnchor.constraint(equalTo: container.topAnchor),
            candidatesScroll.bottomAnchor.constraint(equalTo: container.bottomAnchor),
            candidatesScroll.trailingAnchor.constraint(equalTo: prevPageButton.leadingAnchor, constant: -4),

            prevPageButton.centerYAnchor.constraint(equalTo: container.centerYAnchor),
            prevPageButton.trailingAnchor.constraint(equalTo: nextPageButton.leadingAnchor, constant: -4),
            prevPageButton.widthAnchor.constraint(equalToConstant: 30),

            nextPageButton.centerYAnchor.constraint(equalTo: container.centerYAnchor),
            nextPageButton.trailingAnchor.constraint(equalTo: container.trailingAnchor, constant: -4),
            nextPageButton.widthAnchor.constraint(equalToConstant: 30),
        ])

        // Keep the toast above the bar, matching the original subview order.
        insertSubview(container, belowSubview: toastLabel)
        NSLayoutConstraint.activate([
            container.topAnchor.constraint(equalTo: topAnchor),
            container.leadingAnchor.constraint(equalTo: leadingAnchor),
            container.trailingAnchor.constraint(equalTo: trailingAnchor),
            container.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        let bar = ComposingBar(
            container: container,
            preeditPill: preeditPill,
            candidatesScroll: candidatesScroll,
            candidateButtons: candidateButtons,
            prevPageButton: prevPageButton,
            nextPageButton: nextPageButton
        )
        composingBar = bar
        return bar
    }

    /// Regular (non-prominent) composing-bar button: glass once the upgrade has warmed it up.
    private func makeButton(title: String?, image: UIImage? = nil, pointSize: CGFloat) -> UIButton {
        if glassUpgrade == .pending {
            return TactGlassUIKitFactory.makeLightweightButton(title: title, image: image, pointSize: pointSize)
        }
        return TactGlassUIKitFactory.makeGlassButton(title: title, image: image, pointSize: pointSize)
    }

    /// Icon-only button; shows `fallbackTitle` until the symbol image is available.
    private func makeIconButton(_ name: KeyboardSymbolImages.Name) -> UIButton {
        let image = symbols[name]
        return makeButton(title: image == nil ? name.fallbackTitle : nil, image: image, pointSize: 12)
    }

    /// Performs one chunk of the deferred Liquid Glass upgrade and returns true, or returns
    /// false when nothing is left. Each first-use glass setup is ~80–100 ms on the CI
    /// simulator, so the caller runs one chunk per main-queue turn after the first frame.
    @discardableResult
    public func upgradeGlassStep() -> Bool {
        switch glassUpgrade {
        case .pending:
            var regular = [pullButton, pushButton, historyButton]
            if let bar = composingBar {
                regular += bar.candidateButtons + [bar.prevPageButton, bar.nextPageButton]
            }
            for button in regular {
                TactGlassUIKitFactory.applyGlassStyle(to: button, prominent: false)
            }
            glassUpgrade = .regularDone
            return true
        case .regularDone:
            TactGlassUIKitFactory.applyGlassStyle(to: langButton, prominent: true)
            glassUpgrade = .done
            return true
        case .done:
            return false
        }
    }

    /// Installs the background-decoded SF Symbols. Idempotent and cheap.
    public func applySymbols(_ newSymbols: KeyboardSymbolImages) {
        guard newSymbols.isLoaded, !symbols.isLoaded else { return }
        symbols = newSymbols
        setIcon(.pull, on: pullButton, iconOnly: false)
        setIcon(.push, on: pushButton, iconOnly: false)
        setIcon(.clipboard, on: historyButton, iconOnly: false)
        if let bar = composingBar {
            setIcon(.prevPage, on: bar.prevPageButton, iconOnly: true)
            setIcon(.nextPage, on: bar.nextPageButton, iconOnly: true)
        }
    }

    private func setIcon(_ name: KeyboardSymbolImages.Name, on button: UIButton, iconOnly: Bool) {
        guard let image = symbols[name], var cfg = button.configuration else { return }
        cfg.image = image
        cfg.imagePadding = 4
        if iconOnly {
            cfg.title = nil
        }
        button.configuration = cfg
    }

    public func updateContext(_ context: TactImeContext) {
        if currentIsChinese != context.isChinese {
            currentIsChinese = context.isChinese
            var cfg = langButton.configuration
            cfg?.title = context.isChinese ? "中" : "EN"
            langButton.configuration = cfg
        }

        let composing = !context.preedit.isEmpty
        idleStack.isHidden = composing
        guard composing else {
            composingBar?.container.isHidden = true
            return
        }

        let bar = ensureComposingBar()
        bar.container.isHidden = false

        let displayPreedit = context.segmentedPreedit.isEmpty ? context.preedit : context.segmentedPreedit
        bar.preeditPill.text = " \(displayPreedit) "

        for (idx, btn) in bar.candidateButtons.enumerated() {
            if idx < context.candidates.count {
                var cfg = btn.configuration
                cfg?.title = "\(idx + 1). \(context.candidates[idx])"
                cfg?.baseForegroundColor = idx == 0 ? .systemBlue : .label
                btn.configuration = cfg
                btn.isHidden = false
            } else {
                btn.isHidden = true
            }
        }
        bar.candidatesScroll.setContentOffset(.zero, animated: false)
        bar.prevPageButton.isEnabled = context.hasPrevPage
        bar.nextPageButton.isEnabled = context.hasNextPage
    }

    public func updateStatusBadge(_ badge: String) {
        statusPill.text = badge
    }

    public func updateHistoryActive(_ active: Bool) {
        var cfg = historyButton.configuration
        cfg?.title = active ? "返回" : "剪贴板"
        historyButton.configuration = cfg
    }

    public func showToast(_ message: String) {
        toastResetWorkItem?.cancel()
        toastLabel.text = "  \(message)  "
        toastLabel.isHidden = false
        let item = DispatchWorkItem { [weak self] in
            self?.toastLabel.isHidden = true
        }
        toastResetWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.6, execute: item)
    }

    @objc private func onPull() { delegate?.toolbarDidTapPullClipboard() }
    @objc private func onPush() { delegate?.toolbarDidTapPushClipboard() }
    @objc private func onHistory() { delegate?.toolbarDidTapToggleHistory() }
    @objc private func onToggleLang() { delegate?.toolbarDidTapToggleLanguage() }
    @objc private func onPrevPage() { delegate?.toolbarDidTapPrevPage() }
    @objc private func onNextPage() { delegate?.toolbarDidTapNextPage() }
    @objc private func onCandidateTap(_ sender: UIButton) {
        delegate?.toolbarDidSelectCandidate(at: sender.tag)
    }
}
