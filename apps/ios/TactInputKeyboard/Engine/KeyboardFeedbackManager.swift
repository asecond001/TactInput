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

/// Manages calibrated Taptic Engine haptics (5 crisp levels) and system click audio
/// for the pure-UIKit keyboard without heavy CoreHaptics `AVAudioSession` overhead.
@MainActor
public final class KeyboardFeedbackManager {
    private lazy var lightImpact = UIImpactFeedbackGenerator(style: .light)
    private lazy var rigidImpact = UIImpactFeedbackGenerator(style: .rigid)
    private lazy var mediumImpact = UIImpactFeedbackGenerator(style: .medium)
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

    public func playLevelPreview(strength: KeyboardHapticStrength) {
        let gen = impactGenerator(for: strength)
        gen.impactOccurred(intensity: impactIntensity(for: strength, kind: .standard))
        gen.prepare()
    }

    public func playSelectionHaptic(hapticEnabled: Bool) {
        guard hapticEnabled else { return }
        selectionFeedback.selectionChanged()
        selectionFeedback.prepare()
    }

    public func playLightConfirmHaptic(hapticEnabled: Bool, strength: KeyboardHapticStrength) {
        _ = strength
        guard hapticEnabled else { return }
        selectionFeedback.selectionChanged()
        selectionFeedback.prepare()
    }

    private func impactGenerator(for strength: KeyboardHapticStrength) -> UIImpactFeedbackGenerator {
        switch strength {
        case .subtle: return lightImpact
        case .light, .medium, .firm: return rigidImpact
        case .strong: return mediumImpact
        }
    }

    private func impactIntensity(for strength: KeyboardHapticStrength, kind: KeyboardPressFeedbackKind) -> CGFloat {
        switch strength {
        case .subtle:
            switch kind {
            case .standard: return 0.42
            case .delete: return 0.48
            case .deleteRepeat: return 0.34
            case .modifier: return 0.36
            }
        case .light:
            switch kind {
            case .standard: return 0.45
            case .delete: return 0.52
            case .deleteRepeat: return 0.36
            case .modifier: return 0.40
            }
        case .medium:
            switch kind {
            case .standard: return 0.68
            case .delete: return 0.74
            case .deleteRepeat: return 0.52
            case .modifier: return 0.58
            }
        case .firm:
            switch kind {
            case .standard: return 0.90
            case .delete: return 0.95
            case .deleteRepeat: return 0.68
            case .modifier: return 0.78
            }
        case .strong:
            switch kind {
            case .standard: return 0.95
            case .delete: return 1.00
            case .deleteRepeat: return 0.72
            case .modifier: return 0.85
            }
        }
    }

    private static func soundID(for kind: KeyboardPressFeedbackKind) -> SystemSoundID {
        switch kind {
        case .standard: return 1104
        case .delete, .deleteRepeat: return 1155
        case .modifier: return 1156
        }
    }
}
