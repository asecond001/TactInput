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
    private var loupe: (view: LiquidGlassSurfaceView, label: UILabel, subLabel: UILabel)?

    public init(style: KeyboardGlassStyle = .regular, topBarHeight: CGFloat = 52) {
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

    private func ensureLoupe() -> (view: LiquidGlassSurfaceView, label: UILabel, subLabel: UILabel) {
        if let loupe { return loupe }
        let keyPopupLoupe = LiquidGlassSurfaceView(
            style: glassStyle,
            shape: .capsule,
            interactive: true,
            tintColor: UIColor.systemBackground.withAlphaComponent(0.24)
        )
        let loupeLabel = UILabel()
        let loupeSubLabel = UILabel()
        keyPopupLoupe.isHidden = true
        keyPopupLoupe.isUserInteractionEnabled = false

        loupeLabel.translatesAutoresizingMaskIntoConstraints = false
        loupeLabel.font = .systemFont(ofSize: 22, weight: .semibold)
        loupeLabel.textColor = .label
        loupeLabel.textAlignment = .center

        loupeSubLabel.translatesAutoresizingMaskIntoConstraints = false
        loupeSubLabel.font = .systemFont(ofSize: 11, weight: .bold)
        loupeSubLabel.textColor = .systemBlue
        loupeSubLabel.textAlignment = .center

        keyPopupLoupe.contentView.addSubview(loupeLabel)
        keyPopupLoupe.contentView.addSubview(loupeSubLabel)
        NSLayoutConstraint.activate([
            loupeLabel.centerXAnchor.constraint(equalTo: keyPopupLoupe.contentView.centerXAnchor),
            loupeLabel.centerYAnchor.constraint(equalTo: keyPopupLoupe.contentView.centerYAnchor, constant: -2),
            loupeSubLabel.topAnchor.constraint(equalTo: keyPopupLoupe.contentView.topAnchor, constant: 3),
            loupeSubLabel.centerXAnchor.constraint(equalTo: keyPopupLoupe.contentView.centerXAnchor),
        ])

        addSubview(keyPopupLoupe)
        let built = (view: keyPopupLoupe, label: loupeLabel, subLabel: loupeSubLabel)
        loupe = built
        return built
    }

    public func updateGlassStyle(_ style: KeyboardGlassStyle) {
        glassStyle = style
        loupe?.view.update(style: style)
    }

    public func showKeyLoupe(above keyRectInChrome: CGRect, primary: String, swipeSymbol: String?, swipeHighlighted: Bool) {
        let loupeW = max(keyRectInChrome.width + 14, 46)
        let loupeH: CGFloat = 52
        let x = max(6, min(bounds.width - loupeW - 6, keyRectInChrome.midX - loupeW * 0.5))
        let y = max(4, keyRectInChrome.minY - loupeH - 6)
        let (keyPopupLoupe, loupeLabel, loupeSubLabel) = ensureLoupe()

        keyPopupLoupe.translatesAutoresizingMaskIntoConstraints = true
        keyPopupLoupe.frame = CGRect(x: x, y: y, width: loupeW, height: loupeH)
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
    }
}
