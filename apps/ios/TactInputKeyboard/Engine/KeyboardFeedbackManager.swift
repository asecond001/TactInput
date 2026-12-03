import UIKit
import AudioToolbox

/// Non-actor-isolated background sound player so `AudioServicesPlaySystemSound` never
/// stalls the main thread and never traps Swift 6's `@MainActor` executor assertions.
private final class BackgroundSoundPlayer: @unchecked Sendable {
    static let shared = BackgroundSoundPlayer()
    private let queue = DispatchQueue(label: "com.tactinput.ios.feedbackSound", qos: .userInteractive)

    func play(_ soundID: SystemSoundID) {
        queue.async {
            AudioServicesPlaySystemSound(soundID)
        }
    }
}

/// Manages Taptic Engine haptics and system click audio for the pure-UIKit keyboard.
@MainActor
public final class KeyboardFeedbackManager {
    private lazy var lightImpact = UIImpactFeedbackGenerator(style: .light)
    private lazy var mediumImpact = UIImpactFeedbackGenerator(style: .medium)
    private lazy var heavyImpact = UIImpactFeedbackGenerator(style: .heavy)
    private lazy var selectionFeedback = UISelectionFeedbackGenerator()

    public init() {}

    public func prepare(hapticEnabled: Bool, strength: KeyboardHapticStrength) {
        guard hapticEnabled else { return }
        impactGenerator(for: strength).prepare()
        selectionFeedback.prepare()
    }

    public func playKeyPress(
        kind: KeyboardPressFeedbackKind,
        hapticEnabled: Bool,
        strength: KeyboardHapticStrength,
        soundEnabled: Bool,
        hasFullAccess: Bool
    ) {
        if hapticEnabled {
            let gen = impactGenerator(for: strength)
            let intensity = impactIntensity(for: strength, kind: kind)
            gen.impactOccurred(intensity: intensity)
            gen.prepare()
        }
        if soundEnabled {
            if hasFullAccess {
                BackgroundSoundPlayer.shared.play(Self.soundID(for: kind))
            } else {
                UIDevice.current.playInputClick()
            }
        }
    }

    public func playSelectionHaptic(hapticEnabled: Bool) {
        guard hapticEnabled else { return }
        selectionFeedback.selectionChanged()
        selectionFeedback.prepare()
    }

    public func playLightConfirmHaptic(hapticEnabled: Bool, strength: KeyboardHapticStrength) {
        guard hapticEnabled else { return }
        let gen = impactGenerator(for: strength)
        gen.impactOccurred(intensity: min(0.65, impactIntensity(for: strength, kind: .modifier)))
        gen.prepare()
    }

    private func impactGenerator(for strength: KeyboardHapticStrength) -> UIImpactFeedbackGenerator {
        switch strength {
        case .light: return lightImpact
        case .medium: return mediumImpact
        case .strong: return heavyImpact
        }
    }

    private func impactIntensity(for strength: KeyboardHapticStrength, kind: KeyboardPressFeedbackKind) -> CGFloat {
        let base: CGFloat
        switch strength {
        case .light: base = 0.85
        case .medium: base = 0.90
        case .strong: base = 1.00
        }
        return kind == .modifier ? base * 0.92 : base
    }

    private static func soundID(for kind: KeyboardPressFeedbackKind) -> SystemSoundID {
        switch kind {
        case .standard: return 1104
        case .delete: return 1155
        case .modifier: return 1156
        }
    }
}
