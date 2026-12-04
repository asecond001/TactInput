import UIKit

/// Memory-efficient Liquid Glass chrome for the pure UIKit Keyboard Extension.
///
/// Uses:
/// 1. Transparent root + transparent `hostContentView` so iOS 26's system keyboard sheet
///    renders cleanly as a single unified Liquid Glass surface with zero white overlay mask.
/// 2. One `UIGlassContainerEffect` top capsule container for toolbar/candidate pills.
/// 3. One single reused `LiquidGlassSurfaceView` key-press magnification loupe.
///
/// Keycap views themselves use lightweight `CALayer` specular borders & translucent fills
/// so peak memory stays strictly `< 35 MB` under iOS Jetsam limits.
public final class LiquidGlassKeyboardChrome: UIView, UIInputViewAudioFeedback {
    public let hostContentView: UIView
    public let topBarContainer: UIView
    public var soundFeedbackEnabled: Bool = true
    public var enableInputClicksWhenVisible: Bool { soundFeedbackEnabled }
    private var glassStyle: KeyboardGlassStyle
    private var topBarHeightConstraint: NSLayoutConstraint?
    /// The key-press loupe (a hidden glass surface plus two labels) is built on first use or
    /// by `prepareKeyLoupe()` after the first frame, not during cold start.
    private var loupe: (view: LiquidGlassSurfaceView, label: UILabel, subLabel: UILabel, labelCenterY: NSLayoutConstraint)?
    /// Built lazily on first swipe-up variant trigger so cold start and `< 35 MB` baseline stay untouched.
    private var variantPopup: (view: LiquidGlassSurfaceView, stack: UIStackView, labels: [UILabel])?

    public init(style: KeyboardGlassStyle = .regular, topBarHeight: CGFloat = 44) {
        self.hostContentView = UIView()
        self.topBarContainer = TactGlassUIKitFactory.makeGlassContainerView(spacing: 8)
        self.glassStyle = style
        super.init(frame: .zero)
        setupHierarchy(topBarHeight: topBarHeight)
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
            topBarContainer.topAnchor.constraint(equalTo: hostContentView.topAnchor, constant: 4),
            topBarContainer.leadingAnchor.constraint(equalTo: hostContentView.leadingAnchor, constant: 8),
            topBarContainer.trailingAnchor.constraint(equalTo: hostContentView.trailingAnchor, constant: -8),
            topBarHeightConstraint,
        ])
    }

    public func setTopBarHeight(_ height: CGFloat) {
        guard let constraint = topBarHeightConstraint, constraint.constant != height else { return }
        constraint.constant = height
        setNeedsLayout()
    }

    public var keyPopupLoupe: LiquidGlassSurfaceView {
        ensureLoupe().view
    }

    /// Builds the loupe ahead of the first key press. Returns false if it already exists.
    @discardableResult
    public func prepareKeyLoupe() -> Bool {
        guard loupe == nil else { return false }
        _ = ensureLoupe()
        return true
    }

    private func ensureLoupe() -> (view: LiquidGlassSurfaceView, label: UILabel, subLabel: UILabel, labelCenterY: NSLayoutConstraint) {
        if let loupe { return loupe }
        let keyPopupLoupe = LiquidGlassSurfaceView(
            style: glassStyle,
            shape: .fixed(14),
            interactive: true,
            tintColor: UIColor.systemBackground.withAlphaComponent(0.26)
        )
        let loupeLabel = UILabel()
        let loupeSubLabel = UILabel()
        keyPopupLoupe.isHidden = true
        keyPopupLoupe.isUserInteractionEnabled = false

        loupeLabel.translatesAutoresizingMaskIntoConstraints = false
        loupeLabel.font = .systemFont(ofSize: 25, weight: .regular)
        loupeLabel.textColor = .label
        loupeLabel.textAlignment = .center

        loupeSubLabel.translatesAutoresizingMaskIntoConstraints = false
        loupeSubLabel.font = .systemFont(ofSize: 10, weight: .semibold)
        loupeSubLabel.textColor = .systemBlue
        loupeSubLabel.textAlignment = .center

        keyPopupLoupe.contentView.addSubview(loupeLabel)
        keyPopupLoupe.contentView.addSubview(loupeSubLabel)
        let labelCenterY = loupeLabel.centerYAnchor.constraint(equalTo: keyPopupLoupe.contentView.centerYAnchor)
        NSLayoutConstraint.activate([
            loupeLabel.centerXAnchor.constraint(equalTo: keyPopupLoupe.contentView.centerXAnchor),
            labelCenterY,
            loupeSubLabel.topAnchor.constraint(equalTo: keyPopupLoupe.contentView.topAnchor, constant: 4),
            loupeSubLabel.centerXAnchor.constraint(equalTo: keyPopupLoupe.contentView.centerXAnchor),
        ])

        addSubview(keyPopupLoupe)
        let built = (view: keyPopupLoupe, label: loupeLabel, subLabel: loupeSubLabel, labelCenterY: labelCenterY)
        loupe = built
        return built
    }

    public func updateGlassStyle(_ style: KeyboardGlassStyle) {
        glassStyle = style
        loupe?.view.update(style: style)
        variantPopup?.view.update(style: style)
    }

    private func ensureVariantPopup() -> (view: LiquidGlassSurfaceView, stack: UIStackView, labels: [UILabel]) {
        if let variantPopup { return variantPopup }
        let surface = LiquidGlassSurfaceView(
            style: glassStyle,
            shape: .fixed(16),
            interactive: true,
            tintColor: UIColor.systemBackground.withAlphaComponent(0.28)
        )
        surface.isHidden = true
        surface.isUserInteractionEnabled = false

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
            lbl.layer.cornerRadius = 11
            lbl.layer.masksToBounds = true
            labels.append(lbl)
            stack.addArrangedSubview(lbl)
        }

        surface.contentView.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: surface.contentView.topAnchor, constant: 5),
            stack.bottomAnchor.constraint(equalTo: surface.contentView.bottomAnchor, constant: -5),
            stack.leadingAnchor.constraint(equalTo: surface.contentView.leadingAnchor, constant: 6),
            stack.trailingAnchor.constraint(equalTo: surface.contentView.trailingAnchor, constant: -6),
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
        let count = min(variants.count, popup.labels.count)
        let popupW = max(CGFloat(count) * 40 + 14, 96)
        let popupH: CGFloat = 46
        let idealX = alignRight
            ? (keyRectInChrome.maxX + 6 - popupW)
            : (keyRectInChrome.minX - 6)
        let x = max(6, min(bounds.width - popupW - 6, idealX))
        let y = max(4, keyRectInChrome.minY - popupH - 6)
        let frame = CGRect(x: x, y: y, width: popupW, height: popupH)

        popup.view.translatesAutoresizingMaskIntoConstraints = true
        popup.view.frame = frame

        for idx in 0..<popup.labels.count {
            let lbl = popup.labels[idx]
            if idx < count {
                lbl.isHidden = false
                lbl.text = variants[idx]
                let selected = idx == selectedIndex
                lbl.backgroundColor = selected ? .systemBlue : .clear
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
        let loupeH: CGFloat = 56
        let x = max(6, min(bounds.width - loupeW - 6, keyRectInChrome.midX - loupeW * 0.5))
        let y = max(4, keyRectInChrome.minY - loupeH - 6)
        let (keyPopupLoupe, loupeLabel, loupeSubLabel, labelCenterY) = ensureLoupe()

        keyPopupLoupe.translatesAutoresizingMaskIntoConstraints = true
        keyPopupLoupe.frame = CGRect(x: x, y: y, width: loupeW, height: loupeH)
        let hasSub = !(swipeSymbol?.isEmpty ?? true)
        labelCenterY.constant = hasSub ? 5 : 0
        if swipeHighlighted, let swipeSymbol {
            loupeLabel.text = swipeSymbol
            loupeLabel.textColor = .systemBlue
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
