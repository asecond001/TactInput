import UIKit

@MainActor public protocol CandidateToolbarDelegate: AnyObject {
    func toolbarDidTapMenu()
    func toolbarDidTapSettings()
    func toolbarDidTapToggleHaptic()
    func toolbarDidTapToggleSound()
    func toolbarDidTapDismissKeyboard()
    func toolbarDidTapPullClipboard()
    func toolbarDidTapPushClipboard()
    func toolbarDidTapToggleHistory()
    func toolbarDidTapToggleLanguage()
    func toolbarDidSelectCandidate(at index: Int)
    func toolbarDidLongPressCandidate(at index: Int)
    func toolbarDidTapToggleCandidateDropdown()
}

/// Capsule / circular label control used for the toolbar's first frame.
///
/// The first `UIButton` in the keyboard process costs ~80 ms to create on the CI simulator
/// and its configuration machinery adds more at first layout, whatever the style. These chips
/// are a plain `UIControl` + `UILabel`; `CandidateToolbarView.upgradeGlassStep()` replaces them
/// with real Liquid Glass buttons once the first frame is on screen.
final class ToolbarChip: UIControl {
    private static let insets = UIEdgeInsets(top: 4, left: 8, bottom: 4, right: 8)
    private static let imagePadding: CGFloat = 4

    private let label = UILabel()
    private var imageView: UIImageView?
    let fixedDiameter: CGFloat?
    private let prominent: Bool
    private let prominentTint: UIColor?
    private var lastAppliedStyle: UIUserInterfaceStyle = .unspecified

    init(
        title: String?,
        image: UIImage?,
        prominent: Bool = false,
        tint: UIColor? = nil,
        pointSize: CGFloat = 11.5,
        fixedDiameter: CGFloat? = nil
    ) {
        self.fixedDiameter = fixedDiameter
        self.prominent = prominent
        self.prominentTint = tint
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        layer.cornerCurve = .continuous
        label.font = .systemFont(ofSize: pointSize, weight: .semibold)
        label.textColor = prominent ? .white : .label
        label.text = title
        label.textAlignment = .center
        addSubview(label)
        self.image = image
        setContentHuggingPriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .horizontal)
        if let fixedDiameter {
            NSLayoutConstraint.activate([
                widthAnchor.constraint(equalToConstant: fixedDiameter),
                heightAnchor.constraint(equalToConstant: fixedDiameter),
            ])
        }
        applyFillTheme(force: true)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.applyFillTheme(force: true)
        }
    }

    private static let idleFillColor = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.13)
            : UIColor.white.withAlphaComponent(0.76)
    }
    private static let idleBorderColor = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.14)
            : UIColor.white.withAlphaComponent(0.55)
    }
    private static let prominentBorderColor = UIColor.white.withAlphaComponent(0.24)

    private func applyFillTheme(force: Bool = false) {
        let style = traitCollection.userInterfaceStyle
        guard force || lastAppliedStyle != style else { return }
        lastAppliedStyle = style
        layer.borderWidth = 0.5
        if prominent {
            let color = (prominentTint ?? .systemBlue).resolvedColor(with: traitCollection)
            backgroundColor = color
            layer.backgroundColor = color.cgColor
            layer.borderColor = Self.prominentBorderColor.resolvedColor(with: traitCollection).cgColor
        } else {
            let color = Self.idleFillColor.resolvedColor(with: traitCollection)
            backgroundColor = color
            layer.backgroundColor = color.cgColor
            layer.borderColor = Self.idleBorderColor.resolvedColor(with: traitCollection).cgColor
        }
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            applyFillTheme(force: true)
        }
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

    var foregroundColor: UIColor {
        get { label.textColor }
        set {
            label.textColor = newValue
            imageView?.tintColor = newValue
        }
    }

    var image: UIImage? {
        get { imageView?.image }
        set {
            if let newValue {
                let view = imageView ?? UIImageView()
                if imageView == nil {
                    view.tintColor = label.textColor
                    view.contentMode = .scaleAspectFit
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
        if let fixedDiameter {
            return CGSize(width: fixedDiameter, height: fixedDiameter)
        }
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
        applyFillTheme()
        layer.cornerRadius = bounds.height / 2
        let text = labelSize
        let icon = imageSize
        let gap = text.width > 0 && icon.width > 0 ? Self.imagePadding : 0
        var x = (bounds.width - (icon.width + gap + text.width)) / 2
        if let imageView, icon.width > 0 {
            let drawW = min(icon.width, bounds.width - 8)
            let drawH = min(icon.height, bounds.height - 8)
            imageView.frame = CGRect(
                x: text.width > 0 ? x : (bounds.width - drawW) / 2,
                y: (bounds.height - drawH) / 2,
                width: drawW,
                height: drawH
            )
            x += icon.width + gap
        }
        label.frame = CGRect(
            x: text.width > 0 && icon.width > 0 ? x : (bounds.width - text.width) / 2,
            y: (bounds.height - text.height) / 2,
            width: text.width,
            height: text.height
        )
    }

    override var isHighlighted: Bool {
        didSet { alpha = isHighlighted ? 0.55 : (isEnabled ? 1 : 0.4) }
    }

    override var isEnabled: Bool {
        didSet { alpha = isEnabled ? 1 : 0.4 }
    }
}

/// Clips a scrollable candidate strip with a soft trailing fade so long lists never hard-cut.
private final class FadeEdgeClipView: UIView {
    private let fadeMask = CAGradientLayer()
    private var lastMaskSize: CGSize = .zero

    override init(frame: CGRect) {
        super.init(frame: frame)
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear
        fadeMask.startPoint = CGPoint(x: 0.0, y: 0.5)
        fadeMask.endPoint = CGPoint(x: 1.0, y: 0.5)
        fadeMask.colors = [
            UIColor.black.cgColor,
            UIColor.black.cgColor,
            UIColor.clear.cgColor,
        ]
        layer.mask = fadeMask
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        guard bounds.size != lastMaskSize else { return }
        lastMaskSize = bounds.size
        fadeMask.frame = bounds
        let w = max(bounds.width, 1)
        let fadeStart = max(0.0, min(0.98, 1.0 - (16.0 / w)))
        fadeMask.locations = [0.0, NSNumber(value: fadeStart), 1.0]
    }
}

/// Lightweight borderless single-line candidate word control built around a fixed `UILabel`.
/// Avoids `UIButton.Configuration` relayout & implicit layer flash during rapid typing.
final class CandidateWordControl: UIControl {
    static let horizontalInset: CGFloat = 11
    static let fixedHeight: CGFloat = 26

    let label = UILabel()
    private(set) var word: String = ""

    init(isFirst: Bool) {
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear
        layer.borderWidth = 0
        layer.borderColor = nil

        label.font = .systemFont(ofSize: isFirst ? 18 : 17.5, weight: isFirst ? .semibold : .regular)
        label.textColor = isFirst ? .systemBlue : .label
        label.textAlignment = .center
        label.numberOfLines = 1
        label.lineBreakMode = .byClipping
        addSubview(label)

        setContentHuggingPriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .horizontal)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func update(word newWord: String) {
        guard word != newWord else { return }
        word = newWord
        label.text = newWord
        accessibilityLabel = newWord
        invalidateIntrinsicContentSize()
        setNeedsLayout()
    }

    override var intrinsicContentSize: CGSize {
        let textW = label.intrinsicContentSize.width
        return CGSize(width: max(34, ceil(textW) + Self.horizontalInset * 2), height: Self.fixedHeight)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        label.frame = CGRect(
            x: Self.horizontalInset,
            y: 0,
            width: max(0, bounds.width - Self.horizontalInset * 2),
            height: bounds.height
        )
    }

    override var isHighlighted: Bool {
        didSet {
            label.alpha = isHighlighted ? 0.45 : 1.0
        }
    }
}

/// Top compact Liquid Glass toolbar / composing candidate bar.
///
/// Cold start builds only the idle bar from `ToolbarChip`s (Menu + up to 5 customizable
/// circular actions + Spacer + Dismiss); real Liquid Glass buttons replace them after
/// the first frame. The composing bar — borderless single-line candidates plus dropdown chevron — is built
/// lazily on first composition.
public final class CandidateToolbarView: UIView {
    public weak var delegate: CandidateToolbarDelegate?

    private static let buttonSize: CGFloat = 28
    public static var toolbarButtonDiameterForTesting: CGFloat { buttonSize }

    private var symbols: KeyboardSymbolImages
    private let idleStack = UIStackView()
    private let spacerView = UIView()

    private var menuControl: UIControl
    private var dismissControl: UIControl
    private var currentActions: [KeyboardToolbarAction]
    private var actionControls: [KeyboardToolbarAction: UIControl] = [:]
    public private(set) var pinyinDisplayMode: PinyinDisplayMode

    private var composingBar: ComposingBar?
    private var lastRenderedPreedit: String?
    private var lastRenderedCandidates: [String] = []
    private var lastExpandState: (enabled: Bool, expanded: Bool, symbolsLoaded: Bool)?
    public private(set) var candidateRenderCountForTesting: Int = 0

    private enum GlassUpgrade {
        case pending
        case regularDone
        case done
    }
    private var glassUpgrade: GlassUpgrade = .pending

    private let toastLabel = UILabel()
    private var toastResetWorkItem: DispatchWorkItem?
    private var currentIsChinese = true
    private var hapticEnabled = true
    private var soundEnabled = true
    private var menuActive = false
    private var historyActive = false
    private var dropdownExpanded = false
    private var latestStatusBadge = "离线模式"

    /// Lazily built candidate/dropdown row (with optional top preedit strip); see `ensureComposingBar()`.
    private struct ComposingBar {
        let container: UIView
        let preeditLabel: UILabel
        let candidatesRow: UIView
        let candidatesTopBelowPreedit: NSLayoutConstraint
        let candidatesTopFullHeight: NSLayoutConstraint
        let candidatesScroll: UIScrollView
        let candidateControls: [CandidateWordControl]
        let divider: UIView
        let expandButton: UIButton
    }

    /// Cold start passes `.empty`: controls show text/glyph fallbacks only and gain SF Symbols in
    /// `applySymbols(_:)`, so construction never waits for the CoreGlyphs catalog.
    public init(
        symbols: KeyboardSymbolImages = .empty,
        actions: [KeyboardToolbarAction] = KeyboardToolbarAction.defaultActions,
        pinyinDisplayMode: PinyinDisplayMode = .aboveCandidates
    ) {
        let timer = StepTimer()
        self.symbols = symbols
        let normalized = KeyboardToolbarAction.normalized(actions)
        self.currentActions = normalized
        self.pinyinDisplayMode = pinyinDisplayMode
        self.menuControl = Self.makeCircularChip(
            title: symbols[.menu] == nil ? KeyboardSymbolImages.Name.menu.fallbackTitle : nil,
            image: symbols[.menu],
            pointSize: 13
        )
        self.dismissControl = Self.makeCircularChip(
            title: symbols[.dismiss] == nil ? KeyboardSymbolImages.Name.dismiss.fallbackTitle : nil,
            image: symbols[.dismiss],
            pointSize: 13
        )
        super.init(frame: .zero)
        timer.mark("chips")
        setupViews()
        timer.mark("setupViews")
    }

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

        idleStack.translatesAutoresizingMaskIntoConstraints = false
        idleStack.axis = .horizontal
        idleStack.alignment = .center
        idleStack.spacing = 12

        menuControl.accessibilityLabel = "快捷功能菜单"
        menuControl.addTarget(self, action: #selector(onMenu), for: .touchUpInside)

        dismissControl.accessibilityLabel = "收起键盘"
        dismissControl.addTarget(self, action: #selector(onDismiss), for: .touchUpInside)

        spacerView.translatesAutoresizingMaskIntoConstraints = false
        spacerView.setContentHuggingPriority(.defaultLow, for: .horizontal)
        spacerView.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        idleStack.addArrangedSubview(menuControl)
        rebuildActionControls()
        idleStack.addArrangedSubview(spacerView)
        idleStack.addArrangedSubview(dismissControl)

        addSubview(idleStack)
        NSLayoutConstraint.activate([
            idleStack.topAnchor.constraint(equalTo: topAnchor),
            idleStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            idleStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            idleStack.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        // Transient toast banner
        toastLabel.translatesAutoresizingMaskIntoConstraints = false
        toastLabel.font = .systemFont(ofSize: 12, weight: .semibold)
        toastLabel.textColor = .white
        toastLabel.backgroundColor = UIColor.black.withAlphaComponent(0.78)
        toastLabel.textAlignment = .center
        toastLabel.lineBreakMode = .byTruncatingMiddle
        toastLabel.adjustsFontSizeToFitWidth = true
        toastLabel.minimumScaleFactor = 0.82
        toastLabel.layer.cornerCurve = .continuous
        toastLabel.layer.cornerRadius = 13
        toastLabel.layer.borderWidth = 0.5
        toastLabel.layer.borderColor = UIColor.white.withAlphaComponent(0.18).cgColor
        toastLabel.layer.masksToBounds = true
        toastLabel.isHidden = true
        addSubview(toastLabel)
        NSLayoutConstraint.activate([
            toastLabel.centerXAnchor.constraint(equalTo: centerXAnchor),
            toastLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            toastLabel.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 8),
            toastLabel.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -8),
            toastLabel.heightAnchor.constraint(equalToConstant: 26),
            toastLabel.widthAnchor.constraint(greaterThanOrEqualToConstant: 120),
        ])

        refreshAppearanceStates()
    }

    public var visibleActionTypes: [KeyboardToolbarAction] {
        currentActions
    }

    public var isComposingPreeditStripVisible: Bool {
        guard let bar = composingBar, !bar.container.isHidden else { return false }
        return !bar.preeditLabel.isHidden
    }

    public func updatePinyinDisplayMode(_ mode: PinyinDisplayMode) {
        guard pinyinDisplayMode != mode else { return }
        pinyinDisplayMode = mode
        applyPinyinDisplayModeToComposingBar()
    }

    private func applyPinyinDisplayModeToComposingBar() {
        guard let bar = composingBar else { return }
        switch pinyinDisplayMode {
        case .aboveCandidates:
            bar.preeditLabel.isHidden = false
            bar.candidatesTopFullHeight.isActive = false
            bar.candidatesTopBelowPreedit.isActive = true
        case .inlineInInputBox:
            bar.preeditLabel.isHidden = true
            bar.candidatesTopBelowPreedit.isActive = false
            bar.candidatesTopFullHeight.isActive = true
        }
        setNeedsLayout()
    }

    public func updateToolbarActions(_ actions: [KeyboardToolbarAction]) {
        let normalized = KeyboardToolbarAction.normalized(actions)
        guard normalized != currentActions else { return }
        currentActions = normalized

        for (_, control) in actionControls {
            idleStack.removeArrangedSubview(control)
            control.removeFromSuperview()
        }
        actionControls.removeAll()
        rebuildActionControls()
        refreshAppearanceStates()
    }

    private func rebuildActionControls() {
        let insertBase = (idleStack.arrangedSubviews.firstIndex(of: menuControl) ?? 0) + 1
        for (offset, action) in currentActions.enumerated() {
            let control = makeControl(for: action, asGlass: glassUpgrade != .pending)
            actionControls[action] = control
            let targetIndex = min(insertBase + offset, idleStack.arrangedSubviews.count)
            idleStack.insertArrangedSubview(control, at: targetIndex)
        }
    }

    private func makeControl(for action: KeyboardToolbarAction, asGlass: Bool) -> UIControl {
        let title: String?
        let image: UIImage?
        if action == .languageToggle {
            title = currentIsChinese ? "中" : "EN"
            image = nil
        } else {
            let sym = symbolName(for: action)
            image = symbols[sym]
            title = image == nil ? sym.fallbackTitle : nil
        }

        let control: UIControl
        let ptSize: CGFloat = action == .languageToggle ? 11.5 : 13
        if asGlass {
            control = Self.makeCircularGlassButton(title: title, image: image, pointSize: ptSize)
        } else {
            control = Self.makeCircularChip(title: title, image: image, pointSize: ptSize)
        }
        control.accessibilityLabel = action.title
        control.addTarget(self, action: selector(for: action), for: .touchUpInside)
        return control
    }

    private func symbolName(for action: KeyboardToolbarAction) -> KeyboardSymbolImages.Name {
        switch action {
        case .clipboard: return .clipboard
        case .settings: return .settings
        case .languageToggle: return .globe
        case .pullClipboard: return .pull
        case .pushClipboard: return .push
        case .hapticToggle: return hapticEnabled ? .hapticOn : .hapticOff
        case .soundToggle: return soundEnabled ? .soundOn : .soundOff
        }
    }

    private func selector(for action: KeyboardToolbarAction) -> Selector {
        switch action {
        case .clipboard: return #selector(onHistory)
        case .settings: return #selector(onSettings)
        case .languageToggle: return #selector(onToggleLang)
        case .pullClipboard: return #selector(onPull)
        case .pushClipboard: return #selector(onPush)
        case .hapticToggle: return #selector(onToggleHaptic)
        case .soundToggle: return #selector(onToggleSound)
        }
    }

    private static func makeCircularChip(title: String?, image: UIImage?, pointSize: CGFloat) -> ToolbarChip {
        ToolbarChip(
            title: title,
            image: image,
            prominent: false,
            tint: nil,
            pointSize: pointSize,
            fixedDiameter: buttonSize
        )
    }

    private static func makeCircularGlassButton(title: String?, image: UIImage?, pointSize: CGFloat) -> UIButton {
        let button = TactGlassUIKitFactory.makeGlassButton(
            title: title,
            image: image,
            prominent: false,
            tint: nil,
            pointSize: pointSize
        )
        if var cfg = button.configuration {
            cfg.baseForegroundColor = .label
            cfg.contentInsets = .zero
            cfg.cornerStyle = .capsule
            cfg.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
                var out = incoming
                out.font = UIFont.systemFont(ofSize: pointSize, weight: .semibold)
                return out
            }
            button.configuration = cfg
        }
        NSLayoutConstraint.activate([
            button.widthAnchor.constraint(equalToConstant: buttonSize),
            button.heightAnchor.constraint(equalToConstant: buttonSize),
        ])
        return button
    }

    private func ensureComposingBar() -> ComposingBar {
        if let composingBar { return composingBar }

        let container = UIView()
        container.translatesAutoresizingMaskIntoConstraints = false
        container.isHidden = true

        let preeditLabel = UILabel()
        preeditLabel.translatesAutoresizingMaskIntoConstraints = false
        preeditLabel.font = .systemFont(ofSize: 12, weight: .medium)
        preeditLabel.textColor = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.45, green: 0.73, blue: 1.0, alpha: 1.0)
                : .systemBlue
        }
        preeditLabel.textAlignment = .left
        preeditLabel.lineBreakMode = .byTruncatingHead

        let candidatesRow = UIView()
        candidatesRow.translatesAutoresizingMaskIntoConstraints = false

        let candidatesClipView = FadeEdgeClipView()

        let candidatesScroll = UIScrollView()
        candidatesScroll.translatesAutoresizingMaskIntoConstraints = false
        candidatesScroll.showsHorizontalScrollIndicator = false
        candidatesScroll.delaysContentTouches = false
        candidatesScroll.canCancelContentTouches = true

        let candidatesStack = UIStackView()
        candidatesStack.translatesAutoresizingMaskIntoConstraints = false
        candidatesStack.axis = .horizontal
        candidatesStack.alignment = .center
        candidatesStack.spacing = 4

        candidatesScroll.addSubview(candidatesStack)
        NSLayoutConstraint.activate([
            candidatesStack.topAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.topAnchor),
            candidatesStack.bottomAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.bottomAnchor),
            candidatesStack.leadingAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.leadingAnchor),
            candidatesStack.trailingAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.trailingAnchor),
            candidatesStack.heightAnchor.constraint(equalTo: candidatesScroll.frameLayoutGuide.heightAnchor),
        ])

        candidatesClipView.addSubview(candidatesScroll)
        NSLayoutConstraint.activate([
            candidatesScroll.topAnchor.constraint(equalTo: candidatesClipView.topAnchor),
            candidatesScroll.bottomAnchor.constraint(equalTo: candidatesClipView.bottomAnchor),
            candidatesScroll.leadingAnchor.constraint(equalTo: candidatesClipView.leadingAnchor),
            candidatesScroll.trailingAnchor.constraint(equalTo: candidatesClipView.trailingAnchor),
        ])

        var candidateControls: [CandidateWordControl] = []
        for idx in 0..<18 {
            let ctrl = CandidateWordControl(isFirst: idx == 0)
            ctrl.tag = idx
            ctrl.isHidden = true
            ctrl.addTarget(self, action: #selector(onCandidateTap(_:)), for: .touchUpInside)
            let longPress = UILongPressGestureRecognizer(target: self, action: #selector(onCandidateLongPress(_:)))
            longPress.minimumPressDuration = 0.45
            ctrl.addGestureRecognizer(longPress)
            candidateControls.append(ctrl)
            candidatesStack.addArrangedSubview(ctrl)
        }

        let divider = UIView()
        divider.translatesAutoresizingMaskIntoConstraints = false
        divider.backgroundColor = UIColor.separator.withAlphaComponent(0.35)

        let bottomDivider = UIView()
        bottomDivider.translatesAutoresizingMaskIntoConstraints = false
        bottomDivider.backgroundColor = UIColor.separator.withAlphaComponent(0.24)

        let expandButton = makeExpandButton()
        expandButton.addTarget(self, action: #selector(onToggleCandidateDropdown), for: .touchUpInside)

        candidatesRow.addSubview(candidatesClipView)
        candidatesRow.addSubview(divider)
        candidatesRow.addSubview(expandButton)

        container.addSubview(preeditLabel)
        container.addSubview(candidatesRow)
        container.addSubview(bottomDivider)

        let candidatesTopBelowPreedit = candidatesRow.topAnchor.constraint(equalTo: preeditLabel.bottomAnchor, constant: 0.5)
        let candidatesTopFullHeight = candidatesRow.topAnchor.constraint(equalTo: container.topAnchor)

        NSLayoutConstraint.activate([
            preeditLabel.topAnchor.constraint(equalTo: container.topAnchor),
            preeditLabel.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 10),
            preeditLabel.trailingAnchor.constraint(equalTo: container.trailingAnchor, constant: -10),
            preeditLabel.heightAnchor.constraint(equalToConstant: 14),

            candidatesRow.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            candidatesRow.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            candidatesRow.bottomAnchor.constraint(equalTo: bottomDivider.topAnchor),

            bottomDivider.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 8),
            bottomDivider.trailingAnchor.constraint(equalTo: container.trailingAnchor, constant: -8),
            bottomDivider.bottomAnchor.constraint(equalTo: container.bottomAnchor),
            bottomDivider.heightAnchor.constraint(equalToConstant: 0.35),

            candidatesClipView.leadingAnchor.constraint(equalTo: candidatesRow.leadingAnchor, constant: 4),
            candidatesClipView.topAnchor.constraint(equalTo: candidatesRow.topAnchor),
            candidatesClipView.bottomAnchor.constraint(equalTo: candidatesRow.bottomAnchor),
            candidatesClipView.trailingAnchor.constraint(equalTo: divider.leadingAnchor, constant: -4),

            divider.centerYAnchor.constraint(equalTo: candidatesRow.centerYAnchor),
            divider.trailingAnchor.constraint(equalTo: expandButton.leadingAnchor, constant: -2),
            divider.widthAnchor.constraint(equalToConstant: 0.5),
            divider.heightAnchor.constraint(equalToConstant: 16),

            expandButton.centerYAnchor.constraint(equalTo: candidatesRow.centerYAnchor),
            expandButton.trailingAnchor.constraint(equalTo: candidatesRow.trailingAnchor, constant: -6),
            expandButton.widthAnchor.constraint(equalToConstant: Self.buttonSize),
            expandButton.heightAnchor.constraint(equalToConstant: Self.buttonSize),
        ])

        insertSubview(container, belowSubview: toastLabel)
        NSLayoutConstraint.activate([
            container.topAnchor.constraint(equalTo: topAnchor),
            container.leadingAnchor.constraint(equalTo: leadingAnchor),
            container.trailingAnchor.constraint(equalTo: trailingAnchor),
            container.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        let bar = ComposingBar(
            container: container,
            preeditLabel: preeditLabel,
            candidatesRow: candidatesRow,
            candidatesTopBelowPreedit: candidatesTopBelowPreedit,
            candidatesTopFullHeight: candidatesTopFullHeight,
            candidatesScroll: candidatesScroll,
            candidateControls: candidateControls,
            divider: divider,
            expandButton: expandButton
        )
        composingBar = bar
        applyPinyinDisplayModeToComposingBar()
        updateExpandButtonAppearanceIfNeeded(in: bar)
        return bar
    }

    private func makeExpandButton() -> UIButton {
        var cfg = UIButton.Configuration.plain()
        cfg.background.backgroundColor = .clear
        cfg.background.strokeWidth = 0
        cfg.background.strokeColor = .clear
        cfg.baseForegroundColor = .label
        cfg.contentInsets = .zero
        let symName: KeyboardSymbolImages.Name = dropdownExpanded ? .chevronUp : .dismiss
        if let image = symbols[symName] {
            cfg.image = image
            cfg.title = nil
        } else {
            cfg.title = symName.fallbackTitle
        }
        let btn = UIButton(configuration: cfg)
        btn.translatesAutoresizingMaskIntoConstraints = false
        btn.accessibilityLabel = dropdownExpanded ? "收起候选词面板" : "展开全部候选词"
        return btn
    }

    private func updateExpandButtonAppearanceIfNeeded(in bar: ComposingBar) {
        let nextState = (enabled: bar.expandButton.isEnabled, expanded: dropdownExpanded, symbolsLoaded: symbols.isLoaded)
        if let prev = lastExpandState,
           prev.enabled == nextState.enabled,
           prev.expanded == nextState.expanded,
           prev.symbolsLoaded == nextState.symbolsLoaded {
            return
        }
        lastExpandState = nextState

        let symName: KeyboardSymbolImages.Name = dropdownExpanded ? .chevronUp : .dismiss
        var cfg = bar.expandButton.configuration ?? UIButton.Configuration.plain()
        cfg.background.backgroundColor = .clear
        cfg.background.strokeWidth = 0
        cfg.baseForegroundColor = dropdownExpanded ? .systemBlue : .label
        if let image = symbols[symName] {
            cfg.image = image
            cfg.title = nil
        } else {
            cfg.image = nil
            cfg.title = symName.fallbackTitle
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        UIView.performWithoutAnimation {
            bar.expandButton.configuration = cfg
            bar.expandButton.accessibilityLabel = dropdownExpanded ? "收起候选词面板" : "展开全部候选词"
        }
        CATransaction.commit()
    }

    /// Performs one chunk of the deferred Liquid Glass upgrade and returns true, or false when done.
    @discardableResult
    public func upgradeGlassStep() -> Bool {
        switch glassUpgrade {
        case .pending:
            menuControl = replaceWithCircularGlassButton(menuControl, pointSize: 13, action: #selector(onMenu), label: "快捷功能菜单")
            menuControl.accessibilityValue = latestStatusBadge
            for action in currentActions {
                if let old = actionControls[action] {
                    actionControls[action] = replaceWithCircularGlassButton(
                        old,
                        pointSize: action == .languageToggle ? 11.5 : 13,
                        action: selector(for: action),
                        label: action.title
                    )
                }
            }
            glassUpgrade = .regularDone
            refreshAppearanceStates()
            return true
        case .regularDone:
            dismissControl = replaceWithCircularGlassButton(dismissControl, pointSize: 13, action: #selector(onDismiss), label: "收起键盘")
            glassUpgrade = .done
            refreshAppearanceStates()
            return true
        case .done:
            return false
        }
    }

    private func replaceWithCircularGlassButton(
        _ control: UIControl,
        pointSize: CGFloat,
        action: Selector,
        label: String
    ) -> UIControl {
        guard let chip = control as? ToolbarChip,
              let index = idleStack.arrangedSubviews.firstIndex(of: chip) else { return control }
        let button = Self.makeCircularGlassButton(title: chip.title, image: chip.image, pointSize: pointSize)
        button.accessibilityLabel = label
        button.addTarget(self, action: action, for: .touchUpInside)
        idleStack.removeArrangedSubview(chip)
        chip.removeFromSuperview()
        idleStack.insertArrangedSubview(button, at: index)
        return button
    }

    /// Installs background-decoded SF Symbols onto all toolbar icons.
    public func applySymbols(_ newSymbols: KeyboardSymbolImages) {
        guard newSymbols.isLoaded, !symbols.isLoaded else { return }
        symbols = newSymbols
        setIcon(.menu, on: menuControl, iconOnly: true)
        setIcon(.dismiss, on: dismissControl, iconOnly: true)
        for (action, control) in actionControls where action != .languageToggle {
            setIcon(symbolName(for: action), on: control, iconOnly: true)
        }
        if let bar = composingBar {
            updateExpandButtonAppearanceIfNeeded(in: bar)
        }
    }

    private func setIcon(_ name: KeyboardSymbolImages.Name, on control: UIControl, iconOnly: Bool) {
        if let image = symbols[name] {
            if let chip = control as? ToolbarChip {
                chip.image = image
                if iconOnly { chip.title = nil }
            } else if let button = control as? UIButton, var cfg = button.configuration {
                cfg.image = image
                cfg.imagePadding = iconOnly ? 0 : 4
                if iconOnly {
                    cfg.title = nil
                }
                button.configuration = cfg
            }
        } else if iconOnly {
            setTitle(name.fallbackTitle, on: control)
        }
    }

    private func setTitle(_ title: String?, on control: UIControl) {
        if let chip = control as? ToolbarChip {
            chip.title = title
        } else if let button = control as? UIButton, var cfg = button.configuration {
            cfg.title = title
            button.configuration = cfg
        }
    }

    private func setAccent(_ active: Bool, on control: UIControl, inactiveColor: UIColor = .label) {
        let color: UIColor = active ? .systemBlue : inactiveColor
        if let chip = control as? ToolbarChip {
            chip.foregroundColor = color
        } else if let button = control as? UIButton, var cfg = button.configuration {
            cfg.baseForegroundColor = color
            button.configuration = cfg
        }
    }

    private func refreshAppearanceStates() {
        setAccent(menuActive, on: menuControl)
        if let clipControl = actionControls[.clipboard] {
            setAccent(historyActive, on: clipControl)
        }
        if let langControl = actionControls[.languageToggle] {
            setTitle(currentIsChinese ? "中" : "EN", on: langControl)
            setAccent(currentIsChinese, on: langControl)
        }
        if let hapticControl = actionControls[.hapticToggle] {
            setIcon(hapticEnabled ? .hapticOn : .hapticOff, on: hapticControl, iconOnly: true)
            setAccent(hapticEnabled, on: hapticControl, inactiveColor: .secondaryLabel)
        }
        if let soundControl = actionControls[.soundToggle] {
            setIcon(soundEnabled ? .soundOn : .soundOff, on: soundControl, iconOnly: true)
            setAccent(soundEnabled, on: soundControl, inactiveColor: .secondaryLabel)
        }
    }

    public var isCandidateDropdownExpanded: Bool {
        dropdownExpanded
    }

    public func updateCandidateDropdownExpanded(_ expanded: Bool) {
        guard dropdownExpanded != expanded else { return }
        dropdownExpanded = expanded
        if let bar = composingBar {
            updateExpandButtonAppearanceIfNeeded(in: bar)
        }
    }

    public var candidateButtonsHaveNoBordersForTesting: Bool {
        let bar = ensureComposingBar()
        return bar.candidateControls.allSatisfy { ctrl in
            ctrl.layer.borderWidth == 0 && (ctrl.backgroundColor == nil || ctrl.backgroundColor == .clear)
        }
    }

    public var visibleCandidateSingleLineCheckForTesting: (allSingleLine: Bool, maxButtonHeight: CGFloat) {
        guard let bar = composingBar else { return (true, 0) }
        let visible = bar.candidateControls.filter { !$0.isHidden }
        let allSingle = visible.allSatisfy { ctrl in
            ctrl.label.lineBreakMode == .byClipping && ctrl.label.numberOfLines == 1
        }
        let maxH = visible.map(\.frame.height).max() ?? 0
        return (allSingle, maxH)
    }

    public func updateContext(_ context: TactImeContext, allCandidates: [String]? = nil) {
        if currentIsChinese != context.isChinese {
            currentIsChinese = context.isChinese
            refreshAppearanceStates()
        }

        let composing = !context.preedit.isEmpty
        if idleStack.isHidden != composing {
            idleStack.isHidden = composing
        }
        guard composing else {
            if let bar = composingBar, !bar.container.isHidden {
                bar.container.isHidden = true
            }
            lastRenderedPreedit = nil
            lastRenderedCandidates = []
            return
        }

        let bar = ensureComposingBar()
        let displayPreedit = context.segmentedPreedit.isEmpty ? context.preedit : context.segmentedPreedit
        let displayCandidates = (allCandidates?.isEmpty == false) ? (allCandidates ?? context.candidates) : context.candidates
        let visibleSlice = Array(displayCandidates.prefix(bar.candidateControls.count))

        if !bar.container.isHidden,
           lastRenderedPreedit == displayPreedit,
           lastRenderedCandidates == visibleSlice {
            updateExpandButtonAppearanceIfNeeded(in: bar)
            return
        }

        lastRenderedPreedit = displayPreedit
        lastRenderedCandidates = visibleSlice
        candidateRenderCountForTesting += 1

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        UIView.performWithoutAnimation {
            if bar.container.isHidden {
                bar.container.isHidden = false
            }
            if bar.preeditLabel.text != displayPreedit {
                bar.preeditLabel.text = displayPreedit
            }
            for (idx, ctrl) in bar.candidateControls.enumerated() {
                if idx < visibleSlice.count {
                    ctrl.update(word: visibleSlice[idx])
                    if ctrl.isHidden { ctrl.isHidden = false }
                } else if !ctrl.isHidden {
                    ctrl.isHidden = true
                }
            }
            if bar.candidatesScroll.contentOffset.x != 0 {
                bar.candidatesScroll.setContentOffset(.zero, animated: false)
            }
            bar.expandButton.isEnabled = !visibleSlice.isEmpty
            bar.candidatesRow.layoutIfNeeded()
        }
        CATransaction.commit()

        updateExpandButtonAppearanceIfNeeded(in: bar)
    }

    public func updateFeedbackStates(hapticEnabled: Bool, soundEnabled: Bool) {
        guard self.hapticEnabled != hapticEnabled || self.soundEnabled != soundEnabled else { return }
        self.hapticEnabled = hapticEnabled
        self.soundEnabled = soundEnabled
        refreshAppearanceStates()
    }

    public func updateStatusBadge(_ badge: String) {
        latestStatusBadge = badge
        menuControl.accessibilityValue = badge
    }

    public func updateMenuActive(_ active: Bool) {
        menuActive = active
        setAccent(active, on: menuControl)
    }

    public func updateHistoryActive(_ active: Bool) {
        historyActive = active
        if let clipControl = actionControls[.clipboard] {
            setAccent(active, on: clipControl)
        }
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

    @objc private func onMenu() { delegate?.toolbarDidTapMenu() }
    @objc private func onSettings() { delegate?.toolbarDidTapSettings() }
    @objc private func onToggleHaptic() { delegate?.toolbarDidTapToggleHaptic() }
    @objc private func onToggleSound() { delegate?.toolbarDidTapToggleSound() }
    @objc private func onDismiss() { delegate?.toolbarDidTapDismissKeyboard() }
    @objc private func onPull() { delegate?.toolbarDidTapPullClipboard() }
    @objc private func onPush() { delegate?.toolbarDidTapPushClipboard() }
    @objc private func onHistory() { delegate?.toolbarDidTapToggleHistory() }
    @objc private func onToggleLang() { delegate?.toolbarDidTapToggleLanguage() }
    @objc private func onToggleCandidateDropdown() { delegate?.toolbarDidTapToggleCandidateDropdown() }
    @objc private func onCandidateTap(_ sender: UIControl) {
        delegate?.toolbarDidSelectCandidate(at: sender.tag)
    }
    @objc private func onCandidateLongPress(_ recognizer: UILongPressGestureRecognizer) {
        guard recognizer.state == .began, let ctrl = recognizer.view as? UIControl else { return }
        delegate?.toolbarDidLongPressCandidate(at: ctrl.tag)
    }
}
