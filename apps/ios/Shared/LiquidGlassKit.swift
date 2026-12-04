import UIKit

/// Pure UIKit Liquid Glass surface & button helpers shared with the Keyboard Extension.
///
/// - On iOS 26+ (built with Xcode 26 / Swift 6.2 SDK), uses native `UIGlassEffect`,
///   `UIGlassContainerEffect`, `UICornerConfiguration`, and `UIButton.Configuration.glass()`.
/// - On iOS 17–18 (or when Reduce Transparency is enabled), degrades cleanly to translucent
///   `UIBlurEffect` material with a continuous corner radius and subtle specular rim highlight.
///
/// IMPORTANT: This file MUST NEVER `import SwiftUI` so the Keyboard Extension stays 100% pure UIKit.
public final class LiquidGlassSurfaceView: UIVisualEffectView {
    public enum Shape {
        case fixed(CGFloat)
        case topRounded(CGFloat)
        case capsule
    }

    private var glassStyle: KeyboardGlassStyle
    private var shape: Shape
    private var isInteractive: Bool
    private var glassTint: UIColor?
    private let specularRimLayer = CAGradientLayer()

    public init(
        style: KeyboardGlassStyle = .regular,
        shape: Shape = .fixed(16),
        interactive: Bool = false,
        tintColor: UIColor? = nil
    ) {
        self.glassStyle = style
        self.shape = shape
        self.isInteractive = interactive
        self.glassTint = tintColor
        super.init(effect: nil)
        commonInit()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func commonInit() {
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear

        specularRimLayer.colors = [
            UIColor.white.withAlphaComponent(0.38).cgColor,
            UIColor.white.withAlphaComponent(0.06).cgColor,
            UIColor.clear.cgColor,
        ]
        specularRimLayer.locations = [0.0, 0.35, 1.0]
        specularRimLayer.startPoint = CGPoint(x: 0.5, y: 0.0)
        specularRimLayer.endPoint = CGPoint(x: 0.5, y: 1.0)
        layer.addSublayer(specularRimLayer)

        applyAppearance()
        registerForTraitChanges([UITraitUserInterfaceStyle.self, UITraitAccessibilityContrast.self]) { (self: Self, _) in
            self.applyAppearance()
        }
    }

    public func update(
        style: KeyboardGlassStyle? = nil,
        shape: Shape? = nil,
        interactive: Bool? = nil,
        tintColor: UIColor?? = nil
    ) {
        if let style { self.glassStyle = style }
        if let shape { self.shape = shape }
        if let interactive { self.isInteractive = interactive }
        if let tintColor { self.glassTint = tintColor }
        applyAppearance()
    }

    public override func layoutSubviews() {
        super.layoutSubviews()
        specularRimLayer.frame = CGRect(x: 0, y: 0, width: bounds.width, height: min(bounds.height, 26))
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            // Native UICornerConfiguration handles capsule & clipping cleanly on iOS 26+.
            #else
            applyFallbackCornerMask()
            #endif
        } else {
            applyFallbackCornerMask()
        }
    }

    private func applyAppearance() {
        let reduceTransparency = UIAccessibility.isReduceTransparencyEnabled

        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            if !reduceTransparency {
                let glass = UIGlassEffect(style: glassStyle == .clear ? .clear : .regular)
                glass.isInteractive = isInteractive
                if let glassTint {
                    glass.tintColor = glassTint
                }
                self.effect = glass
                self.contentView.backgroundColor = .clear
                self.layer.borderWidth = 0
                self.layer.borderColor = nil
                self.specularRimLayer.isHidden = true
                switch shape {
                case let .fixed(r):
                    self.cornerConfiguration = .corners(radius: .fixed(r))
                case let .topRounded(r):
                    self.cornerConfiguration = .corners(
                        topLeftRadius: .fixed(r),
                        topRightRadius: .fixed(r),
                        bottomLeftRadius: .fixed(0),
                        bottomRightRadius: .fixed(0)
                    )
                case .capsule:
                    self.cornerConfiguration = .capsule()
                }
                return
            }
            #endif
        }

        // Pre-iOS 26 / Reduce Transparency graceful fallback
        if reduceTransparency {
            self.effect = nil
            contentView.backgroundColor = .secondarySystemBackground
        } else {
            let blurStyle: UIBlurEffect.Style = glassStyle == .clear ? .systemThinMaterial : .systemChromeMaterial
            self.effect = UIBlurEffect(style: blurStyle)
            contentView.backgroundColor = glassTint ?? UIColor.white.withAlphaComponent(traitCollection.userInterfaceStyle == .dark ? 0.05 : 0.14)
        }
        specularRimLayer.isHidden = reduceTransparency
        applyFallbackCornerMask()
    }

    private func applyFallbackCornerMask() {
        layer.cornerCurve = .continuous
        clipsToBounds = true
        switch shape {
        case let .fixed(r):
            layer.cornerRadius = r
            layer.maskedCorners = [.layerMinXMinYCorner, .layerMaxXMinYCorner, .layerMinXMaxYCorner, .layerMaxXMaxYCorner]
        case let .topRounded(r):
            layer.cornerRadius = r
            layer.maskedCorners = [.layerMinXMinYCorner, .layerMaxXMinYCorner]
        case .capsule:
            layer.cornerRadius = bounds.height * 0.5
            layer.maskedCorners = [.layerMinXMinYCorner, .layerMaxXMinYCorner, .layerMinXMaxYCorner, .layerMaxXMaxYCorner]
        }
        layer.borderWidth = 0.5
        layer.borderColor = UIColor.white.withAlphaComponent(traitCollection.userInterfaceStyle == .dark ? 0.20 : 0.50).cgColor
    }
}

@MainActor public enum TactGlassUIKitFactory {
    /// Creates a container view that blends sibling Liquid Glass surfaces on iOS 26+.
    public static func makeGlassContainerView(spacing: CGFloat = 8) -> UIView {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            let effect = UIGlassContainerEffect()
            effect.spacing = spacing
            let container = UIVisualEffectView(effect: effect)
            container.translatesAutoresizingMaskIntoConstraints = false
            container.isOpaque = false
            container.backgroundColor = .clear
            return container
            #endif
        }
        let plain = UIView()
        plain.translatesAutoresizingMaskIntoConstraints = false
        plain.isOpaque = false
        plain.backgroundColor = .clear
        return plain
    }

    public static func containerContentView(_ view: UIView) -> UIView {
        if let visual = view as? UIVisualEffectView {
            return visual.contentView
        }
        return view
    }

    /// Builds a memory-efficient UIKit button styled with iOS 26 Liquid Glass (`glass()` / `prominentGlass()`)
    /// or translucent pill fallback on earlier iOS releases.
    public static func makeGlassButton(
        title: String?,
        systemImage: String? = nil,
        image: UIImage? = nil,
        prominent: Bool = false,
        tint: UIColor? = nil,
        pointSize: CGFloat = 13
    ) -> UIButton {
        var config: UIButton.Configuration
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            config = prominent ? .prominentGlass() : .glass()
            #else
            config = prominent ? .filled() : (tint != nil ? .tinted() : .gray())
            #endif
        } else {
            config = prominent ? .filled() : (tint != nil ? .tinted() : .gray())
        }
        return makeButton(config, title: title, systemImage: systemImage, image: image, tint: tint, pointSize: pointSize)
    }

    /// Same metrics as `makeGlassButton` but with a classic configuration.
    ///
    /// The first `.glass()` / `.prominentGlass()` configuration in a process pays a one-time
    /// setup cost (~80–100 ms each on the CI simulator), so the keyboard's first frame uses
    /// these and calls `applyGlassStyle(to:prominent:)` once the frame is on screen.
    public static func makeLightweightButton(
        title: String?,
        image: UIImage? = nil,
        prominent: Bool = false,
        tint: UIColor? = nil,
        pointSize: CGFloat = 13
    ) -> UIButton {
        var config: UIButton.Configuration = prominent ? .filled() : .gray()
        if !prominent {
            // Glass buttons draw label-coloured text; match it so the later swap is subtle.
            config.baseForegroundColor = .label
        }
        return makeButton(config, title: title, systemImage: nil, image: image, tint: tint, pointSize: pointSize)
    }

    /// Switches a button from `makeLightweightButton` to Liquid Glass, keeping its content.
    /// No-op before iOS 26, where `makeGlassButton` uses classic configurations anyway.
    public static func applyGlassStyle(to button: UIButton, prominent: Bool) {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            guard let old = button.configuration else { return }
            var config: UIButton.Configuration = prominent ? .prominentGlass() : .glass()
            config.title = old.title
            config.image = old.image
            config.imagePadding = old.imagePadding
            config.cornerStyle = old.cornerStyle
            config.contentInsets = old.contentInsets
            config.titleTextAttributesTransformer = old.titleTextAttributesTransformer
            if let tint = old.baseBackgroundColor, prominent {
                config.baseBackgroundColor = tint
            }
            if let foreground = old.baseForegroundColor, !prominent {
                config.baseForegroundColor = foreground
            }
            button.configuration = config
            #endif
        }
    }

    private static func makeButton(
        _ base: UIButton.Configuration,
        title: String?,
        systemImage: String?,
        image: UIImage?,
        tint: UIColor?,
        pointSize: CGFloat
    ) -> UIButton {
        var config = base
        config.title = title
        if let image {
            // Pre-decoded symbol (see KeyboardSymbolImages) keeps catalog loading off the main thread.
            config.image = image
            config.imagePadding = 4
        } else if let systemImage {
            let symCfg = UIImage.SymbolConfiguration(pointSize: pointSize, weight: .semibold)
            config.image = UIImage(systemName: systemImage, withConfiguration: symCfg)
            config.imagePadding = 4
        }
        config.cornerStyle = .capsule
        config.contentInsets = NSDirectionalEdgeInsets(top: 5, leading: 10, bottom: 5, trailing: 10)
        config.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
            var out = incoming
            out.font = UIFont.systemFont(ofSize: pointSize, weight: .medium)
            return out
        }
        if let tint {
            config.baseBackgroundColor = tint
        } else if config.baseForegroundColor == nil {
            config.baseForegroundColor = .label
        }

        let button = UIButton(configuration: config)
        button.translatesAutoresizingMaskIntoConstraints = false
        return button
    }
}
