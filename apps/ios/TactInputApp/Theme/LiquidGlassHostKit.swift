import SwiftUI

/// Ambient soft light/dark mesh backdrop so iOS 26 Liquid Glass refraction,
/// lensing, and specular edge highlights remain crisp and visibly alive.
public struct LiquidGlassCanvasBackground: View {
    @Environment(\.colorScheme) private var colorScheme

    public init() {}

    public var body: some View {
        ZStack {
            (colorScheme == .dark
             ? Color(red: 0.06, green: 0.08, blue: 0.13)
             : Color(red: 0.965, green: 0.976, blue: 0.996))
                .ignoresSafeArea()

            RadialGradient(
                colors: [
                    Color(red: 0.145, green: 0.388, blue: 0.922).opacity(colorScheme == .dark ? 0.24 : 0.14),
                    .clear,
                ],
                center: .topLeading,
                startRadius: 20,
                endRadius: 420
            )
            .ignoresSafeArea()

            RadialGradient(
                colors: [
                    Color(red: 0.06, green: 0.72, blue: 0.51).opacity(colorScheme == .dark ? 0.16 : 0.10),
                    .clear,
                ],
                center: .bottomTrailing,
                startRadius: 10,
                endRadius: 360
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
        tint: Color? = nil,
        interactive: Bool = false
    ) -> some View {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            let base = tint.map { Glass.regular.tint($0) } ?? Glass.regular
            let styled = interactive ? base.interactive() : base
            self.glassEffect(styled, in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            #else
            self.fallbackGlassSurface(shape: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous), tint: tint)
            #endif
        } else {
            self.fallbackGlassSurface(shape: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous), tint: tint)
        }
    }

    @ViewBuilder
    func tactLiquidGlassPill(
        tint: Color? = nil,
        interactive: Bool = true
    ) -> some View {
        if #available(iOS 26.0, *) {
            #if compiler(>=6.2)
            let base = tint.map { Glass.regular.tint($0) } ?? Glass.regular
            let styled = interactive ? base.interactive() : base
            self.glassEffect(styled, in: Capsule())
            #else
            self.fallbackGlassSurface(shape: Capsule(), tint: tint)
            #endif
        } else {
            self.fallbackGlassSurface(shape: Capsule(), tint: tint)
        }
    }

    private func fallbackGlassSurface<S: InsettableShape>(shape: S, tint: Color?) -> some View {
        self
            .background {
                ZStack {
                    shape.fill(.ultraThinMaterial)
                    if let tint {
                        shape.fill(tint.opacity(0.14))
                    }
                }
            }
            .overlay {
                shape.strokeBorder(
                    LinearGradient(
                        colors: [Color.white.opacity(0.65), Color.white.opacity(0.14)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    ),
                    lineWidth: 1
                )
            }
            .shadow(color: Color.black.opacity(0.06), radius: 12, x: 0, y: 6)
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
