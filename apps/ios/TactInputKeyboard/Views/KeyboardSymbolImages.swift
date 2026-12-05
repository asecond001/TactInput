import UIKit

/// SF Symbols used by the keyboard chrome, decoded off the main thread.
///
/// The first `UIImage(systemName:)` call in a process loads the CoreGlyphs symbol catalog,
/// which costs hundreds of milliseconds on a cold simulator. Nothing on the first-frame path
/// may wait for it: views start with `.empty` (text fallbacks) and receive the decoded set via
/// `applySymbols(_:)` once the background `KeyboardStartupTask` delivers it.
public struct KeyboardSymbolImages: Sendable {
    public enum Name: String, CaseIterable, Sendable {
        case menu = "square.grid.2x2"
        case settings = "gearshape"
        case dismiss = "chevron.down"
        case keyboardDismiss = "keyboard.chevron.compact.down"
        case scriptToggle = "character.book.closed"
        case hapticOn = "iphone.radiowaves.left.and.right"
        case hapticOff = "iphone.slash"
        case soundOn = "speaker.wave.2"
        case soundOff = "speaker.slash"
        case fuzzy = "sparkles"
        case pull = "arrow.down.circle"
        case push = "arrow.up.circle"
        case clipboard = "doc.on.clipboard"
        case prevPage = "chevron.left"
        case nextPage = "chevron.right"
        case chevronUp = "chevron.up"
        case shift = "shift"
        case shiftFill = "shift.fill"
        case capsLock = "capslock.fill"
        case backspace = "delete.left"
        case globe = "globe"

        /// Clean flat Doubao-style toolbar & keycap icon sizing.
        fileprivate var configuration: UIImage.SymbolConfiguration? {
            switch self {
            case .menu, .settings, .keyboardDismiss, .scriptToggle, .clipboard, .pull, .push,
                 .hapticOn, .hapticOff, .soundOn, .soundOff, .fuzzy:
                return UIImage.SymbolConfiguration(pointSize: 16.5, weight: .regular)
            case .prevPage, .nextPage:
                return UIImage.SymbolConfiguration(pointSize: 11.5, weight: .semibold)
            case .dismiss:
                return UIImage.SymbolConfiguration(pointSize: 14, weight: .medium)
            case .chevronUp:
                return UIImage.SymbolConfiguration(pointSize: 14, weight: .semibold)
            case .shift, .shiftFill, .capsLock, .backspace, .globe:
                return UIImage.SymbolConfiguration(pointSize: 18, weight: .regular)
            }
        }

        /// Plain system-font text shown until the symbol image arrives. Strictly uses ASCII or
        /// standard CJK characters (zero emoji / exotic Unicode symbols) so CoreText never loads
        /// `AppleColorEmoji` or `Apple Symbols` during the cold first-frame layout pass.
        public var fallbackTitle: String {
            switch self {
            case .menu: return "+"
            case .settings: return "设"
            case .dismiss: return "v"
            case .keyboardDismiss: return "收"
            case .scriptToggle: return "简"
            case .hapticOn: return "振"
            case .hapticOff: return "静"
            case .soundOn: return "音"
            case .soundOff: return "闭"
            case .fuzzy: return "糊"
            case .pull: return "拉"
            case .push: return "推"
            case .clipboard: return "剪"
            case .prevPage: return "<"
            case .nextPage: return ">"
            case .chevronUp: return "^"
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
