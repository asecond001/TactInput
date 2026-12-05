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
    func toolbarDidTapToggleScript()
    func toolbarDidSelectCandidate(at index: Int)
    func toolbarDidLongPressCandidate(at index: Int)
    func toolbarDidTapToggleCandidateDropdown()
}

public extension CandidateToolbarDelegate {
    func toolbarDidTapToggleScript() {}
}

/// Flat borderless Doubao-style toolbar item button (no circle border, no glass blur).
/// Uses a clean monochrome icon or compact CJK badge with a subtle rounded highlight only when active/pressed.
final class DoubaoToolbarItemControl: UIControl {
    private static let horizontalPadding: CGFloat = 6

    private let label = UILabel()
    private var imageView: UIImageView?
    let fixedWidth: CGFloat?
    let fixedHeight: CGFloat
    private var isActiveState = false
    private var activeTint: UIColor = Self.doubaoAccent
    private var inactiveTint: UIColor = .label
    private var lastAppliedStyle: UIUserInterfaceStyle = .unspecified

    private static let doubaoAccent = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.302, green: 0.545, blue: 1.0, alpha: 1.0)
            : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
    }
    private static let activePillFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.302, green: 0.545, blue: 1.0, alpha: 0.16)
            : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 0.10)
    }
    private static let pressedFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.12)
            : UIColor.black.withAlphaComponent(0.07)
    }

    init(
        title: String?,
        image: UIImage?,
        pointSize: CGFloat = 13,
        fixedWidth: CGFloat? = 32,
        fixedHeight: CGFloat = 32
    ) {
        self.fixedWidth = fixedWidth
        self.fixedHeight = fixedHeight
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        layer.cornerCurve = .continuous
        layer.cornerRadius = 8
        layer.borderWidth = 0

        label.font = .systemFont(ofSize: pointSize, weight: .semibold)
        label.textColor = .label
        label.text = title
        label.textAlignment = .center
        addSubview(label)
        self.image = image

        setContentHuggingPriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .horizontal)
        if let fixedWidth {
            NSLayoutConstraint.activate([
                widthAnchor.constraint(equalToConstant: fixedWidth),
                heightAnchor.constraint(equalToConstant: fixedHeight),
            ])
        } else {
            heightAnchor.constraint(equalToConstant: fixedHeight).isActive = true
        }
        applyTheme(force: true)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.applyTheme(force: true)
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func applyTheme(force: Bool = false) {
        let style = traitCollection.userInterfaceStyle
        guard force || lastAppliedStyle != style else { return }
        lastAppliedStyle = style
        let fg = (isActiveState ? activeTint : inactiveTint).resolvedColor(with: traitCollection)
        label.textColor = fg
        imageView?.tintColor = fg
        let bg: UIColor
        if isHighlighted {
            bg = Self.pressedFill.resolvedColor(with: traitCollection)
        } else if isActiveState {
            bg = Self.activePillFill.resolvedColor(with: traitCollection)
        } else {
            bg = .clear
        }
        backgroundColor = bg
        layer.backgroundColor = bg.cgColor
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            applyTheme(force: true)
        }
    }

    func setActive(_ active: Bool, inactiveColor: UIColor = .label) {
        isActiveState = active
        inactiveTint = inactiveColor
        applyTheme(force: true)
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

    override var intrinsicContentSize: CGSize {
        if let fixedWidth {
            return CGSize(width: fixedWidth, height: fixedHeight)
        }
        let textW = (label.text?.isEmpty == false) ? label.intrinsicContentSize.width : 0
        let iconW = imageView?.image?.size.width ?? 0
        let contentW = max(textW, iconW)
        return CGSize(width: max(32, ceil(contentW) + Self.horizontalPadding * 2), height: fixedHeight)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        applyTheme()
        let textSize = (label.text?.isEmpty == false) ? label.intrinsicContentSize : .zero
        if let imageView, let img = imageView.image {
            let maxW = bounds.width - 8
            let maxH = bounds.height - 8
            let drawW = min(img.size.width > 0 ? img.size.width : maxW, maxW)
            let drawH = min(img.size.height > 0 ? img.size.height : maxH, maxH)
            imageView.frame = CGRect(
                x: (bounds.width - drawW) * 0.5,
                y: (bounds.height - drawH) * 0.5,
                width: drawW,
                height: drawH
            )
        }
        label.frame = CGRect(
            x: (bounds.width - textSize.width) * 0.5,
            y: (bounds.height - textSize.height) * 0.5,
            width: textSize.width,
            height: textSize.height
        )
    }

    override var isHighlighted: Bool {
        didSet {
            applyTheme(force: true)
            alpha = isEnabled ? (isHighlighted ? 0.85 : 1.0) : 0.4
        }
    }

    override var isEnabled: Bool {
        didSet { alpha = isEnabled ? 1.0 : 0.4 }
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
final class CandidateWordControl: UIControl {
    static let horizontalInset: CGFloat = 11
    static let fixedHeight: CGFloat = 26

    private static let firstCandidateColor = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.302, green: 0.545, blue: 1.0, alpha: 1.0)
            : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
    }

    let label = UILabel()
    private(set) var word: String = ""

    init(isFirst: Bool) {
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear
        layer.borderWidth = 0
        layer.borderColor = nil

        label.font = .systemFont(ofSize: isFirst ? 18.5 : 18.0, weight: isFirst ? .semibold : .regular)
        label.textColor = isFirst ? Self.firstCandidateColor : .label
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

/// Top Doubao-aligned borderless flat toolbar & composing candidate strip.
public final class CandidateToolbarView: UIView {
    public weak var delegate: CandidateToolbarDelegate?

    private static let buttonSize: CGFloat = 28
    public static var toolbarButtonDiameterForTesting: CGFloat { buttonSize }

    private static let doubaoAccent = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.302, green: 0.545, blue: 1.0, alpha: 1.0)
            : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
    }

    private var symbols: KeyboardSymbolImages
    private let idleStack = UIStackView()
    private let spacerView = UIView()
    private let bottomHairline = UIView()

    private var menuControl: DoubaoToolbarItemControl
    private var dismissControl: DoubaoToolbarItemControl
    private var currentActions: [KeyboardToolbarAction]
    private var actionControls: [KeyboardToolbarAction: DoubaoToolbarItemControl] = [:]
    public private(set) var pinyinDisplayMode: PinyinDisplayMode

    private var composingBar: ComposingBar?
    private var lastRenderedPreedit: String?
    private var lastRenderedCandidates: [String] = []
    private var lastExpandState: (enabled: Bool, expanded: Bool, symbolsLoaded: Bool)?
    public private(set) var candidateRenderCountForTesting: Int = 0

    private let toastLabel = UILabel()
    private var toastResetWorkItem: DispatchWorkItem?
    private var currentIsChinese = true
    private var currentScriptMode: ChineseScriptMode = .simplified
    private var hapticEnabled = true
    private var soundEnabled = true
    private var menuActive = false
    private var historyActive = false
    private var dropdownExpanded = false
    private var latestStatusBadge = "离线模式"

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

    public init(
        symbols: KeyboardSymbolImages = .empty,
        actions: [KeyboardToolbarAction] = KeyboardToolbarAction.defaultActions,
        pinyinDisplayMode: PinyinDisplayMode = .aboveCandidates
    ) {
        self.symbols = symbols
        self.currentActions = KeyboardToolbarAction.normalized(actions)
        self.pinyinDisplayMode = pinyinDisplayMode
        self.menuControl = Self.makeFlatItem(
            title: symbols[.menu] == nil ? KeyboardSymbolImages.Name.menu.fallbackTitle : nil,
            image: symbols[.menu],
            pointSize: 13
        )
        self.dismissControl = Self.makeFlatItem(
            title: symbols[.keyboardDismiss] == nil ? KeyboardSymbolImages.Name.keyboardDismiss.fallbackTitle : nil,
            image: symbols[.keyboardDismiss],
            pointSize: 13
        )
        super.init(frame: .zero)
        setupViews()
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
        idleStack.spacing = 8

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

        bottomHairline.translatesAutoresizingMaskIntoConstraints = false
        bottomHairline.backgroundColor = UIColor.separator.withAlphaComponent(0.18)

        addSubview(idleStack)
        addSubview(bottomHairline)
        NSLayoutConstraint.activate([
            idleStack.topAnchor.constraint(equalTo: topAnchor),
            idleStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            idleStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            idleStack.bottomAnchor.constraint(equalTo: bottomHairline.topAnchor),

            bottomHairline.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
            bottomHairline.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            bottomHairline.bottomAnchor.constraint(equalTo: bottomAnchor),
            bottomHairline.heightAnchor.constraint(equalToConstant: 0.35),
        ])

        // Transient matte toast banner
        toastLabel.translatesAutoresizingMaskIntoConstraints = false
        toastLabel.font = .systemFont(ofSize: 12, weight: .semibold)
        toastLabel.textColor = .white
        toastLabel.backgroundColor = UIColor(white: 0.12, alpha: 0.90)
        toastLabel.textAlignment = .center
        toastLabel.lineBreakMode = .byTruncatingMiddle
        toastLabel.adjustsFontSizeToFitWidth = true
        toastLabel.minimumScaleFactor = 0.82
        toastLabel.layer.cornerCurve = .continuous
        toastLabel.layer.cornerRadius = 13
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

    public func updateChineseScript(_ script: ChineseScriptMode) {
        guard currentScriptMode != script else { return }
        currentScriptMode = script
        refreshAppearanceStates()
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
            let control = makeControl(for: action)
            actionControls[action] = control
            let targetIndex = min(insertBase + offset, idleStack.arrangedSubviews.count)
            idleStack.insertArrangedSubview(control, at: targetIndex)
        }
    }

    private func makeControl(for action: KeyboardToolbarAction) -> DoubaoToolbarItemControl {
        let title: String?
        let image: UIImage?
        switch action {
        case .languageToggle:
            title = currentIsChinese ? "中" : "EN"
            image = nil
        case .scriptToggle:
            title = currentScriptMode.compactGlyph
            image = nil
        default:
            let sym = symbolName(for: action)
            image = symbols[sym]
            title = image == nil ? sym.fallbackTitle : nil
        }

        let ptSize: CGFloat = (action == .languageToggle || action == .scriptToggle) ? 13 : 13
        let control = Self.makeFlatItem(title: title, image: image, pointSize: ptSize)
        control.accessibilityLabel = action.title
        control.addTarget(self, action: selector(for: action), for: .touchUpInside)
        return control
    }

    private func symbolName(for action: KeyboardToolbarAction) -> KeyboardSymbolImages.Name {
        switch action {
        case .clipboard: return .clipboard
        case .settings: return .settings
        case .languageToggle: return .globe
        case .scriptToggle: return .scriptToggle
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
        case .scriptToggle: return #selector(onToggleScript)
        case .pullClipboard: return #selector(onPull)
        case .pushClipboard: return #selector(onPush)
        case .hapticToggle: return #selector(onToggleHaptic)
        case .soundToggle: return #selector(onToggleSound)
        }
    }

    private static func makeFlatItem(title: String?, image: UIImage?, pointSize: CGFloat) -> DoubaoToolbarItemControl {
        DoubaoToolbarItemControl(
            title: title,
            image: image,
            pointSize: pointSize,
            fixedWidth: buttonSize,
            fixedHeight: buttonSize
        )
    }

    private func ensureComposingBar() -> ComposingBar {
        if let composingBar { return composingBar }

        let container = UIView()
        container.translatesAutoresizingMaskIntoConstraints = false
        container.isHidden = true

        let preeditLabel = UILabel()
        preeditLabel.translatesAutoresizingMaskIntoConstraints = false
        preeditLabel.font = .systemFont(ofSize: 12.5, weight: .medium)
        preeditLabel.textColor = Self.doubaoAccent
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
        divider.backgroundColor = UIColor.separator.withAlphaComponent(0.30)

        let expandButton = makeExpandButton()
        expandButton.addTarget(self, action: #selector(onToggleCandidateDropdown), for: .touchUpInside)

        candidatesRow.addSubview(candidatesClipView)
        candidatesRow.addSubview(divider)
        candidatesRow.addSubview(expandButton)

        container.addSubview(preeditLabel)
        container.addSubview(candidatesRow)

        let candidatesTopBelowPreedit = candidatesRow.topAnchor.constraint(equalTo: preeditLabel.bottomAnchor, constant: 0.5)
        let candidatesTopFullHeight = candidatesRow.topAnchor.constraint(equalTo: container.topAnchor)

        NSLayoutConstraint.activate([
            preeditLabel.topAnchor.constraint(equalTo: container.topAnchor),
            preeditLabel.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 10),
            preeditLabel.trailingAnchor.constraint(equalTo: container.trailingAnchor, constant: -10),
            preeditLabel.heightAnchor.constraint(equalToConstant: 14),

            candidatesRow.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            candidatesRow.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            candidatesRow.bottomAnchor.constraint(equalTo: container.bottomAnchor),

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
            container.bottomAnchor.constraint(equalTo: bottomHairline.topAnchor),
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
        cfg.baseForegroundColor = dropdownExpanded ? Self.doubaoAccent : .label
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

    /// Flat Doubao toolbar renders cleanly on the very first frame; zero glass upgrade needed.
    @discardableResult
    public func upgradeGlassStep() -> Bool {
        false
    }

    /// Installs background-decoded SF Symbols onto all toolbar icons.
    public func applySymbols(_ newSymbols: KeyboardSymbolImages) {
        guard newSymbols.isLoaded, !symbols.isLoaded else { return }
        symbols = newSymbols
        setIcon(.menu, on: menuControl, iconOnly: true)
        setIcon(.keyboardDismiss, on: dismissControl, iconOnly: true)
        for (action, control) in actionControls where action != .languageToggle && action != .scriptToggle {
            setIcon(symbolName(for: action), on: control, iconOnly: true)
        }
        if let bar = composingBar {
            updateExpandButtonAppearanceIfNeeded(in: bar)
        }
    }

    private func setIcon(_ name: KeyboardSymbolImages.Name, on control: DoubaoToolbarItemControl, iconOnly: Bool) {
        if let image = symbols[name] {
            control.image = image
            if iconOnly { control.title = nil }
        } else if iconOnly {
            control.title = name.fallbackTitle
        }
    }

    private func refreshAppearanceStates() {
        menuControl.setActive(menuActive)
        if let clipControl = actionControls[.clipboard] {
            clipControl.setActive(historyActive)
        }
        if let langControl = actionControls[.languageToggle] {
            langControl.title = currentIsChinese ? "中" : "EN"
            langControl.setActive(currentIsChinese)
        }
        if let scriptControl = actionControls[.scriptToggle] {
            scriptControl.title = currentScriptMode.compactGlyph
            scriptControl.setActive(currentScriptMode == .traditional)
        }
        if let hapticControl = actionControls[.hapticToggle] {
            setIcon(hapticEnabled ? .hapticOn : .hapticOff, on: hapticControl, iconOnly: true)
            hapticControl.setActive(false, inactiveColor: hapticEnabled ? .label : .secondaryLabel)
        }
        if let soundControl = actionControls[.soundToggle] {
            setIcon(soundEnabled ? .soundOn : .soundOff, on: soundControl, iconOnly: true)
            soundControl.setActive(false, inactiveColor: soundEnabled ? .label : .secondaryLabel)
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
        menuControl.setActive(active)
    }

    public func updateHistoryActive(_ active: Bool) {
        historyActive = active
        actionControls[.clipboard]?.setActive(active)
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
    @objc private func onToggleScript() { delegate?.toolbarDidTapToggleScript() }
    @objc private func onToggleCandidateDropdown() { delegate?.toolbarDidTapToggleCandidateDropdown() }
    @objc private func onCandidateTap(_ sender: UIControl) {
        delegate?.toolbarDidSelectCandidate(at: sender.tag)
    }
    @objc private func onCandidateLongPress(_ recognizer: UILongPressGestureRecognizer) {
        guard recognizer.state == .began, let ctrl = recognizer.view as? UIControl else { return }
        delegate?.toolbarDidLongPressCandidate(at: ctrl.tag)
    }
}
