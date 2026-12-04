import Foundation

/// Shared App Group & filesystem layout contract between the iOS Host App
/// (`TactInputApp`) and the pure-offline Keyboard Extension (`TactInputKeyboard`).
///
/// Mirrors PC's `%LOCALAPPDATA%\TactInput\data\` layout while preserving strict
/// iOS sandbox and zero-network physical isolation.
public enum TactAppGroup {
    public static let identifier = "group.com.tactinput.shared"
    public static let keyboardBundleIdentifier = "com.tactinput.ios.keyboard"
    public static let defaultGitHubRepo = "asecond001/TactInput"
    public static let appVersion = "0.5.0"
    public static let settingsDeepLinkURL = URL(string: "tactinput://settings")!
    public static let bonjourServiceType = "_tactinput._tcp"
    public static let defaultMulticastGroup = "239.255.77.77"
    public static let defaultMulticastPort: UInt16 = 41_777

    /// Resolve the shared App Group container URL, falling back to an isolated
    /// Application Support directory in unit tests or unentitled simulator runs.
    public static func containerURL(fileManager: FileManager = .default) -> URL {
        if let groupURL = fileManager.containerURL(forSecurityApplicationGroupIdentifier: identifier) {
            return groupURL
        }
        let fallbackBase = fileManager.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? fileManager.temporaryDirectory
        return fallbackBase.appendingPathComponent("TactInputShared", isDirectory: true)
    }

    public static func dataDirectory(in base: URL? = nil, fileManager: FileManager = .default) -> URL {
        let root = base ?? containerURL(fileManager: fileManager)
        let dir = root.appendingPathComponent("data", isDirectory: true)
        ensureDirectory(dir, fileManager: fileManager)
        return dir
    }

    public static func dictsDirectory(in base: URL? = nil, fileManager: FileManager = .default) -> URL {
        let root = base ?? containerURL(fileManager: fileManager)
        let dir = root.appendingPathComponent("dicts", isDirectory: true)
        ensureDirectory(dir, fileManager: fileManager)
        return dir
    }

    public static func dictPacksDirectory(in base: URL? = nil, fileManager: FileManager = .default) -> URL {
        let dir = dictsDirectory(in: base, fileManager: fileManager).appendingPathComponent("packs", isDirectory: true)
        ensureDirectory(dir, fileManager: fileManager)
        return dir
    }

    /// Every path helper funnels through here. Creating a directory is a filesystem syscall
    /// (and fails noisily in a read-only keyboard sandbox), so attempt it once per process.
    private static func ensureDirectory(_ dir: URL, fileManager: FileManager) {
        let key = dir.standardizedFileURL.path
        guard EnsuredDirectories.shared.claim(key) else { return }
        try? fileManager.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    public static func configURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("config.json", isDirectory: false)
    }

    public static func imeConfigURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("ime_config.json", isDirectory: false)
    }

    public static func activeDictManifestURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("dicts_active.json", isDirectory: false)
    }

    public static func clipboardDBURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("clipboard.db", isDirectory: false)
    }

    public static func syncStatusURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("sync_status.json", isDirectory: false)
    }

    public static func appSettingsURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("app_settings.json", isDirectory: false)
    }

    public static func gestureSettingsURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("gesture_settings.json", isDirectory: false)
    }

    public static func outboxURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("keyboard_outbox.enc", isDirectory: false)
    }

    public static func binaryDictURL(in base: URL? = nil) -> URL {
        dictsDirectory(in: base).appendingPathComponent("tact_pinyin.tactdict", isDirectory: false)
    }

    public static func userDictURL(in base: URL? = nil) -> URL {
        dataDirectory(in: base).appendingPathComponent("user_dict.json", isDirectory: false)
    }
}

private final class EnsuredDirectories: @unchecked Sendable {
    static let shared = EnsuredDirectories()
    private let lock = NSLock()
    private var paths: Set<String> = []

    /// Returns `true` the first time `path` is seen in this process.
    func claim(_ path: String) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return paths.insert(path).inserted
    }
}

/// Cross-process Darwin notification names linking Host App and Keyboard Extension.
public enum TactDarwinNotification {
    public static let clipboardUpdated = "com.tactinput.ios.clipboardUpdated"
    public static let statusUpdated = "com.tactinput.ios.statusUpdated"
    public static let outboxUpdated = "com.tactinput.ios.outboxUpdated"
    public static let settingsUpdated = "com.tactinput.ios.settingsUpdated"
}
