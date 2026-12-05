import UIKit

public enum KeyboardPressFeedbackKind: Sendable {
    case standard
    case delete
    case deleteRepeat
    case modifier
}

@MainActor public protocol KeyboardGridDelegate: AnyObject {
    func gridDidBeginKeyPress(_ kind: KeyboardPressFeedbackKind)
    func gridDidProcessTouch(normalizedPoint: CGPoint, timestampMs: UInt64, phase: TactTouchPhase)
    func gridDidTapDirectKey(_ text: String)
    func gridDidTapShift()
    func gridDidTapBackspace()
    func gridDidTapLayerSwitch(_ layer: KeyboardLayer)
    func gridDidTapToggleLanguage()
    func gridDidTapReturn()
    func gridDidTapGlobe()
    func gridDidRequestLoupe(frameInGrid: CGRect, primary: String, swipeSymbol: String?, swipeHighlighted: Bool)
    func gridDidHideLoupe()
    func gridDidUpdateSwipeVariantPopup(anchorFrameInGrid: CGRect, variants: [String], selectedIndex: Int, alignRight: Bool) -> CGRect
    func gridDidChangeSwipeVariantSelection()
    func gridDidSelectSwipeVariant(_ symbol: String)
}

/// Pure UIKit Doubao-aligned 26-key tactile grid supporting:
/// - QWERTY letters + Swipe 3-in-1 (glide typing, spacebar/full-keyboard cursor, `<30°` swipe-up symbols)
/// - Numbers (`123`) & Symbols (`#+=`) layers
/// - Borderless matte keycaps with crisp 1px bottom bevel shadow (zero per-key glass/blur allocations)
public final class KeyboardGridView: UIView, UIInputViewAudioFeedback {
    public weak var delegate: KeyboardGridDelegate?
    public var soundFeedbackEnabled: Bool = true
    public var enableInputClicksWhenVisible: Bool { soundFeedbackEnabled }

    private enum KeyKind {
        case letter(id: String, swipeSymbol: String?)
        case direct(String)
        case shift
        case backspace
        case switchLayer(KeyboardLayer, title: String)
        case languageToggle
        case globe
        case space
        case returnKey
    }

    private struct KeySlot {
        let view: KeycapView
        var kind: KeyKind
    }

    private enum TitleStyle: Equatable {
        case letter
        case uppercaseLetter
        case punctuation
        case function
        case languageToggle(isChinese: Bool)
        case activeModifier
        case space
        case prominentAction
    }

    /// What a keycap currently shows; `configure` is a no-op when this does not change.
    private struct KeycapContent: Equatable {
        var title: String?
        var swipeSymbol: String?
        var icon: KeyboardSymbolImages.Name?
        var style: TitleStyle
    }

    private final class KeycapView: UIView {
        // Shared fonts: re-resolving system fonts for every key on every refresh adds up.
        private static let letterFont = UIFont.systemFont(ofSize: 22.5, weight: .regular)
        private static let uppercaseLetterFont = UIFont.systemFont(ofSize: 20.5, weight: .regular)
        private static let punctuationFont = UIFont.systemFont(ofSize: 18.5, weight: .regular)
        private static let functionFont = UIFont.systemFont(ofSize: 15, weight: .medium)
        private static let langPrimaryFont = UIFont.systemFont(ofSize: 14.5, weight: .semibold)
        private static let langSecondaryFont = UIFont.systemFont(ofSize: 11, weight: .regular)
        private static let prominentActionFont = UIFont.systemFont(ofSize: 15, weight: .semibold)
        private static let spaceFont = UIFont.systemFont(ofSize: 14, weight: .regular)
        private static let subFont = UIFont.systemFont(ofSize: 9, weight: .medium)

        let primaryLabel = UILabel()
        // Only letter keys show a swipe symbol and only 3 keys show an icon, so these
        // subviews are created on demand instead of for all ~34 keys.
        private var subLabel: UILabel?
        private var iconView: UIImageView?
        private var content: KeycapContent?
        private var configuredWithSymbols = false
        private var isFunctionKey = false
        private var isLanguageToggle = false
        private var languageToggleIsChinese = true
        fileprivate var isActiveModifier = false
        private var isProminentAction = false
        private var isHighlighted = false
        private var glassStyle: KeyboardGlassStyle = .regular
        private var lastAppliedStyle: UIUserInterfaceStyle = .unspecified

        override init(frame: CGRect) {
            super.init(frame: frame)
            isUserInteractionEnabled = false
            layer.cornerCurve = .continuous
            layer.cornerRadius = 6.5
            layer.borderWidth = 0
            layer.borderColor = nil
            layer.shadowColor = UIColor.black.cgColor
            layer.shadowRadius = 0.0
            layer.shadowOffset = CGSize(width: 0, height: 1.0)

            primaryLabel.font = Self.letterFont
            primaryLabel.textAlignment = .center
            primaryLabel.textColor = .label
            addSubview(primaryLabel)
            applyTheme(highlighted: false)
            // Light/dark changes are forwarded by KeyboardGridView with a single trait
            // registration instead of one per key.
        }

        func updateGlassStyle(_ style: KeyboardGlassStyle) {
            guard glassStyle != style else { return }
            glassStyle = style
            applyTheme(highlighted: isHighlighted)
        }

        func reapplyTheme() {
            applyTheme(highlighted: isHighlighted)
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("init(coder:) has not been implemented")
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            layer.borderWidth = 0
            if lastAppliedStyle != traitCollection.userInterfaceStyle {
                reapplyTheme()
            }
            let hInset: CGFloat = (isFunctionKey || isLanguageToggle || isActiveModifier || isProminentAction) ? 2.5 : 0
            let hasVisibleSwipeHint = !(subLabel?.isHidden ?? true)
            if hasVisibleSwipeHint {
                primaryLabel.frame = CGRect(x: hInset, y: 4.0, width: max(0, bounds.width - hInset * 2), height: max(0, bounds.height - 4.0))
            } else {
                primaryLabel.frame = CGRect(x: hInset, y: -0.5, width: max(0, bounds.width - hInset * 2), height: bounds.height)
            }
            subLabel?.frame = CGRect(x: 2, y: 2.5, width: max(0, bounds.width - 4), height: 11)
            iconView?.frame = bounds
            // An explicit shadow path avoids an offscreen pass per key when rendering.
            layer.shadowPath = UIBezierPath(roundedRect: bounds, cornerRadius: layer.cornerRadius).cgPath
        }

        private func updateLanguageToggleAttributedText(traits: UITraitCollection) {
            let primaryColor = UIColor.label.resolvedColor(with: traits)
            let secondaryColor = UIColor.secondaryLabel.resolvedColor(with: traits)
            let activeText = languageToggleIsChinese ? "中" : "英"
            let inactiveText = languageToggleIsChinese ? "/英" : "/中"
            let attr = NSMutableAttributedString(
                string: activeText,
                attributes: [.font: Self.langPrimaryFont, .foregroundColor: primaryColor]
            )
            attr.append(NSAttributedString(
                string: inactiveText,
                attributes: [.font: Self.langSecondaryFont, .foregroundColor: secondaryColor]
            ))
            primaryLabel.attributedText = attr
        }

        func configure(_ newContent: KeycapContent, symbols: KeyboardSymbolImages) {
            guard newContent != content || symbols.isLoaded != configuredWithSymbols else { return }
            let previousSubVisible = !(subLabel?.isHidden ?? true)
            content = newContent
            configuredWithSymbols = symbols.isLoaded

            let langToggle: Bool
            let langIsChinese: Bool
            if case let .languageToggle(zh) = newContent.style {
                langToggle = true
                langIsChinese = zh
            } else {
                langToggle = false
                langIsChinese = currentIsChineseFallback(isLanguageToggle: isLanguageToggle, prev: languageToggleIsChinese)
            }
            isLanguageToggle = langToggle
            languageToggleIsChinese = langIsChinese

            // Until the background symbol decode lands, icon keys show a text glyph instead.
            let iconImage = newContent.icon.flatMap { symbols[$0] }
            let title = newContent.title ?? (iconImage == nil ? newContent.icon?.fallbackTitle : nil)
            if langToggle {
                updateLanguageToggleAttributedText(traits: traitCollection)
                primaryLabel.isHidden = false
            } else {
                primaryLabel.attributedText = nil
                primaryLabel.text = title
                primaryLabel.isHidden = title == nil
            }
            let fitsCompactTitle = newContent.style == .function
                || langToggle
                || newContent.style == .activeModifier
                || newContent.style == .prominentAction
            primaryLabel.adjustsFontSizeToFitWidth = fitsCompactTitle
            primaryLabel.minimumScaleFactor = fitsCompactTitle ? 0.55 : 1.0
            primaryLabel.allowsDefaultTighteningForTruncation = fitsCompactTitle

            switch newContent.style {
            case .letter:
                primaryLabel.font = Self.letterFont
                primaryLabel.textColor = .label
            case .uppercaseLetter:
                primaryLabel.font = Self.uppercaseLetterFont
                primaryLabel.textColor = .label
            case .punctuation:
                primaryLabel.font = Self.punctuationFont
                primaryLabel.textColor = .label
            case .function:
                primaryLabel.font = Self.functionFont
                primaryLabel.textColor = .label
            case .languageToggle:
                updateLanguageToggleAttributedText(traits: traitCollection)
            case .activeModifier:
                primaryLabel.font = Self.functionFont
                primaryLabel.textColor = Self.activeModifierForegroundColor.resolvedColor(with: traitCollection)
            case .space:
                primaryLabel.font = Self.spaceFont
                primaryLabel.textColor = .secondaryLabel.withAlphaComponent(0.82)
            case .prominentAction:
                primaryLabel.font = Self.prominentActionFont
                primaryLabel.textColor = .white
            }

            if let swipeSymbol = newContent.swipeSymbol {
                let label = ensureSubLabel()
                label.text = swipeSymbol
                label.isHidden = false
            } else {
                subLabel?.isHidden = true
            }

            let nextSubVisible = !(subLabel?.isHidden ?? true)
            if previousSubVisible != nextSubVisible {
                setNeedsLayout()
            }

            if let iconImage {
                let view = ensureIconView()
                view.image = iconImage
                view.tintColor = (newContent.style == .activeModifier
                    ? Self.activeModifierForegroundColor
                    : UIColor.label).resolvedColor(with: traitCollection)
                view.isHidden = false
            } else {
                iconView?.image = nil
                iconView?.isHidden = true
            }

            let function = newContent.style == .function || langToggle
            let activeModifier = newContent.style == .activeModifier
            let prominent = newContent.style == .prominentAction
            if function != isFunctionKey || activeModifier != isActiveModifier || prominent != isProminentAction {
                isFunctionKey = function
                isActiveModifier = activeModifier
                isProminentAction = prominent
                applyTheme(highlighted: isHighlighted)
            }
        }

        private func currentIsChineseFallback(isLanguageToggle: Bool, prev: Bool) -> Bool {
            isLanguageToggle ? prev : true
        }

        private func ensureSubLabel() -> UILabel {
            if let subLabel { return subLabel }
            let label = UILabel()
            label.font = Self.subFont
            label.textAlignment = .center
            label.textColor = .tertiaryLabel
            label.frame = CGRect(x: 2, y: 2.5, width: max(0, bounds.width - 4), height: 11)
            addSubview(label)
            subLabel = label
            return label
        }

        private func ensureIconView() -> UIImageView {
            if let iconView { return iconView }
            let view = UIImageView()
            view.contentMode = .center
            view.tintColor = .label
            view.frame = bounds
            addSubview(view)
            iconView = view
            return view
        }

        // Doubao-aligned crisp opaque matte palette (uniform in both light and dark modes).
        private static let highlightedLetterFill = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.420, green: 0.435, blue: 0.467, alpha: 1.0)
                : UIColor(red: 0.847, green: 0.875, blue: 0.918, alpha: 1.0)
        }
        private static let functionFill = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.204, green: 0.212, blue: 0.231, alpha: 1.0)
                : UIColor(red: 0.702, green: 0.733, blue: 0.784, alpha: 0.92)
        }
        private static let highlightedFunctionFill = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.314, green: 0.325, blue: 0.349, alpha: 1.0)
                : UIColor.white
        }
        private static let activeModifierFill = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.925, green: 0.933, blue: 0.949, alpha: 1.0)
                : UIColor.white
        }
        private static let activeModifierForegroundColor = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.102, green: 0.110, blue: 0.122, alpha: 1.0)
                : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
        }
        private static let letterFill = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.314, green: 0.325, blue: 0.349, alpha: 1.0)
                : UIColor.white
        }
        private static let prominentFill = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.231, green: 0.510, blue: 0.965, alpha: 1.0)
                : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
        }
        private static let prominentHighlightedFill = UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(red: 0.145, green: 0.388, blue: 0.922, alpha: 1.0)
                : UIColor(red: 0.106, green: 0.329, blue: 0.800, alpha: 1.0)
        }

        override func didMoveToWindow() {
            super.didMoveToWindow()
            if window != nil {
                reapplyTheme()
            }
        }

        func applyTheme(highlighted: Bool) {
            let wasHighlighted = isHighlighted
            isHighlighted = highlighted
            let dark = traitCollection.userInterfaceStyle == .dark
            let resolvedTraits = traitCollection
            lastAppliedStyle = resolvedTraits.userInterfaceStyle
            let fillProvider: UIColor
            if isProminentAction {
                fillProvider = highlighted ? Self.prominentHighlightedFill : Self.prominentFill
            } else if highlighted {
                fillProvider = isFunctionKey ? Self.highlightedFunctionFill : Self.highlightedLetterFill
            } else if isActiveModifier {
                fillProvider = Self.activeModifierFill
            } else if isFunctionKey {
                fillProvider = Self.functionFill
            } else {
                fillProvider = Self.letterFill
            }
            let resolvedFill = fillProvider.resolvedColor(with: resolvedTraits)
            let resolvedActiveTint = (isActiveModifier
                ? Self.activeModifierForegroundColor
                : UIColor.label).resolvedColor(with: resolvedTraits)
            let applyColors = {
                self.backgroundColor = resolvedFill
                self.layer.backgroundColor = resolvedFill.cgColor
                self.layer.borderWidth = 0
                self.layer.borderColor = nil
                self.layer.shadowOpacity = dark ? 0.45 : 0.24
                if self.isLanguageToggle {
                    self.updateLanguageToggleAttributedText(traits: resolvedTraits)
                } else if !self.isProminentAction && (self.isFunctionKey || self.isActiveModifier) {
                    self.primaryLabel.textColor = resolvedActiveTint
                    self.iconView?.tintColor = resolvedActiveTint
                }
            }
            if wasHighlighted && !highlighted && window != nil {
                UIView.animate(withDuration: 0.08, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction]) {
                    applyColors()
                }
            } else {
                CATransaction.begin()
                CATransaction.setDisableActions(true)
                self.layer.removeAnimation(forKey: "backgroundColor")
                applyColors()
                CATransaction.commit()
            }
        }
    }

    /// Symbol images for shift/backspace/globe, decoded off the main thread and installed via
    /// `applySymbols(_:)`; text glyphs stand in until then.
    private var symbols: KeyboardSymbolImages
    /// Keycap views are pooled across layer switches instead of being destroyed and rebuilt.
    private var keycapPool: [KeycapView] = []
    private var slots: [KeySlot] = []
    private var currentLayer: KeyboardLayer = .letters
    private var currentShift: KeyboardShiftState = .off
    private var showGlobeKey: Bool = true
    private var isChineseMode: Bool = true
    private var currentReturnKeyType: UIReturnKeyType = .default
    private var swipeHintsEnabled = false
    private var swipeUpSymbolEnabled = true
    private var glideTypingEnabled = false
    private var glassStyle: KeyboardGlassStyle = .regular
    private var lastAppliedStyle: UIUserInterfaceStyle = .unspecified

    private struct SwipeVariantState {
        let keyFrameInGrid: CGRect
        let variants: [String]
        let defaultIndex: Int
        let alignRight: Bool
        var selectedIndex: Int
        var popupFrameInGrid: CGRect
    }

    private let glideTrailLayer = CAShapeLayer()
    private var trailPoints: [CGPoint] = []
    private var activeTouch: UITouch?
    private var activeTouchStart: CGPoint?
    private var activeTouchStartMs: UInt64 = 0
    private var activeSlotIndex: Int?
    private var activeIsGestureManaged = false
    private var activeHasMovedSignificantly = false
    private var activeDownRawNormalizedPoint: CGPoint?
    private var activeDownNormalizedPoint: CGPoint?
    private var swipeVariantState: SwipeVariantState?
    private var backspaceRepeatTimer: Timer?

    private static let canonicalKeyRects: [String: CGRect] = {
        var rects: [String: CGRect] = [:]
        let keyW: CGFloat = 36
        let keyH: CGFloat = 54
        let row0 = ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]
        for (i, id) in row0.enumerated() {
            rects[id] = CGRect(x: CGFloat(i) * keyW, y: 0, width: keyW, height: keyH)
        }
        let row1 = ["a", "s", "d", "f", "g", "h", "j", "k", "l"]
        for (i, id) in row1.enumerated() {
            rects[id] = CGRect(x: 18 + CGFloat(i) * keyW, y: keyH, width: keyW, height: keyH)
        }
        let row2 = ["z", "x", "c", "v", "b", "n", "m"]
        for (i, id) in row2.enumerated() {
            rects[id] = CGRect(x: 54 + CGFloat(i) * keyW, y: keyH * 2, width: keyW, height: keyH)
        }
        rects["space"] = CGRect(x: 72, y: keyH * 3, width: 216, height: keyH)
        return rects
    }()

    private let row0Letters: [(String, String)] = [
        ("q","1"),("w","2"),("e","3"),("r","4"),("t","5"),
        ("y","6"),("u","7"),("i","8"),("o","9"),("p","0"),
    ]
    private let row1Letters: [(String, String)] = [
        ("a","@"),("s","#"),("d","$"),("f","%"),("g","&"),
        ("h","*"),("j","-"),("k","+"),("l","="),
    ]
    private let row2Letters: [(String, String)] = [
        ("z","!"),("x","?"),("c",","),("v","."),("b","/"),
        ("n",":"),("m",";"),
    ]

    private let row0Numbers = ["1","2","3","4","5","6","7","8","9","0"]
    private let row1Numbers = ["-","/",":",";","(",")","$","&","@","\""]
    private let row2Numbers = [".",",","?","!","'","、","。"]

    private let row0Symbols = ["[","]","{","}","#","%","^","*","+","="]
    private let row1Symbols = ["_","\\","|","~","<",">","€","£","¥","·"]
    private let row2Symbols = [".",",","?","!","'","“","”"]

    /// Keys are built on the first `configure(...)`, once the host's globe-key requirement
    /// is known, so cold start never builds the layout twice.
    public init(symbols: KeyboardSymbolImages = .empty, glassStyle: KeyboardGlassStyle = .regular) {
        self.symbols = symbols
        self.glassStyle = glassStyle
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear
        isMultipleTouchEnabled = true

        glideTrailLayer.strokeColor = UIColor.systemBlue.withAlphaComponent(0.75).cgColor
        glideTrailLayer.fillColor = UIColor.clear.cgColor
        glideTrailLayer.lineWidth = 5.5
        glideTrailLayer.lineCap = .round
        glideTrailLayer.lineJoin = .round
        glideTrailLayer.shadowColor = UIColor.systemBlue.cgColor
        glideTrailLayer.shadowOpacity = 0.25
        glideTrailLayer.shadowRadius = 3
        glideTrailLayer.shadowOffset = .zero
        glideTrailLayer.zPosition = 1000
        layer.addSublayer(glideTrailLayer)

        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            for keycap in self.keycapPool {
                keycap.reapplyTheme()
            }
        }
    }

    public func updateGlassStyle(_ style: KeyboardGlassStyle) {
        guard glassStyle != style else { return }
        glassStyle = style
        for keycap in keycapPool {
            keycap.updateGlassStyle(style)
        }
    }

    public func updateGestureModes(swipeUpEnabled: Bool, glideEnabled: Bool) {
        let resolvedGlide = swipeUpEnabled ? false : glideEnabled
        let changed = (swipeUpSymbolEnabled != swipeUpEnabled) || (glideTypingEnabled != resolvedGlide)
        swipeUpSymbolEnabled = swipeUpEnabled
        glideTypingEnabled = resolvedGlide
        if !resolvedGlide {
            updateGlideTrail(active: false)
        }
        if changed {
            refreshLabels()
        }
    }

    public var isGlideTrailAboveKeycaps: Bool {
        let maxKeycapZ = keycapPool.map(\.layer.zPosition).max() ?? 0
        return glideTrailLayer.zPosition > maxKeycapZ
    }

    public func resolvedLetterKeycapLuminances(for traits: UITraitCollection? = nil) -> [CGFloat] {
        slots.compactMap { slot in
            guard case .letter = slot.kind, !slot.view.isHidden,
                  let bg = slot.view.backgroundColor else { return nil }
            let effectiveTraits = traits ?? slot.view.traitCollection
            var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
            bg.resolvedColor(with: effectiveTraits).getRed(&r, green: &g, blue: &b, alpha: &a)
            return 0.2126 * r + 0.7152 * g + 0.0722 * b
        }
    }

    public var allKeycapsHaveZeroBorderForTesting: Bool {
        slots.filter { !$0.view.isHidden }.allSatisfy { $0.view.layer.borderWidth == 0 }
    }

    public func resolvedLetterKeycapLayerAlphas() -> [CGFloat] {
        slots.compactMap { slot in
            guard case .letter = slot.kind, !slot.view.isHidden,
                  let bg = slot.view.layer.backgroundColor else { return nil }
            return bg.alpha
        }
    }

    public static func returnKeyPresentation(for type: UIReturnKeyType, isChinese: Bool) -> (title: String, prominent: Bool) {
        switch type {
        case .go: return (isChinese ? "前往" : "go", true)
        case .google, .search, .yahoo: return (isChinese ? "搜索" : "search", true)
        case .join: return (isChinese ? "加入" : "join", true)
        case .next: return (isChinese ? "下一项" : "next", false)
        case .route: return (isChinese ? "路线" : "route", true)
        case .send: return (isChinese ? "发送" : "send", true)
        case .done: return (isChinese ? "完成" : "done", true)
        case .emergencyCall: return (isChinese ? "紧急呼叫" : "emergency", true)
        case .continue: return (isChinese ? "继续" : "continue", true)
        case .default: return (isChinese ? "换行" : "return", false)
        @unknown default: return (isChinese ? "换行" : "return", false)
        }
    }

    public var bottomRowTitlesForTesting: [String] {
        let nonBottomCount: Int
        switch currentLayer {
        case .letters: nonBottomCount = 10 + 9 + 9
        case .numbers, .symbols: nonBottomCount = 10 + 10 + 9
        }
        guard slots.count > nonBottomCount else { return [] }
        return slots[nonBottomCount...].map { slot in
            switch slot.kind {
            case let .letter(id, _): return id
            case let .direct(txt): return txt
            case .shift: return "shift"
            case .backspace: return "backspace"
            case .switchLayer(_, let title): return title
            case .languageToggle: return isChineseMode ? "中/英" : "英/中"
            case .globe: return "globe"
            case .space: return "space"
            case .returnKey:
                return Self.returnKeyPresentation(for: currentReturnKeyType, isChinese: isChineseMode).title
            }
        }
    }

    public func slotIndexForTesting(at point: CGPoint) -> Int? {
        slotIndex(at: point)
    }

    public func slotFrameForTesting(at index: Int) -> CGRect? {
        guard index >= 0 && index < slots.count else { return nil }
        return slots[index].view.frame
    }

    public func normalizedPointForTesting(at point: CGPoint, slotIndex idx: Int) -> CGPoint {
        let raw = normalizePoint(point)
        guard idx >= 0 && idx < slots.count else { return raw }
        return alignedDownNormalizedPoint(forRaw: raw, slot: slots[idx])
    }

    public var spaceKeyTitleForTesting: String? {
        slots.first { slot in
            if case .space = slot.kind { return true }
            return false
        }?.view.primaryLabel.text
    }

    public var isShiftActiveStyleForTesting: Bool {
        slots.first { slot in
            if case .shift = slot.kind { return true }
            return false
        }?.view.isActiveModifier ?? false
    }

    public override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            syncKeycapsToCurrentTraitsIfNeeded(force: true)
        }
    }

    private func syncKeycapsToCurrentTraitsIfNeeded(force: Bool = false) {
        let style = traitCollection.userInterfaceStyle
        guard force || lastAppliedStyle != style else { return }
        lastAppliedStyle = style
        for keycap in keycapPool {
            keycap.reapplyTheme()
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    public func configure(
        layer newLayer: KeyboardLayer,
        shift: KeyboardShiftState,
        isChinese: Bool,
        needsGlobeKey: Bool,
        returnKeyType: UIReturnKeyType = .default
    ) {
        // The punctuation key's output depends on the language, so a language change
        // re-derives the slot list too (rebuilding is cheap now that keycaps are pooled).
        let needsRebuild = slots.isEmpty
            || currentLayer != newLayer
            || showGlobeKey != needsGlobeKey
            || isChineseMode != isChinese
        let needsRelabel = needsRebuild
            || currentShift != shift
            || currentReturnKeyType != returnKeyType
        currentLayer = newLayer
        currentShift = shift
        isChineseMode = isChinese
        showGlobeKey = needsGlobeKey
        currentReturnKeyType = returnKeyType

        // Called on every context update and textDidChange; skip all work when nothing changed.
        if needsRebuild {
            rebuildSlots()
            setNeedsLayout()
        } else if needsRelabel {
            refreshLabels()
        }
    }

    /// Shows the small swipe-up symbol in each letter key's corner. Off for the first frame:
    /// those 26 extra labels were a large share of first-frame key building and layout, and
    /// they are only hints — swipe-up input and the loupe read the symbol from `KeyKind`.
    /// Returns false when the hints were already on.
    @discardableResult
    public func enableSwipeHints() -> Bool {
        guard !swipeHintsEnabled else { return false }
        swipeHintsEnabled = true
        refreshLabels()
        return true
    }

    /// Swaps the text placeholders on shift/backspace/globe for SF Symbols. Idempotent.
    public func applySymbols(_ newSymbols: KeyboardSymbolImages) {
        guard newSymbols.isLoaded, !symbols.isLoaded else { return }
        symbols = newSymbols
        refreshLabels()
    }

    public func updateGlideTrail(active: Bool) {
        if !active {
            trailPoints.removeAll()
            glideTrailLayer.path = nil
        }
    }

    private func rebuildSlots() {
        // Startup diagnostics: the first build creates every keycap view.
        let firstBuild = keycapPool.isEmpty && StartupDiagnostics.isEnabled
        let started = CFAbsoluteTimeGetCurrent()
        slots.removeAll(keepingCapacity: true)
        defer {
            // Park unused pooled keycaps instead of destroying them.
            for idx in slots.count..<keycapPool.count {
                keycapPool[idx].isHidden = true
                keycapPool[idx].applyTheme(highlighted: false)
            }
        }

        switch currentLayer {
        case .letters:
            for (ch, sym) in row0Letters { addSlot(.letter(id: ch, swipeSymbol: sym)) }
            for (ch, sym) in row1Letters { addSlot(.letter(id: ch, swipeSymbol: sym)) }
            addSlot(.shift)
            for (ch, sym) in row2Letters { addSlot(.letter(id: ch, swipeSymbol: sym)) }
            addSlot(.backspace)
            addSlot(.switchLayer(.numbers, title: "123"))
            if showGlobeKey { addSlot(.globe) }
            addSlot(.languageToggle)
            addSlot(.direct(isChineseMode ? "，" : ","))
            addSlot(.space)
            addSlot(.direct(isChineseMode ? "。" : "."))
            addSlot(.returnKey)

        case .numbers:
            for s in row0Numbers { addSlot(.direct(s)) }
            for s in row1Numbers { addSlot(.direct(s)) }
            addSlot(.switchLayer(.symbols, title: "#+="))
            for s in row2Numbers { addSlot(.direct(s)) }
            addSlot(.backspace)
            addSlot(.switchLayer(.letters, title: "ABC"))
            if showGlobeKey { addSlot(.globe) }
            addSlot(.languageToggle)
            addSlot(.space)
            addSlot(.direct(isChineseMode ? "，" : ","))
            addSlot(.returnKey)

        case .symbols:
            for s in row0Symbols { addSlot(.direct(s)) }
            for s in row1Symbols { addSlot(.direct(s)) }
            addSlot(.switchLayer(.numbers, title: "123"))
            for s in row2Symbols { addSlot(.direct(s)) }
            addSlot(.backspace)
            addSlot(.switchLayer(.letters, title: "ABC"))
            if showGlobeKey { addSlot(.globe) }
            addSlot(.languageToggle)
            addSlot(.space)
            addSlot(.direct("@"))
            addSlot(.returnKey)
        }
        let labelsStarted = CFAbsoluteTimeGetCurrent()
        refreshLabels()
        if firstBuild {
            StartupDiagnostics.log(
                "    grid.keycaps=\(StartupDiagnostics.ms(since: started, until: labelsStarted))ms grid.labels=\(StartupDiagnostics.ms(since: labelsStarted))ms"
            )
        }
    }

    private func addSlot(_ kind: KeyKind) {
        let idx = slots.count
        let view: KeycapView
        if idx < keycapPool.count {
            view = keycapPool[idx]
            view.isHidden = false
        } else {
            let created = CFAbsoluteTimeGetCurrent()
            view = KeycapView(frame: .zero)
            view.updateGlassStyle(glassStyle)
            if keycapPool.isEmpty {
                // Startup diagnostics: the first keycap also resolves the shared fonts.
                StartupDiagnostics.log("    grid.first keycap=\(StartupDiagnostics.ms(since: created))ms")
            }
            addSubview(view)
            view.reapplyTheme()
            keycapPool.append(view)
        }
        slots.append(KeySlot(view: view, kind: kind))
    }

    private func refreshLabels() {
        for slot in slots {
            slot.view.configure(content(for: slot.kind), symbols: symbols)
        }
    }

    private func content(for kind: KeyKind) -> KeycapContent {
        switch kind {
        case let .letter(id, swipe):
            let display = currentShift == .off ? id.lowercased() : id.uppercased()
            let showSwipe = swipeHintsEnabled && swipeUpSymbolEnabled
            return KeycapContent(
                title: display,
                swipeSymbol: showSwipe ? swipe : nil,
                icon: nil,
                style: currentShift == .off ? .letter : .uppercaseLetter
            )
        case let .direct(txt):
            return KeycapContent(
                title: txt,
                swipeSymbol: nil,
                icon: nil,
                style: currentLayer == .letters ? .punctuation : .uppercaseLetter
            )
        case .shift:
            let icon: KeyboardSymbolImages.Name
            switch currentShift {
            case .off: icon = .shift
            case .shifted: icon = .shiftFill
            case .capsLock: icon = .capsLock
            }
            let style: TitleStyle = currentShift == .off ? .function : .activeModifier
            return KeycapContent(title: nil, swipeSymbol: nil, icon: icon, style: style)
        case .backspace:
            return KeycapContent(title: nil, swipeSymbol: nil, icon: .backspace, style: .function)
        case let .switchLayer(_, title):
            return KeycapContent(title: title, swipeSymbol: nil, icon: nil, style: .function)
        case .languageToggle:
            return KeycapContent(title: isChineseMode ? "中/英" : "英/中", swipeSymbol: nil, icon: nil, style: .languageToggle(isChinese: isChineseMode))
        case .globe:
            return KeycapContent(title: nil, swipeSymbol: nil, icon: .globe, style: .function)
        case .space:
            return KeycapContent(title: isChineseMode ? "空格" : "space", swipeSymbol: nil, icon: nil, style: .space)
        case .returnKey:
            let pres = Self.returnKeyPresentation(for: currentReturnKeyType, isChinese: isChineseMode)
            return KeycapContent(title: pres.title, swipeSymbol: nil, icon: nil, style: pres.prominent ? .prominentAction : .function)
        }
    }

    public override func layoutSubviews() {
        super.layoutSubviews()
        syncKeycapsToCurrentTraitsIfNeeded()
        glideTrailLayer.frame = bounds
        glideTrailLayer.zPosition = 1000
        guard bounds.width > 40, bounds.height > 80 else { return }

        let hPad: CGFloat = 3.0
        let vPad: CGFloat = 4
        let colGap: CGFloat = 5.5
        let rowGap: CGFloat = 9.5
        let totalW = bounds.width - hPad * 2
        let rowH = (bounds.height - vPad * 2 - rowGap * 3) / 4.0

        func placeRow(_ indices: [Int], widths: [CGFloat], y: CGFloat, startX: CGFloat) {
            var x = startX
            for (idxPos, slotIdx) in indices.enumerated() where slotIdx < slots.count {
                let w = widths[idxPos]
                slots[slotIdx].view.frame = CGRect(x: x, y: y, width: w, height: rowH)
                x += w + colGap
            }
        }

        let unitW = (totalW - colGap * 9) / 10.0
        let y0 = vPad
        let y1 = vPad + (rowH + rowGap)
        let y2 = vPad + (rowH + rowGap) * 2
        let y3 = vPad + (rowH + rowGap) * 3

        var cursor = 0
        // Row 0: 10 equal keys
        let r0Count = 10
        placeRow(Array(cursor..<(cursor + r0Count)), widths: Array(repeating: unitW, count: r0Count), y: y0, startX: hPad)
        cursor += r0Count

        // Row 1: 9 keys (letters) or 10 keys (numbers/symbols)
        let r1Count = currentLayer == .letters ? 9 : 10
        let r1StartX = currentLayer == .letters ? hPad + (unitW + colGap) * 0.5 : hPad
        placeRow(Array(cursor..<(cursor + r1Count)), widths: Array(repeating: unitW, count: r1Count), y: y1, startX: r1StartX)
        cursor += r1Count

        // Row 2: mod + 7 keys + backspace
        let midCount = 7
        let funcW = (totalW - CGFloat(midCount) * unitW - CGFloat(midCount + 1) * colGap) * 0.5
        var r2Widths = [funcW]
        r2Widths.append(contentsOf: Array(repeating: unitW, count: midCount))
        r2Widths.append(funcW)
        placeRow(Array(cursor..<(cursor + 2 + midCount)), widths: r2Widths, y: y2, startX: hPad)
        cursor += 2 + midCount

        // Row 3 (Doubao 26-key bottom row):
        // - letters: 123 + [globe] + 中/英 + comma + space + period + return
        // - numbers/symbols: ABC/123 + [globe] + 中/英 + space + punct + return
        let remaining = slots.count - cursor
        if currentLayer == .letters, remaining >= 6 {
            let layerW = showGlobeKey ? unitW * 1.20 : unitW * 1.25
            let globeW: CGFloat = showGlobeKey ? unitW * 1.00 : 0
            let langW = showGlobeKey ? unitW * 1.15 : unitW * 1.22
            let commaW = showGlobeKey ? unitW * 0.90 : unitW * 0.95
            let periodW = showGlobeKey ? unitW * 0.90 : unitW * 0.95
            let retW = showGlobeKey ? unitW * 1.65 : unitW * 1.75
            let gapCount = CGFloat(remaining - 1)
            let spaceW = max(56, totalW - layerW - globeW - langW - commaW - periodW - retW - gapCount * colGap)
            var widths: [CGFloat] = [layerW]
            if showGlobeKey { widths.append(globeW) }
            widths.append(contentsOf: [langW, commaW, spaceW, periodW, retW])
            placeRow(Array(cursor..<slots.count), widths: widths, y: y3, startX: hPad)
        } else if remaining >= 5 {
            let layerW = unitW * 1.28
            let globeW: CGFloat = showGlobeKey ? unitW * 1.02 : 0
            let langW = unitW * 1.18
            let punctW = unitW * 1.05
            let retW = unitW * 1.75
            let gapCount = CGFloat(remaining - 1)
            let spaceW = max(56, totalW - layerW - globeW - langW - punctW - retW - gapCount * colGap)
            var widths: [CGFloat] = [layerW]
            if showGlobeKey { widths.append(globeW) }
            widths.append(contentsOf: [langW, spaceW, punctW, retW])
            placeRow(Array(cursor..<slots.count), widths: widths, y: y3, startX: hPad)
        }
    }

    // MARK: - Touch Tracking

    public override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            if activeTouch != nil {
                let inMultiStepGesture = swipeVariantState != nil || trailPoints.count >= 2 || activeHasMovedSignificantly
                if inMultiStepGesture {
                    continue
                }
                commitActiveTapForRollover(at: Self.tsMs(touch.timestamp))
            }
            beginTrackingTouch(touch)
        }
    }

    private func beginTrackingTouch(_ touch: UITouch) {
        let pt = touch.location(in: self)
        guard let idx = slotIndex(at: pt) else {
            activeTouch = nil
            activeSlotIndex = nil
            activeIsGestureManaged = false
            return
        }

        activeTouch = touch
        activeTouchStart = pt
        activeTouchStartMs = Self.tsMs(touch.timestamp)
        activeSlotIndex = idx
        activeHasMovedSignificantly = false
        activeDownRawNormalizedPoint = nil
        activeDownNormalizedPoint = nil

        let slot = slots[idx]
        slot.view.applyTheme(highlighted: true)

        switch slot.kind {
        case let .letter(id, swipeSym):
            activeIsGestureManaged = true
            delegate?.gridDidBeginKeyPress(.standard)
            trailPoints = glideTypingEnabled ? [pt] : []
            glideTrailLayer.path = nil
            delegate?.gridDidRequestLoupe(
                frameInGrid: slot.view.frame,
                primary: currentShift == .off ? id.lowercased() : id.uppercased(),
                swipeSymbol: swipeUpSymbolEnabled ? swipeSym : nil,
                swipeHighlighted: false
            )
            let rawNorm = normalizePoint(pt)
            let alignedNorm = alignedDownNormalizedPoint(forRaw: rawNorm, slot: slot)
            activeDownRawNormalizedPoint = rawNorm
            activeDownNormalizedPoint = alignedNorm
            delegate?.gridDidProcessTouch(
                normalizedPoint: alignedNorm,
                timestampMs: activeTouchStartMs,
                phase: .down
            )
        case .space:
            activeIsGestureManaged = true
            delegate?.gridDidBeginKeyPress(.modifier)
            let rawNorm = normalizePoint(pt)
            let alignedNorm = alignedDownNormalizedPoint(forRaw: rawNorm, slot: slot)
            activeDownRawNormalizedPoint = rawNorm
            activeDownNormalizedPoint = alignedNorm
            delegate?.gridDidProcessTouch(
                normalizedPoint: alignedNorm,
                timestampMs: activeTouchStartMs,
                phase: .down
            )
        case .backspace:
            activeIsGestureManaged = false
            delegate?.gridDidBeginKeyPress(.delete)
            delegate?.gridDidTapBackspace()
            startBackspaceRepeat()
        case let .direct(text):
            activeIsGestureManaged = false
            delegate?.gridDidBeginKeyPress(.standard)
            delegate?.gridDidRequestLoupe(
                frameInGrid: slot.view.frame,
                primary: text,
                swipeSymbol: nil,
                swipeHighlighted: false
            )
        case .shift, .switchLayer, .languageToggle, .globe, .returnKey:
            activeIsGestureManaged = false
            delegate?.gridDidBeginKeyPress(.modifier)
        }
    }

    private func commitActiveTapForRollover(at timestampMs: UInt64) {
        stopBackspaceRepeat()
        delegate?.gridDidHideLoupe()

        if activeIsGestureManaged {
            let commitNorm = activeDownNormalizedPoint ?? normalizePoint(activeTouchStart ?? .zero)
            let commitTs = max(activeTouchStartMs + 20, timestampMs)
            cleanupTouch()
            delegate?.gridDidProcessTouch(
                normalizedPoint: commitNorm,
                timestampMs: commitTs,
                phase: .up
            )
            return
        }

        let kind = activeSlotIndex.flatMap { $0 < slots.count ? slots[$0].kind : nil }
        cleanupTouch()
        if let kind {
            dispatchDirectTap(for: kind)
        }
    }

    private func dispatchDirectTap(for kind: KeyKind) {
        switch kind {
        case let .direct(text):
            delegate?.gridDidTapDirectKey(text)
        case .shift:
            delegate?.gridDidTapShift()
        case let .switchLayer(target, _):
            delegate?.gridDidTapLayerSwitch(target)
        case .languageToggle:
            delegate?.gridDidTapToggleLanguage()
        case .globe:
            delegate?.gridDidTapGlobe()
        case .returnKey:
            delegate?.gridDidTapReturn()
        case .backspace, .letter, .space:
            break
        }
    }

    public override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let touch = activeTouch, touches.contains(touch) else { return }
        let pt = touch.location(in: self)

        if let start = activeTouchStart, hypot(pt.x - start.x, pt.y - start.y) >= 14 {
            activeHasMovedSignificantly = true
        }

        guard activeIsGestureManaged else { return }

        if var variantState = swipeVariantState, let start = activeTouchStart {
            let dy = pt.y - start.y
            if dy > -8 {
                swipeVariantState = nil
                if let idx = activeSlotIndex, idx < slots.count,
                   case let .letter(id, swipeSym) = slots[idx].kind {
                    delegate?.gridDidRequestLoupe(
                        frameInGrid: slots[idx].view.frame,
                        primary: currentShift == .off ? id.lowercased() : id.uppercased(),
                        swipeSymbol: swipeUpSymbolEnabled ? swipeSym : nil,
                        swipeHighlighted: false
                    )
                } else {
                    delegate?.gridDidHideLoupe()
                }
            } else {
                let nextIdx: Int
                if abs(pt.x - start.x) <= 16 || variantState.popupFrameInGrid.width <= 1 {
                    nextIdx = variantState.defaultIndex
                } else {
                    let ratio = (pt.x - variantState.popupFrameInGrid.minX) / variantState.popupFrameInGrid.width
                    let clamped = max(0, min(0.9999, ratio))
                    nextIdx = min(variantState.variants.count - 1, max(0, Int(clamped * CGFloat(variantState.variants.count))))
                }
                if nextIdx != variantState.selectedIndex {
                    variantState.selectedIndex = nextIdx
                    delegate?.gridDidChangeSwipeVariantSelection()
                }
                if let updatedFrame = delegate?.gridDidUpdateSwipeVariantPopup(
                    anchorFrameInGrid: variantState.keyFrameInGrid,
                    variants: variantState.variants,
                    selectedIndex: variantState.selectedIndex,
                    alignRight: variantState.alignRight
                ) {
                    variantState.popupFrameInGrid = updatedFrame
                }
                swipeVariantState = variantState
                return
            }
        }

        if let start = activeTouchStart, let idx = activeSlotIndex, idx < slots.count,
           case let .letter(id, swipeSym) = slots[idx].kind {
            let dy = pt.y - start.y
            let dx = pt.x - start.x
            let dist = hypot(dx, dy)
            let verticalAngle = dy < 0 ? atan2(abs(dx), -dy) * 180.0 / .pi : 90.0

            if swipeUpSymbolEnabled && currentLayer == .letters && dy <= -18 && verticalAngle < 35.0 {
                let catalog = SwipeUpSymbolCatalog.variants(for: id, isChinese: isChineseMode)
                if !catalog.isEmpty {
                    let alignRight = slots[idx].view.frame.midX > bounds.width * 0.55
                    let displayVariants = alignRight ? Array(catalog.reversed()) : catalog
                    let defaultIdx = alignRight ? (displayVariants.count - 1) : 0
                    let popupFrame = delegate?.gridDidUpdateSwipeVariantPopup(
                        anchorFrameInGrid: slots[idx].view.frame,
                        variants: displayVariants,
                        selectedIndex: defaultIdx,
                        alignRight: alignRight
                    ) ?? .zero
                    swipeVariantState = SwipeVariantState(
                        keyFrameInGrid: slots[idx].view.frame,
                        variants: displayVariants,
                        defaultIndex: defaultIdx,
                        alignRight: alignRight,
                        selectedIndex: defaultIdx,
                        popupFrameInGrid: popupFrame
                    )
                    delegate?.gridDidChangeSwipeVariantSelection()
                    return
                }
            }

            if glideTypingEnabled {
                if dist >= 20 {
                    delegate?.gridDidHideLoupe()
                }
                if trailPoints.isEmpty {
                    trailPoints = [start]
                }
                if dist >= 12 || trailPoints.count > 1 {
                    trailPoints.append(pt)
                    if trailPoints.count > 56 {
                        trailPoints.removeFirst(trailPoints.count - 56)
                    }
                    updateTrailPath()
                }
            } else {
                let swipeReady = swipeUpSymbolEnabled && swipeSym != nil && dist >= 20 && verticalAngle < 30.0
                delegate?.gridDidRequestLoupe(
                    frameInGrid: slots[idx].view.frame,
                    primary: currentShift == .off ? id.lowercased() : id.uppercased(),
                    swipeSymbol: swipeUpSymbolEnabled ? swipeSym : nil,
                    swipeHighlighted: swipeReady
                )
            }
        }

        let movedNorm = adjustedNormalizedPoint(forRaw: normalizePoint(pt))
        delegate?.gridDidProcessTouch(
            normalizedPoint: movedNorm,
            timestampMs: Self.tsMs(touch.timestamp),
            phase: .move
        )
    }

    public override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let touch = activeTouch, touches.contains(touch) else { return }
        stopBackspaceRepeat()
        delegate?.gridDidHideLoupe()
        if let variantState = swipeVariantState {
            let symbol = variantState.variants[variantState.selectedIndex]
            cleanupTouch()
            delegate?.gridDidSelectSwipeVariant(symbol)
            return
        }

        let pt = touch.location(in: self)

        if activeIsGestureManaged {
            let endNorm = adjustedNormalizedPoint(forRaw: normalizePoint(pt))
            let isSimpleTap = trailPoints.count < 2
            let endTs = isSimpleTap
                ? max(Self.tsMs(touch.timestamp), activeTouchStartMs + 16)
                : Self.tsMs(touch.timestamp)
            cleanupTouch()
            delegate?.gridDidProcessTouch(
                normalizedPoint: endNorm,
                timestampMs: endTs,
                phase: .up
            )
            return
        }

        let kind = activeSlotIndex.flatMap { $0 < slots.count ? slots[$0].kind : nil }
        cleanupTouch()
        if let kind {
            dispatchDirectTap(for: kind)
        }
    }

    public override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let touch = activeTouch, touches.contains(touch) else { return }
        stopBackspaceRepeat()
        delegate?.gridDidHideLoupe()
        if activeIsGestureManaged {
            let pt = touch.location(in: self)
            delegate?.gridDidProcessTouch(
                normalizedPoint: adjustedNormalizedPoint(forRaw: normalizePoint(pt)),
                timestampMs: Self.tsMs(touch.timestamp),
                phase: .cancel
            )
        }
        cleanupTouch()
    }

    private func cleanupTouch() {
        if let idx = activeSlotIndex, idx < slots.count {
            slots[idx].view.applyTheme(highlighted: false)
        }
        activeTouch = nil
        activeSlotIndex = nil
        activeTouchStart = nil
        activeTouchStartMs = 0
        activeIsGestureManaged = false
        activeHasMovedSignificantly = false
        activeDownRawNormalizedPoint = nil
        activeDownNormalizedPoint = nil
        swipeVariantState = nil
        trailPoints.removeAll()
        glideTrailLayer.path = nil
    }

    private func updateTrailPath() {
        guard trailPoints.count >= 2 else {
            glideTrailLayer.path = nil
            return
        }
        let path = UIBezierPath()
        path.move(to: trailPoints[0])
        if trailPoints.count == 2 {
            path.addLine(to: trailPoints[1])
        } else {
            for idx in 1..<(trailPoints.count - 1) {
                let p0 = trailPoints[idx]
                let p1 = trailPoints[idx + 1]
                let mid = CGPoint(x: (p0.x + p1.x) * 0.5, y: (p0.y + p1.y) * 0.5)
                path.addQuadCurve(to: mid, controlPoint: p0)
            }
            if let last = trailPoints.last {
                path.addLine(to: last)
            }
        }
        glideTrailLayer.path = path.cgPath
        glideTrailLayer.zPosition = 1000
    }

    private func startBackspaceRepeat() {
        stopBackspaceRepeat()
        backspaceRepeatTimer = Timer.scheduledTimer(withTimeInterval: 0.35, repeats: false) { [weak self] _ in
            // Both timers are installed on the main run loop by this MainActor view.
            MainActor.assumeIsolated {
                self?.backspaceRepeatTimer = Timer.scheduledTimer(withTimeInterval: 0.085, repeats: true) { [weak self] _ in
                    MainActor.assumeIsolated {
                        self?.delegate?.gridDidBeginKeyPress(.deleteRepeat)
                        self?.delegate?.gridDidTapBackspace()
                    }
                }
            }
        }
    }

    private func stopBackspaceRepeat() {
        backspaceRepeatTimer?.invalidate()
        backspaceRepeatTimer = nil
    }

    private func slotIndex(at point: CGPoint) -> Int? {
        for (idx, slot) in slots.enumerated() where !slot.view.isHidden && slot.view.frame.contains(point) {
            return idx
        }
        let maxDistSq: CGFloat = 28.0 * 28.0
        var bestIdx: Int?
        var bestDistSq = maxDistSq + 0.001
        for (idx, slot) in slots.enumerated() where !slot.view.isHidden {
            let rect = slot.view.frame
            let clampedX = min(max(point.x, rect.minX), rect.maxX)
            let clampedY = min(max(point.y, rect.minY), rect.maxY)
            let dx = point.x - clampedX
            let dy = point.y - clampedY
            let distSq = dx * dx + dy * dy
            if distSq < bestDistSq {
                bestDistSq = distSq
                bestIdx = idx
            }
        }
        return bestIdx
    }

    private func alignedDownNormalizedPoint(forRaw rawNorm: CGPoint, slot: KeySlot) -> CGPoint {
        let keyId: String?
        switch slot.kind {
        case let .letter(id, _): keyId = id
        case .space: keyId = "space"
        default: keyId = nil
        }
        guard let keyId, let rect = Self.canonicalKeyRects[keyId] else {
            return rawNorm
        }
        let inset = rect.insetBy(dx: 1.5, dy: 1.5)
        let cx = min(max(rawNorm.x, inset.minX), inset.maxX)
        let cy = min(max(rawNorm.y, inset.minY), inset.maxY)
        return CGPoint(x: cx, y: cy)
    }

    private func adjustedNormalizedPoint(forRaw rawNorm: CGPoint) -> CGPoint {
        guard let downRaw = activeDownRawNormalizedPoint,
              let downAligned = activeDownNormalizedPoint else {
            return rawNorm
        }
        let x = min(359.9, max(0, downAligned.x + (rawNorm.x - downRaw.x)))
        let y = min(215.9, max(0, downAligned.y + (rawNorm.y - downRaw.y)))
        return CGPoint(x: x, y: y)
    }

    /// Maps actual UIKit grid coordinates into `tact-core`'s canonical `360 x 216` space.
    private func normalizePoint(_ pt: CGPoint) -> CGPoint {
        let w = max(bounds.width, 1)
        let h = max(bounds.height, 1)
        let nx = max(0, min(359.9, (pt.x / w) * 360.0))
        let ny = max(0, min(215.9, (pt.y / h) * 216.0))
        return CGPoint(x: nx, y: ny)
    }

    private static func tsMs(_ timestamp: TimeInterval) -> UInt64 {
        UInt64(max(0, timestamp * 1000.0))
    }
}
