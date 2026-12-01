import Foundation

/// Cold-start timing output, enabled with `TACT_STARTUP_DIAGNOSTICS=1`.
///
/// Lines are formatted on the caller's thread (so timestamps are exact) but written from a
/// background serial queue. A blocked stdout pipe — CI log backpressure — must never stall
/// the keyboard's main thread, nor be counted as part of whatever step is being timed.
public enum StartupDiagnostics {
    private static let queue = DispatchQueue(label: "TactInput.startup-diagnostics", qos: .utility)

    /// Read on every call (a cheap `getenv`) so tests can toggle it with `setenv`.
    public static var isEnabled: Bool {
        guard let value = getenv("TACT_STARTUP_DIAGNOSTICS") else { return false }
        return value.pointee == 0x31 && value.advanced(by: 1).pointee == 0 // "1"
    }

    public static func log(_ message: @autoclosure () -> String) {
        guard isEnabled else { return }
        let line = "Keyboard startup: \(message())"
        queue.async {
            print(line)
        }
    }

    /// Milliseconds since `start`, formatted with three decimals.
    public static func ms(since start: CFAbsoluteTime, until end: CFAbsoluteTime = CFAbsoluteTimeGetCurrent()) -> String {
        String(format: "%.3f", (end - start) * 1000)
    }
}
