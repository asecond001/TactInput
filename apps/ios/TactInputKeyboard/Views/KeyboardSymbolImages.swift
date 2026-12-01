import UIKit

/// SF Symbols used by the keyboard chrome, decoded off the main thread.
///
/// The first `UIImage(systemName:)` call in a process loads the CoreGlyphs symbol catalog,
/// which costs hundreds of milliseconds on a cold simulator. Nothing on the first-frame path
/// may wait for it: views start with `.empty` (text fallbacks) and receive the decoded set via
/// `applySymbols(_:)` once the background `KeyboardStartupTask` delivers it.
public struct KeyboardSymbolImages {
    public enum Name: String, CaseIterable {
        case pull = "arrow.down.circle"
        case push = "arrow.up.circle"
        case clipboard = "doc.on.clipboard"
        case prevPage = "chevron.left"
        case nextPage = "chevron.right"
        case shift = "shift"
        case shiftFill = "shift.fill"
        case capsLock = "capslock.fill"
        case backspace = "delete.left"
        case globe = "globe"

        /// Toolbar symbols match `TactGlassUIKitFactory.makeGlassButton(pointSize: 12)`;
        /// keycap symbols use the default configuration like `UIImage(systemName:)`.
        fileprivate var configuration: UIImage.SymbolConfiguration? {
            switch self {
            case .pull, .push, .clipboard, .prevPage, .nextPage:
                return UIImage.SymbolConfiguration(pointSize: 12, weight: .semibold)
            case .shift, .shiftFill, .capsLock, .backspace, .globe:
                return nil
            }
        }

        /// Plain system-font text shown until the symbol image arrives. Uses no emoji so it
        /// does not pull in the color emoji font on the cold path either.
        public var fallbackTitle: String {
            switch self {
            case .pull: return "↓"
            case .push: return "↑"
            case .clipboard: return "▤"
            case .prevPage: return "‹"
            case .nextPage: return "›"
            case .shift, .shiftFill: return "⇧"
            case .capsLock: return "⇪"
            case .backspace: return "⌫"
            case .globe: return "⊕"
            }
        }
    }

    private let images: [Name: UIImage]

    private init(images: [Name: UIImage]) {
        self.images = images
    }

    /// No images: what views render with before the background decode finishes.
    public static var empty: KeyboardSymbolImages { KeyboardSymbolImages(images: [:]) }

    public var isLoaded: Bool { !images.isEmpty }

    /// Loads the symbol catalog. Safe to call from any thread; never call it on the main
    /// thread during cold start.
    public static func load() -> KeyboardSymbolImages {
        var images: [Name: UIImage] = [:]
        for name in Name.allCases {
            images[name] = UIImage(systemName: name.rawValue, withConfiguration: name.configuration)
        }
        return KeyboardSymbolImages(images: images)
    }

    /// Never falls back to a synchronous catalog lookup; callers show `fallbackTitle` instead.
    public subscript(_ name: Name) -> UIImage? {
        images[name]
    }
}
