import Foundation

/// Lightweight Darwin Notification Center bridge (`CFNotificationCenterGetDarwinNotifyCenter`)
/// for signaling state changes between the iOS Host App and the offline Keyboard Extension.
public final class DarwinNotificationBridge {
    private var observations: [String: @MainActor @Sendable () -> Void] = [:]
    private let lock = NSLock()

    public init() {}

    deinit {
        removeAllObservers()
    }

    public static func post(_ name: String) {
        let center = CFNotificationCenterGetDarwinNotifyCenter()
        CFNotificationCenterPostNotification(center, CFNotificationName(name as CFString), nil, nil, true)
    }

    public func observe(_ name: String, handler: @escaping @MainActor @Sendable () -> Void) {
        lock.lock()
        observations[name] = handler
        lock.unlock()

        let center = CFNotificationCenterGetDarwinNotifyCenter()
        let observer = Unmanaged.passUnretained(self).toOpaque()
        CFNotificationCenterAddObserver(
            center,
            observer,
            { _, observerPtr, cfName, _, _ in
                guard let observerPtr, let cfName else { return }
                let instance = Unmanaged<DarwinNotificationBridge>.fromOpaque(observerPtr).takeUnretainedValue()
                let key = cfName.rawValue as String
                instance.invoke(for: key)
            },
            name as CFString,
            nil,
            .deliverImmediately
        )
    }

    public func removeAllObservers() {
        let center = CFNotificationCenterGetDarwinNotifyCenter()
        let observer = Unmanaged.passUnretained(self).toOpaque()
        CFNotificationCenterRemoveEveryObserver(center, observer)
        lock.lock()
        observations.removeAll()
        lock.unlock()
    }

    private func invoke(for name: String) {
        lock.lock()
        let handler = observations[name]
        lock.unlock()
        if let handler {
            DispatchQueue.main.async {
                handler()
            }
        }
    }
}
