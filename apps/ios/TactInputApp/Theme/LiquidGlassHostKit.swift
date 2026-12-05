import SwiftUI

public extension AppThemeMode {
    var preferredColorScheme: ColorScheme? {
        switch self {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }
}

/// Ambient soft light/dark mesh backdrop so iOS 26 Liquid Glass refraction,
/// lensing, and specular edge highlights remain crisp and visibly alive.
public struct LiquidGlassCanvasBackground: View {
    @Environment(\.colorScheme) private var colorScheme

    public init() {}

    public var body: some View {
        ZStack {
            (colorScheme == .dark
             ? Color(red: 0.05, green: 0.07, blue: 0.12)
             : Color(red: 0.945, green: 0.962, blue: 0.996))
                .ignoresSafeArea()

            RadialGradient(
                colors: [
                    Color(red: 0.141, green: 0.408, blue: 0.949).opacity(colorScheme == .dark ? 0.30 : 0.18),
                    .clear,
                ],
                center: .topLeading,
                startRadius: 20,
                endRadius: 440
            )
            .ignoresSafeArea()

            RadialGradient(
                colors: [
                    Color(red: 0.06, green: 0.72, blue: 0.56).opacity(colorScheme == .dark ? 0.20 : 0.13),
                    .clear,
                ],
                center: .bottomTrailing,
                startRadius: 10,
                endRadius: 380
            )
            .ignoresSafeArea()

            RadialGradient(
                colors: [
                    Color(red: 0.52, green: 0.36, blue: 0.96).opacity(colorScheme == .dark ? 0.16 : 0.10),
                    .clear,
                ],
                center: .topTrailing,
                startRadius: 20,
                endRadius: 340
            )
            .ignoresSafeArea()
        }
    }
}

/// Groups sibling Liquid Glass surfaces so they blend & morph smoothly on iOS 26+.
public struct TactGlassContainer<Content: View>: View {
    private let spacing: CGFloat
    private let content: Content

    public init(spacing: CGFloat = 14, @ViewBuilder content: () -> Content) {
        self.spacing = spacing
        self.content = content()
    }

    public var body: some View {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            GlassEffectContainer(spacing: spacing) {
                content
            }
            #else
            content
            #endif
        } else {
            content
        }
    }
}

public extension View {
    @ViewBuilder
    func tactLiquidGlassCard(
        cornerRadius: CGFloat = 20,
        style: KeyboardGlassStyle = .regular,
        tint: Color? = nil,
        interactive: Bool = false
    ) -> some View {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            let base: Glass = style == .clear ? .clear : .regular
            let tinted = tint.map { base.tint($0) } ?? base
            let styled = interactive ? tinted.interactive() : tinted
            self.glassEffect(styled, in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            #else
            self.fallbackGlassSurface(
                shape: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous),
                style: style,
                tint: tint
            )
            #endif
        } else {
            self.fallbackGlassSurface(
                shape: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous),
                style: style,
                tint: tint
            )
        }
    }

    @ViewBuilder
    func tactLiquidGlassPill(
        style: KeyboardGlassStyle = .regular,
        tint: Color? = nil,
        interactive: Bool = true
    ) -> some View {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            let base: Glass = style == .clear ? .clear : .regular
            let tinted = tint.map { base.tint($0) } ?? base
            let styled = interactive ? tinted.interactive() : tinted
            self.glassEffect(styled, in: Capsule())
            #else
            self.fallbackGlassSurface(shape: Capsule(), style: style, tint: tint)
            #endif
        } else {
            self.fallbackGlassSurface(shape: Capsule(), style: style, tint: tint)
        }
    }

    private func fallbackGlassSurface<S: InsettableShape>(
        shape: S,
        style: KeyboardGlassStyle,
        tint: Color?
    ) -> some View {
        self
            .background {
                ZStack {
                    shape.fill(style == .clear ? AnyShapeStyle(.ultraThinMaterial) : AnyShapeStyle(.regularMaterial))
                    if let tint {
                        shape.fill(tint.opacity(style == .clear ? 0.12 : 0.16))
                    }
                }
            }
            .overlay {
                shape.strokeBorder(
                    LinearGradient(
                        colors: [Color.white.opacity(style == .clear ? 0.55 : 0.70), Color.white.opacity(0.14)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    ),
                    lineWidth: 1
                )
            }
            .shadow(color: Color.black.opacity(0.07), radius: 12, x: 0, y: 6)
    }
}

public struct TactGlassButtonModifier: ViewModifier {
    let prominent: Bool

    public func body(content: Content) -> some View {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            if prominent {
                content.buttonStyle(.glassProminent)
            } else {
                content.buttonStyle(.glass)
            }
            #else
            fallbackButton(content)
            #endif
        } else {
            fallbackButton(content)
        }
    }

    @ViewBuilder
    private func fallbackButton(_ content: Content) -> some View {
        if prominent {
            content.buttonStyle(.borderedProminent)
        } else {
            content.buttonStyle(.bordered)
        }
    }
}

public extension View {
    func tactGlassButton(prominent: Bool = false) -> some View {
        modifier(TactGlassButtonModifier(prominent: prominent))
    }
}

/// Liquid Glass section card used exclusively inside Settings screens.
public struct LiquidGlassSettingsCard<Content: View>: View {
    private let title: String?
    private let footer: String?
    private let style: KeyboardGlassStyle
    private let tint: Color?
    private let content: Content

    public init(
        title: String? = nil,
        footer: String? = nil,
        style: KeyboardGlassStyle = .regular,
        tint: Color? = nil,
        @ViewBuilder content: () -> Content
    ) {
        self.title = title
        self.footer = footer
        self.style = style
        self.tint = tint
        self.content = content()
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let title {
                Text(title)
                    .font(.footnote.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 6)
            }

            VStack(alignment: .leading, spacing: 0) {
                content
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 6)
            .tactLiquidGlassCard(cornerRadius: 22, style: style, tint: tint, interactive: false)

            if let footer {
                Text(footer)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 6)
            }
        }
    }
}

/// Tinted Liquid Glass icon medallion for Settings rows.
public struct LiquidGlassSettingsIconBadge: View {
    let systemName: String
    let tint: Color
    let style: KeyboardGlassStyle

    public init(systemName: String, tint: Color, style: KeyboardGlassStyle = .regular) {
        self.systemName = systemName
        self.tint = tint
        self.style = style
    }

    public var body: some View {
        Image(systemName: systemName)
            .font(.system(size: 13.5, weight: .semibold))
            .foregroundStyle(tint)
            .frame(width: 30, height: 30)
            .tactLiquidGlassCard(cornerRadius: 9, style: style, tint: tint.opacity(0.22), interactive: false)
    }
}

/// Interactive Liquid Glass capsule selector replacing flat segmented controls in Settings.
public struct LiquidGlassSegmentedPills<Option: Hashable>: View {
    let options: [(Option, String)]
    @Binding var selection: Option
    let style: KeyboardGlassStyle

    public init(
        options: [(Option, String)],
        selection: Binding<Option>,
        style: KeyboardGlassStyle = .regular
    ) {
        self.options = options
        self._selection = selection
        self.style = style
    }

    public var body: some View {
        TactGlassContainer(spacing: 8) {
            HStack(spacing: 8) {
                ForEach(Array(options.enumerated()), id: \.offset) { _, pair in
                    let option = pair.0
                    let label = pair.1
                    let isSelected = option == selection
                    Button {
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.78)) {
                            selection = option
                        }
                    } label: {
                        Text(label)
                            .font(.subheadline.weight(isSelected ? .semibold : .medium))
                            .foregroundStyle(isSelected ? Color.accentColor : Color.primary.opacity(0.78))
                            .lineLimit(1)
                            .minimumScaleFactor(0.8)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 8)
                            .padding(.horizontal, 8)
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .tactLiquidGlassPill(
                        style: style,
                        tint: isSelected ? Color.accentColor.opacity(0.28) : nil,
                        interactive: true
                    )
                }
            }
        }
    }
}

public struct LiquidGlassRowDivider: View {
    public init() {}

    public var body: some View {
        Divider()
            .opacity(0.35)
    }
}
