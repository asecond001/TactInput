import UIKit

/// Pure UIKit Doubao-aligned chrome for the Keyboard Extension (zero Liquid Glass blur).
///
/// Uses:
/// 1. Transparent root + transparent `hostContentView` so `UIInputViewController.view`
///    integrates seamlessly with the system keyboard tray and satisfies zero-overlay invariants.
/// 2. Plain transparent `topBarContainer` with no floating glass bubbles.
/// 3. Clean matte elevated popups (`loupe` + swipe-up `variantPopup`) with sharp continuous
///    corners and subtle elevation shadows.
public final class LiquidGlassKeyboardChrome: UIView, UIInputViewAudioFeedback {
    public let hostContentView: UIView
    public let topBarContainer: UIView
    public var soundFeedbackEnabled: Bool = true
    public var enableInputClicksWhenVisible: Bool { soundFeedbackEnabled }
    private var glassStyle: KeyboardGlassStyle
    private var topBarHeightConstraint: NSLayoutConstraint?

    /// Reused key-press magnification loupe built lazily on first key press or `prepareKeyLoupe()`.
    private var loupe: (view: UIView, label: UILabel, subLabel: UILabel, labelCenterY: NSLayoutConstraint)?
    /// Reused swipe-up symbol variant selector built lazily on first swipe-up gesture.
    private var variantPopup: (view: UIView, stack: UIStackView, labels: [UILabel])?

    private static let popupFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.345, green: 0.361, blue: 0.392, alpha: 1.0)
            : UIColor.white
    }
    private static let popupBorder = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.14)
            : UIColor.black.withAlphaComponent(0.10)
    }
    private static let doubaoAccent = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.302, green: 0.545, blue: 1.0, alpha: 1.0)
            : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
    }

    public init(style: KeyboardGlassStyle = .regular, topBarHeight: CGFloat = 44) {
        self.hostContentView = UIView()
        let bar = UIView()
        bar.translatesAutoresizingMaskIntoConstraints = false
        bar.isOpaque = false
        bar.backgroundColor = .clear
        self.topBarContainer = bar
        self.glassStyle = style
        super.init(frame: .zero)
        setupHierarchy(topBarHeight: topBarHeight)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.applyPopupTheme()
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func setupHierarchy(topBarHeight: CGFloat) {
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear

        hostContentView.translatesAutoresizingMaskIntoConstraints = false
        hostContentView.isOpaque = false
        hostContentView.backgroundColor = .clear

        addSubview(hostContentView)
        NSLayoutConstraint.activate([
            hostContentView.topAnchor.constraint(equalTo: topAnchor),
            hostContentView.leadingAnchor.constraint(equalTo: leadingAnchor),
            hostContentView.trailingAnchor.constraint(equalTo: trailingAnchor),
            hostContentView.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        let topBarHeightConstraint = topBarContainer.heightAnchor.constraint(equalToConstant: topBarHeight)
        self.topBarHeightConstraint = topBarHeightConstraint

        hostContentView.addSubview(topBarContainer)
        NSLayoutConstraint.activate([
            topBarContainer.topAnchor.constraint(equalTo: hostContentView.topAnchor, constant: 2),
            topBarContainer.leadingAnchor.constraint(equalTo: hostContentView.leadingAnchor, constant: 4),
            topBarContainer.trailingAnchor.constraint(equalTo: hostContentView.trailingAnchor, constant: -4),
            topBarHeightConstraint,
        ])
    }

    public func setTopBarHeight(_ height: CGFloat) {
        guard let constraint = topBarHeightConstraint, constraint.constant != height else { return }
        constraint.constant = height
        setNeedsLayout()
    }

    /// Builds the loupe ahead of the first key press. Returns false if it already exists.
    @discardableResult
    public func prepareKeyLoupe() -> Bool {
        guard loupe == nil else { return false }
        _ = ensureLoupe()
        return true
    }

    private func styleMattePopup(_ surface: UIView, cornerRadius: CGFloat) {
        surface.layer.cornerCurve = .continuous
        surface.layer.cornerRadius = cornerRadius
        surface.layer.borderWidth = 0.5
        surface.layer.shadowColor = UIColor.black.cgColor
        surface.layer.shadowOpacity = traitCollection.userInterfaceStyle == .dark ? 0.42 : 0.16
        surface.layer.shadowRadius = 6
        surface.layer.shadowOffset = CGSize(width: 0, height: 2)
        let resolvedFill = Self.popupFill.resolvedColor(with: traitCollection)
        surface.backgroundColor = resolvedFill
        surface.layer.backgroundColor = resolvedFill.cgColor
        surface.layer.borderColor = Self.popupBorder.resolvedColor(with: traitCollection).cgColor
    }

    private func applyPopupTheme() {
        if let loupe {
            styleMattePopup(loupe.view, cornerRadius: 10)
        }
        if let variantPopup {
            styleMattePopup(variantPopup.view, cornerRadius: 12)
        }
    }

    private func ensureLoupe() -> (view: UIView, label: UILabel, subLabel: UILabel, labelCenterY: NSLayoutConstraint) {
        if let loupe { return loupe }
        let popupView = UIView()
        popupView.isHidden = true
        popupView.isUserInteractionEnabled = false
        styleMattePopup(popupView, cornerRadius: 10)

        let loupeLabel = UILabel()
        loupeLabel.translatesAutoresizingMaskIntoConstraints = false
        loupeLabel.font = .systemFont(ofSize: 25, weight: .regular)
        loupeLabel.textColor = .label
        loupeLabel.textAlignment = .center

        let loupeSubLabel = UILabel()
        loupeSubLabel.translatesAutoresizingMaskIntoConstraints = false
        loupeSubLabel.font = .systemFont(ofSize: 10, weight: .semibold)
        loupeSubLabel.textColor = Self.doubaoAccent
        loupeSubLabel.textAlignment = .center

        popupView.addSubview(loupeLabel)
        popupView.addSubview(loupeSubLabel)
        let labelCenterY = loupeLabel.centerYAnchor.constraint(equalTo: popupView.centerYAnchor)
        NSLayoutConstraint.activate([
            loupeLabel.centerXAnchor.constraint(equalTo: popupView.centerXAnchor),
            labelCenterY,
            loupeSubLabel.topAnchor.constraint(equalTo: popupView.topAnchor, constant: 4),
            loupeSubLabel.centerXAnchor.constraint(equalTo: popupView.centerXAnchor),
        ])

        addSubview(popupView)
        let built = (view: popupView, label: loupeLabel, subLabel: loupeSubLabel, labelCenterY: labelCenterY)
        loupe = built
        return built
    }

    public func updateGlassStyle(_ style: KeyboardGlassStyle) {
        glassStyle = style
        applyPopupTheme()
    }

    private func ensureVariantPopup() -> (view: UIView, stack: UIStackView, labels: [UILabel]) {
        if let variantPopup { return variantPopup }
        let surface = UIView()
        surface.isHidden = true
        surface.isUserInteractionEnabled = false
        styleMattePopup(surface, cornerRadius: 12)

        let stack = UIStackView()
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.axis = .horizontal
        stack.alignment = .fill
        stack.distribution = .fillEqually
        stack.spacing = 4

        var labels: [UILabel] = []
        for _ in 0..<5 {
            let lbl = UILabel()
            lbl.textAlignment = .center
            lbl.font = .systemFont(ofSize: 18, weight: .semibold)
            lbl.layer.cornerCurve = .continuous
            lbl.layer.cornerRadius = 8
            lbl.layer.masksToBounds = true
            labels.append(lbl)
            stack.addArrangedSubview(lbl)
        }

        surface.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: surface.topAnchor, constant: 5),
            stack.bottomAnchor.constraint(equalTo: surface.bottomAnchor, constant: -5),
            stack.leadingAnchor.constraint(equalTo: surface.leadingAnchor, constant: 6),
            stack.trailingAnchor.constraint(equalTo: surface.trailingAnchor, constant: -6),
        ])
        addSubview(surface)
        let built = (view: surface, stack: stack, labels: labels)
        variantPopup = built
        return built
    }

    @discardableResult
    public func showSwipeVariantPopup(
        above keyRectInChrome: CGRect,
        variants: [String],
        selectedIndex: Int,
        alignRight: Bool = false
    ) -> CGRect {
        loupe?.view.isHidden = true
        let popup = ensureVariantPopup()
        styleMattePopup(popup.view, cornerRadius: 12)
        let count = min(variants.count, popup.labels.count)
        let popupW = max(CGFloat(count) * 40 + 14, 96)
        let popupH: CGFloat = 46
        let idealX = alignRight
            ? (keyRectInChrome.maxX + 6 - popupW)
            : (keyRectInChrome.minX - 6)
        let x = max(6, min(bounds.width - popupW - 6, idealX))
        let y = max(4, keyRectInChrome.minY - popupH - 6)
        let frame = CGRect(x: x, y: y, width: popupW, height: popupH)

        popup.view.frame = frame

        let accent = Self.doubaoAccent.resolvedColor(with: traitCollection)
        for idx in 0..<popup.labels.count {
            let lbl = popup.labels[idx]
            if idx < count {
                lbl.isHidden = false
                lbl.text = variants[idx]
                let selected = idx == selectedIndex
                lbl.backgroundColor = selected ? accent : .clear
                lbl.textColor = selected ? .white : .label
                lbl.font = .systemFont(ofSize: selected ? 19 : 17, weight: selected ? .bold : .medium)
            } else {
                lbl.isHidden = true
            }
        }
        popup.view.isHidden = false
        bringSubviewToFront(popup.view)
        return frame
    }

    public func hideSwipeVariantPopup() {
        variantPopup?.view.isHidden = true
    }

    public func showKeyLoupe(above keyRectInChrome: CGRect, primary: String, swipeSymbol: String?, swipeHighlighted: Bool) {
        variantPopup?.view.isHidden = true
        let loupeW = max(keyRectInChrome.width + 16, 48)
        let loupeH: CGFloat = 54
        let x = max(6, min(bounds.width - loupeW - 6, keyRectInChrome.midX - loupeW * 0.5))
        let y = max(4, keyRectInChrome.minY - loupeH - 6)
        let (keyPopupLoupe, loupeLabel, loupeSubLabel, labelCenterY) = ensureLoupe()
        styleMattePopup(keyPopupLoupe, cornerRadius: 10)

        keyPopupLoupe.frame = CGRect(x: x, y: y, width: loupeW, height: loupeH)
        let hasSub = !(swipeSymbol?.isEmpty ?? true)
        labelCenterY.constant = hasSub ? 5 : 0
        let accent = Self.doubaoAccent.resolvedColor(with: traitCollection)
        loupeSubLabel.textColor = accent
        if swipeHighlighted, let swipeSymbol {
            loupeLabel.text = swipeSymbol
            loupeLabel.textColor = accent
            loupeSubLabel.text = primary
        } else {
            loupeLabel.text = primary
            loupeLabel.textColor = .label
            loupeSubLabel.text = swipeSymbol
        }
        keyPopupLoupe.isHidden = false
        bringSubviewToFront(keyPopupLoupe)
    }

    public func hideKeyLoupe() {
        loupe?.view.isHidden = true
        variantPopup?.view.isHidden = true
    }
}
