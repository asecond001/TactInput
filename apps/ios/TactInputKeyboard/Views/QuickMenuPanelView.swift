import UIKit

@MainActor public protocol QuickMenuPanelDelegate: AnyObject {
    func quickMenuDidTapToggleHaptic()
    func quickMenuDidTapCycleHapticStrength()
    func quickMenuDidTapToggleSound()
    func quickMenuDidTapTogglePinyinDisplayMode()
    func quickMenuDidTapToggleLanguage()
    func quickMenuDidTapToggleFuzzy()
    func quickMenuDidTapOpenClipboard()
    func quickMenuDidTapOpenAppSettings()
    func quickMenuDidTapClose()
}

/// Compact 2x4 quick-action panel revealed when tapping the top-left menu button.
/// Built lazily on first tap so cold start stays under the 150 ms / 35 MB budgets.
public final class QuickMenuPanelView: UIView {
    public weak var delegate: QuickMenuPanelDelegate?

    private let headerStack = UIStackView()
    private let titleLabel = UILabel()
    private let closeButton: UIButton

    private let gridStack = UIStackView()
    private let row1 = UIStackView()
    private let row2 = UIStackView()

    private let hapticTile: QuickTileControl
    private let hapticLevelTile: QuickTileControl
    private let soundTile: QuickTileControl
    private let pinyinModeTile: QuickTileControl

    private let langTile: QuickTileControl
    private let fuzzyTile: QuickTileControl
    private let clipboardTile: QuickTileControl
    private let appSettingsTile: QuickTileControl

    public override init(frame: CGRect) {
        self.closeButton = TactGlassUIKitFactory.makeGlassButton(
            title: "返回键盘",
            systemImage: "keyboard",
            prominent: true,
            tint: UIColor.systemBlue.withAlphaComponent(0.85),
            pointSize: 12
        )
        self.hapticTile = QuickTileControl(title: "按键振动", systemImage: "iphone.radiowaves.left.and.right")
        self.hapticLevelTile = QuickTileControl(title: "档位·清脆", systemImage: "waveform")
        self.soundTile = QuickTileControl(title: "按键音效", systemImage: "speaker.wave.2")
        self.pinyinModeTile = QuickTileControl(title: "候选上方", systemImage: "character.cursor.ibeam")

        self.langTile = QuickTileControl(title: "中 / EN", systemImage: "globe")
        self.fuzzyTile = QuickTileControl(title: "模糊音", systemImage: "sparkles")
        self.clipboardTile = QuickTileControl(title: "剪贴板", systemImage: "doc.on.clipboard")
        self.appSettingsTile = QuickTileControl(title: "完整设置", systemImage: "gearshape")

        super.init(frame: frame)
        setupViews()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private func setupViews() {
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear

        titleLabel.font = .systemFont(ofSize: 13, weight: .semibold)
        titleLabel.textColor = .label
        titleLabel.text = "快捷功能"

        closeButton.addTarget(self, action: #selector(onClose), for: .touchUpInside)

        headerStack.translatesAutoresizingMaskIntoConstraints = false
        headerStack.axis = .horizontal
        headerStack.alignment = .center
        headerStack.spacing = 8
        headerStack.addArrangedSubview(titleLabel)
        headerStack.addArrangedSubview(UIView())
        headerStack.addArrangedSubview(closeButton)

        hapticTile.addTarget(self, action: #selector(onHaptic), for: .touchUpInside)
        hapticLevelTile.addTarget(self, action: #selector(onHapticLevel), for: .touchUpInside)
        soundTile.addTarget(self, action: #selector(onSound), for: .touchUpInside)
        pinyinModeTile.addTarget(self, action: #selector(onPinyinMode), for: .touchUpInside)

        langTile.addTarget(self, action: #selector(onLanguage), for: .touchUpInside)
        fuzzyTile.addTarget(self, action: #selector(onFuzzy), for: .touchUpInside)
        clipboardTile.addTarget(self, action: #selector(onClipboard), for: .touchUpInside)
        appSettingsTile.addTarget(self, action: #selector(onAppSettings), for: .touchUpInside)

        row1.axis = .horizontal
        row1.distribution = .fillEqually
        row1.spacing = 8
        for tile in [hapticTile, hapticLevelTile, soundTile, pinyinModeTile] {
            row1.addArrangedSubview(tile)
        }

        row2.axis = .horizontal
        row2.distribution = .fillEqually
        row2.spacing = 8
        for tile in [langTile, fuzzyTile, clipboardTile, appSettingsTile] {
            row2.addArrangedSubview(tile)
        }

        gridStack.translatesAutoresizingMaskIntoConstraints = false
        gridStack.axis = .vertical
        gridStack.distribution = .fillEqually
        gridStack.spacing = 8
        gridStack.addArrangedSubview(row1)
        gridStack.addArrangedSubview(row2)

        addSubview(headerStack)
        addSubview(gridStack)

        NSLayoutConstraint.activate([
            headerStack.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            headerStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            headerStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            headerStack.heightAnchor.constraint(equalToConstant: 30),

            gridStack.topAnchor.constraint(equalTo: headerStack.bottomAnchor, constant: 8),
            gridStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            gridStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            gridStack.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -6),
        ])
    }

    public func updateState(
        settings: GestureSettings,
        imeConfig: ImeV2Config,
        isChinese: Bool,
        badge: String
    ) {
        titleLabel.text = "快捷功能 · \(badge)"
        hapticTile.configure(
            active: settings.hapticFeedbackEnabled,
            title: settings.hapticFeedbackEnabled ? "振动·\(settings.hapticStrength.label)" : "按键振动"
        )
        hapticLevelTile.configure(
            active: settings.hapticFeedbackEnabled,
            title: "档位·\(settings.hapticStrength.label)"
        )
        soundTile.configure(active: settings.soundFeedbackEnabled, title: "按键音效")
        pinyinModeTile.configure(
            active: settings.pinyinDisplayMode == .inlineInInputBox,
            title: settings.pinyinDisplayMode.shortLabel
        )
        langTile.configure(active: isChinese, title: isChinese ? "当前：中文" : "当前：英文")
        fuzzyTile.configure(active: imeConfig.fuzzy.enabled, title: "模糊音")
    }

    @objc private func onHaptic() { delegate?.quickMenuDidTapToggleHaptic() }
    @objc private func onHapticLevel() { delegate?.quickMenuDidTapCycleHapticStrength() }
    @objc private func onSound() { delegate?.quickMenuDidTapToggleSound() }
    @objc private func onPinyinMode() { delegate?.quickMenuDidTapTogglePinyinDisplayMode() }
    @objc private func onLanguage() { delegate?.quickMenuDidTapToggleLanguage() }
    @objc private func onFuzzy() { delegate?.quickMenuDidTapToggleFuzzy() }
    @objc private func onClipboard() { delegate?.quickMenuDidTapOpenClipboard() }
    @objc private func onAppSettings() { delegate?.quickMenuDidTapOpenAppSettings() }
    @objc private func onClose() { delegate?.quickMenuDidTapClose() }
}

private final class QuickTileControl: UIControl {
    private let iconView = UIImageView()
    private let titleLabel = UILabel()
    private var isActive = false

    init(title: String, systemImage: String) {
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        layer.cornerCurve = .continuous
        layer.cornerRadius = 14
        layer.borderWidth = 0.6

        let symCfg = UIImage.SymbolConfiguration(pointSize: 18, weight: .medium)
        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.image = UIImage(systemName: systemImage, withConfiguration: symCfg)
        iconView.contentMode = .scaleAspectFit

        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.font = .systemFont(ofSize: 12, weight: .medium)
        titleLabel.textAlignment = .center
        titleLabel.text = title
        titleLabel.adjustsFontSizeToFitWidth = true
        titleLabel.minimumScaleFactor = 0.8

        addSubview(iconView)
        addSubview(titleLabel)

        NSLayoutConstraint.activate([
            iconView.centerXAnchor.constraint(equalTo: centerXAnchor),
            iconView.centerYAnchor.constraint(equalTo: centerYAnchor, constant: -10),
            iconView.heightAnchor.constraint(equalToConstant: 24),

            titleLabel.topAnchor.constraint(equalTo: iconView.bottomAnchor, constant: 6),
            titleLabel.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            titleLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
        ])

        applyAppearance()
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.applyAppearance()
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(active: Bool, title: String) {
        isActive = active
        titleLabel.text = title
        applyAppearance()
    }

    private static let activeFill = UIColor { traits in
        UIColor.systemBlue.withAlphaComponent(traits.userInterfaceStyle == .dark ? 0.28 : 0.16)
    }
    private static let idleFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.14)
            : UIColor.white.withAlphaComponent(0.76)
    }
    private static let activeBorder = UIColor.systemBlue.withAlphaComponent(0.55)
    private static let idleBorder = UIColor { traits in
        UIColor.white.withAlphaComponent(traits.userInterfaceStyle == .dark ? 0.20 : 0.65)
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            applyAppearance()
        }
    }

    private func applyAppearance() {
        let resolvedTraits = traitCollection
        if isActive {
            let fill = Self.activeFill.resolvedColor(with: resolvedTraits)
            backgroundColor = fill
            layer.backgroundColor = fill.cgColor
            layer.borderColor = Self.activeBorder.resolvedColor(with: resolvedTraits).cgColor
            iconView.tintColor = .systemBlue
            titleLabel.textColor = .systemBlue
        } else {
            let fill = Self.idleFill.resolvedColor(with: resolvedTraits)
            backgroundColor = fill
            layer.backgroundColor = fill.cgColor
            layer.borderColor = Self.idleBorder.resolvedColor(with: resolvedTraits).cgColor
            iconView.tintColor = .label
            titleLabel.textColor = .label
        }
    }

    override var isHighlighted: Bool {
        didSet { alpha = isHighlighted ? 0.6 : 1.0 }
    }
}
