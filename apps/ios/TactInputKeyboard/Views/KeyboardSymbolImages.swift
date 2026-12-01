import UIKit

/// SF Symbols used by the keyboard chrome, decoded once and off the main thread.
///
/// The first `UIImage(systemName:)` call in a process loads the CoreGlyphs symbol catalog,
/// which dominated toolbar construction on cold start. `UIImage` is immutable and safe to
/// create on any thread, so `KeyboardViewController` decodes these in a background
/// `KeyboardStartupTask` while `UIInputViewController` sets itself up.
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
    }

    private let images: [Name: UIImage]

    private init(images: [Name: UIImage]) {
        self.images = images
    }

    /// Safe to call from any thread.
    public static func load() -> KeyboardSymbolImages {
        var images: [Name: UIImage] = [:]
        for name in Name.allCases {
            images[name] = UIImage(systemName: name.rawValue, withConfiguration: name.configuration)
        }
        return KeyboardSymbolImages(images: images)
    }

    /// Falls back to a synchronous lookup so callers never render a missing icon.
    public subscript(_ name: Name) -> UIImage? {
        images[name] ?? UIImage(systemName: name.rawValue, withConfiguration: name.configuration)
    }
}
