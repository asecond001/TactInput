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

/// Capsule label control used for the toolbar's first frame.
///
/// The first `UIButton` in the keyboard process costs ~80 ms to create on the CI simulator
/// and its configuration machinery adds more at first layout, whatever the style. These chips
/// are a plain `UIControl` + `UILabel`; `CandidateToolbarView.upgradeGlassStep()` replaces them
/// with real Liquid Glass buttons once the first frame is on screen.
final class ToolbarChip: UIControl {
    private static let insets = UIEdgeInsets(top: 5, left: 10, bottom: 5, right: 10)
    private static let imagePadding: CGFloat = 4

    private let label = UILabel()
    private var imageView: UIImageView?

    init(title: String?, image: UIImage?, prominent: Bool, tint: UIColor?, pointSize: CGFloat) {
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        layer.cornerCurve = .continuous
        backgroundColor = prominent ? (tint ?? .systemBlue) : .secondarySystemFill
        label.font = .systemFont(ofSize: pointSize, weight: .medium)
        label.textColor = prominent ? .white : .label
        label.text = title
        addSubview(label)
        self.image = image
        setContentHuggingPriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .horizontal)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    var title: String? {
        get { label.text }
        set {
            label.text = newValue
            invalidateIntrinsicContentSize()
            setNeedsLayout()
        }
    }

    var image: UIImage? {
        get { imageView?.image }
        set {
            if let newValue {
                let view = imageView ?? UIImageView()
                if imageView == nil {
                    view.tintColor = label.textColor
                    view.contentMode = .center
                    addSubview(view)
                    imageView = view
                }
                view.image = newValue
                view.isHidden = false
            } else {
                imageView?.image = nil
                imageView?.isHidden = true
            }
            invalidateIntrinsicContentSize()
            setNeedsLayout()
        }
    }

    private var labelSize: CGSize {
        guard let text = label.text, !text.isEmpty else { return .zero }
        return label.intrinsicContentSize
    }

    private var imageSize: CGSize {
        imageView?.image?.size ?? .zero
    }

    override var intrinsicContentSize: CGSize {
        let text = labelSize
        let icon = imageSize
        let gap = text.width > 0 && icon.width > 0 ? Self.imagePadding : 0
        return CGSize(
            width: Self.insets.left + icon.width + gap + text.width + Self.insets.right,
            height: Self.insets.top + max(text.height, icon.height) + Self.insets.bottom
        )
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        layer.cornerRadius = bounds.height / 2
        let text = labelSize
        let icon = imageSize
        let gap = text.width > 0 && icon.width > 0 ? Self.imagePadding : 0
        var x = (bounds.width - (icon.width + gap + text.width)) / 2
        if let imageView, icon.width > 0 {
            imageView.frame = CGRect(x: x, y: (bounds.height - icon.height) / 2, width: icon.width, height: icon.height)
            x += icon.width + gap
        }
        label.frame = CGRect(x: x, y: (bounds.height - text.height) / 2, width: text.width, height: text.height)
    }

    override var isHighlighted: Bool {
        didSet { alpha = isHighlighted ? 0.55 : (isEnabled ? 1 : 0.4) }
    }

    override var isEnabled: Bool {
        didSet { alpha = isEnabled ? 1 : 0.4 }
    }
}

/// Top 42pt Liquid Glass toolbar / composing candidate bar.
///
/// Cold start builds only the idle bar, from `ToolbarChip`s; real glass buttons replace them
/// after the first frame. The composing bar — 9 candidate pills plus paging buttons — is
/// created the first time a preedit appears, so it never sits on the first-frame path.
public final class CandidateToolbarView: UIView {
    public weak var delegate: CandidateToolbarDelegate?

    private static let langTint = UIColor.systemBlue.withAlphaComponent(0.82)

    private var symbols: KeyboardSymbolImages
    private let idleStack = UIStackView()
    private let statusPill = UILabel()
    // `ToolbarChip` until `upgradeGlassStep()` swaps in a `UIButton`.
    private var pullControl: UIControl
    private var pushControl: UIControl
    private var historyControl: UIControl
    private var langControl: UIControl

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

    /// Cold start passes `.empty`: controls show text only and gain their icons in
    /// `applySymbols(_:)`, so construction never waits for the SF Symbols catalog.
    public init(symbols: KeyboardSymbolImages = .empty) {
        let timer = StepTimer()
        self.symbols = symbols
        self.pullControl = ToolbarChip(title: "拉取", image: symbols[.pull], prominent: false, tint: nil, pointSize: 12)
        self.pushControl = ToolbarChip(title: "推送", image: symbols[.push], prominent: false, tint: nil, pointSize: 12)
        self.historyControl = ToolbarChip(title: "剪贴板", image: symbols[.clipboard], prominent: false, tint: nil, pointSize: 12)
        self.langControl = ToolbarChip(title: "中", image: nil, prominent: true, tint: CandidateToolbarView.langTint, pointSize: 13)
        timer.mark("chips")
        super.init(frame: .zero)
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

        pullControl.addTarget(self, action: #selector(onPull), for: .touchUpInside)
        pushControl.addTarget(self, action: #selector(onPush), for: .touchUpInside)
        historyControl.addTarget(self, action: #selector(onHistory), for: .touchUpInside)
        langControl.addTarget(self, action: #selector(onToggleLang), for: .touchUpInside)

        let spacer = UIView()
        spacer.translatesAutoresizingMaskIntoConstraints = false
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)

        idleStack.addArrangedSubview(statusPill)
        idleStack.addArrangedSubview(spacer)
        idleStack.addArrangedSubview(pullControl)
        idleStack.addArrangedSubview(pushControl)
        idleStack.addArrangedSubview(historyControl)
        idleStack.addArrangedSubview(langControl)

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
    /// false when nothing is left. The first glass buttons cost ~80–100 ms each to set up on
    /// the CI simulator, so the caller runs one chunk per main-queue turn after the first frame.
    @discardableResult
    public func upgradeGlassStep() -> Bool {
        switch glassUpgrade {
        case .pending:
            pullControl = replaceWithGlassButton(pullControl, prominent: false, tint: nil, pointSize: 12, action: #selector(onPull))
            pushControl = replaceWithGlassButton(pushControl, prominent: false, tint: nil, pointSize: 12, action: #selector(onPush))
            historyControl = replaceWithGlassButton(historyControl, prominent: false, tint: nil, pointSize: 12, action: #selector(onHistory))
            if let bar = composingBar {
                for button in bar.candidateButtons + [bar.prevPageButton, bar.nextPageButton] {
                    TactGlassUIKitFactory.applyGlassStyle(to: button, prominent: false)
                }
            }
            glassUpgrade = .regularDone
            return true
        case .regularDone:
            langControl = replaceWithGlassButton(langControl, prominent: true, tint: CandidateToolbarView.langTint, pointSize: 13, action: #selector(onToggleLang))
            glassUpgrade = .done
            return true
        case .done:
            return false
        }
    }

    /// Swaps a first-frame `ToolbarChip` for a glass `UIButton` at the same stack position.
    private func replaceWithGlassButton(
        _ control: UIControl,
        prominent: Bool,
        tint: UIColor?,
        pointSize: CGFloat,
        action: Selector
    ) -> UIControl {
        guard let chip = control as? ToolbarChip,
              let index = idleStack.arrangedSubviews.firstIndex(of: chip) else { return control }
        let button = TactGlassUIKitFactory.makeGlassButton(
            title: chip.title,
            image: chip.image,
            prominent: prominent,
            tint: tint,
            pointSize: pointSize
        )
        button.addTarget(self, action: action, for: .touchUpInside)
        idleStack.removeArrangedSubview(chip)
        chip.removeFromSuperview()
        idleStack.insertArrangedSubview(button, at: index)
        return button
    }

    /// Installs the background-decoded SF Symbols. Idempotent and cheap.
    public func applySymbols(_ newSymbols: KeyboardSymbolImages) {
        guard newSymbols.isLoaded, !symbols.isLoaded else { return }
        symbols = newSymbols
        setIcon(.pull, on: pullControl, iconOnly: false)
        setIcon(.push, on: pushControl, iconOnly: false)
        setIcon(.clipboard, on: historyControl, iconOnly: false)
        if let bar = composingBar {
            setIcon(.prevPage, on: bar.prevPageButton, iconOnly: true)
            setIcon(.nextPage, on: bar.nextPageButton, iconOnly: true)
        }
    }

    private func setIcon(_ name: KeyboardSymbolImages.Name, on control: UIControl, iconOnly: Bool) {
        guard let image = symbols[name] else { return }
        if let chip = control as? ToolbarChip {
            chip.image = image
            if iconOnly { chip.title = nil }
        } else if let button = control as? UIButton, var cfg = button.configuration {
            cfg.image = image
            cfg.imagePadding = 4
            if iconOnly {
                cfg.title = nil
            }
            button.configuration = cfg
        }
    }

    private func setTitle(_ title: String, on control: UIControl) {
        if let chip = control as? ToolbarChip {
            chip.title = title
        } else if let button = control as? UIButton {
            var cfg = button.configuration
            cfg?.title = title
            button.configuration = cfg
        }
    }

    public func updateContext(_ context: TactImeContext) {
        if currentIsChinese != context.isChinese {
            currentIsChinese = context.isChinese
            setTitle(context.isChinese ? "中" : "EN", on: langControl)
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
        setTitle(active ? "返回" : "剪贴板", on: historyControl)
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
