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

/// Compact beautified Liquid Glass 2x4 Control-Center-style quick-action panel
/// revealed when tapping the top-left menu button. Built lazily on first tap so
/// cold start stays under the 150 ms / 35 MB budgets.
public final class QuickMenuPanelView: UIView {
    public weak var delegate: QuickMenuPanelDelegate?

    private let glassSurface: LiquidGlassSurfaceView
    private let headerStack = UIStackView()
    private let statusDot = UIView()
    private let titleLabel = UILabel()
    private let badgePill = UILabel()
    private let closeButton: UIButton

    private let headerDivider = UIView()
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

    private var allTiles: [QuickTileControl] {
        [
            hapticTile,
            hapticLevelTile,
            soundTile,
            pinyinModeTile,
            langTile,
            fuzzyTile,
            clipboardTile,
            appSettingsTile,
        ]
    }

    public var hasLiquidGlassContainerForTesting: Bool {
        glassSurface.superview === self
    }

    public var tileCountForTesting: Int {
        allTiles.count
    }

    public func tileLayerBackgroundAlphasForTesting() -> [CGFloat] {
        allTiles.compactMap { $0.layer.backgroundColor?.alpha }
    }

    public var tilesFitWithinBoundsForTesting: Bool {
        allTiles.allSatisfy { tile in
            tile.bounds.height >= 64 && tile.subtitleMaxYForTesting <= tile.bounds.height + 0.5
        }
    }

    public override init(frame: CGRect) {
        self.glassSurface = LiquidGlassSurfaceView(
            style: .regular,
            shape: .fixed(20),
            interactive: false,
            tintColor: nil
        )
        self.closeButton = TactGlassUIKitFactory.makeGlassButton(
            title: "返回",
            systemImage: "chevron.down",
            prominent: false,
            tint: nil,
            pointSize: 11.5
        )
        self.hapticTile = QuickTileControl(
            title: "按键振动",
            subtitle: "已开启",
            systemImage: "iphone.radiowaves.left.and.right",
            accent: .systemBlue
        )
        self.hapticLevelTile = QuickTileControl(
            title: "振动档位",
            subtitle: "清脆",
            systemImage: "waveform",
            accent: .systemIndigo
        )
        self.soundTile = QuickTileControl(
            title: "按键音效",
            subtitle: "已开启",
            systemImage: "speaker.wave.2",
            accent: .systemOrange
        )
        self.pinyinModeTile = QuickTileControl(
            title: "拼音显示",
            subtitle: "候选上方",
            systemImage: "character.cursor.ibeam",
            accent: .systemPurple
        )

        self.langTile = QuickTileControl(
            title: "中英切换",
            subtitle: "中文",
            systemImage: "globe",
            accent: .systemBlue
        )
        self.fuzzyTile = QuickTileControl(
            title: "模糊音",
            subtitle: "已关闭",
            systemImage: "sparkles",
            accent: .systemTeal
        )
        self.clipboardTile = QuickTileControl(
            title: "剪贴板",
            subtitle: "加密历史",
            systemImage: "doc.on.clipboard",
            accent: .systemBlue
        )
        self.appSettingsTile = QuickTileControl(
            title: "完整设置",
            subtitle: "主应用",
            systemImage: "gearshape",
            accent: .systemGray
        )

        super.init(frame: frame)
        setupViews()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    public func updateGlassStyle(_ style: KeyboardGlassStyle) {
        glassSurface.update(style: style)
    }

    private func setupViews() {
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear

        addSubview(glassSurface)
        NSLayoutConstraint.activate([
            glassSurface.topAnchor.constraint(equalTo: topAnchor, constant: 2),
            glassSurface.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
            glassSurface.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            glassSurface.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -2),
        ])

        let content = glassSurface.contentView

        statusDot.translatesAutoresizingMaskIntoConstraints = false
        statusDot.backgroundColor = .systemBlue
        statusDot.layer.cornerRadius = 3.5

        titleLabel.font = .systemFont(ofSize: 13.5, weight: .semibold)
        titleLabel.textColor = .label
        titleLabel.text = "快捷功能"
        titleLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        badgePill.translatesAutoresizingMaskIntoConstraints = false
        badgePill.font = .systemFont(ofSize: 10.5, weight: .medium)
        badgePill.textColor = .secondaryLabel
        badgePill.textAlignment = .center
        badgePill.lineBreakMode = .byTruncatingTail
        badgePill.adjustsFontSizeToFitWidth = true
        badgePill.minimumScaleFactor = 0.78
        badgePill.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        badgePill.layer.cornerCurve = .continuous
        badgePill.layer.cornerRadius = 9.5
        badgePill.layer.masksToBounds = true
        badgePill.backgroundColor = UIColor.secondarySystemFill
        badgePill.text = "  离线模式  "

        if var cfg = closeButton.configuration {
            cfg.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
            cfg.imagePadding = 3
            closeButton.configuration = cfg
        }
        closeButton.setContentCompressionResistancePriority(.required, for: .horizontal)
        closeButton.addTarget(self, action: #selector(onClose), for: .touchUpInside)

        headerStack.translatesAutoresizingMaskIntoConstraints = false
        headerStack.axis = .horizontal
        headerStack.alignment = .center
        headerStack.spacing = 6
        headerStack.addArrangedSubview(statusDot)
        headerStack.addArrangedSubview(titleLabel)
        headerStack.addArrangedSubview(badgePill)
        headerStack.addArrangedSubview(UIView())
        headerStack.addArrangedSubview(closeButton)

        headerDivider.translatesAutoresizingMaskIntoConstraints = false
        headerDivider.backgroundColor = UIColor.separator.withAlphaComponent(0.24)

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
        gridStack.spacing = 6
        gridStack.addArrangedSubview(row1)
        gridStack.addArrangedSubview(row2)

        content.addSubview(headerStack)
        content.addSubview(headerDivider)
        content.addSubview(gridStack)

        NSLayoutConstraint.activate([
            statusDot.widthAnchor.constraint(equalToConstant: 7),
            statusDot.heightAnchor.constraint(equalToConstant: 7),
            badgePill.heightAnchor.constraint(equalToConstant: 19),
            closeButton.heightAnchor.constraint(equalToConstant: 26),

            headerStack.topAnchor.constraint(equalTo: content.topAnchor, constant: 7),
            headerStack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 12),
            headerStack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -12),
            headerStack.heightAnchor.constraint(equalToConstant: 26),

            headerDivider.topAnchor.constraint(equalTo: headerStack.bottomAnchor, constant: 5),
            headerDivider.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 12),
            headerDivider.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -12),
            headerDivider.heightAnchor.constraint(equalToConstant: 0.35),

            gridStack.topAnchor.constraint(equalTo: headerDivider.bottomAnchor, constant: 7),
            gridStack.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 10),
            gridStack.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -10),
            gridStack.bottomAnchor.constraint(equalTo: content.bottomAnchor, constant: -7),
        ])
    }

    public func updateState(
        settings: GestureSettings,
        imeConfig: ImeV2Config,
        isChinese: Bool,
        badge: String
    ) {
        badgePill.text = "  \(badge)  "
        let isSynced = badge.contains("局域网") || badge.contains("中继")
        statusDot.backgroundColor = isSynced ? .systemGreen : .systemBlue

        hapticTile.configure(
            active: settings.hapticFeedbackEnabled,
            title: "按键振动",
            subtitle: settings.hapticFeedbackEnabled ? "已开启" : "已关闭"
        )
        hapticLevelTile.configure(
            active: settings.hapticFeedbackEnabled,
            title: "振动档位",
            subtitle: settings.hapticStrength.label
        )
        soundTile.configure(
            active: settings.soundFeedbackEnabled,
            title: "按键音效",
            subtitle: settings.soundFeedbackEnabled ? "已开启" : "已关闭"
        )
        pinyinModeTile.configure(
            active: settings.pinyinDisplayMode == .inlineInInputBox,
            title: "拼音显示",
            subtitle: settings.pinyinDisplayMode.shortLabel
        )
        langTile.configure(
            active: isChinese,
            title: "中英切换",
            subtitle: isChinese ? "当前中文" : "当前英文"
        )
        fuzzyTile.configure(
            active: imeConfig.fuzzy.enabled,
            title: "模糊音",
            subtitle: imeConfig.fuzzy.enabled ? "已开启" : "已关闭"
        )
        clipboardTile.configure(
            active: false,
            title: "剪贴板",
            subtitle: "加密历史"
        )
        appSettingsTile.configure(
            active: false,
            title: "完整设置",
            subtitle: "主应用"
        )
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
    private let iconBadge = UIView()
    private let iconView = UIImageView()
    private let titleLabel = UILabel()
    private let subtitleLabel = UILabel()
    private let accent: UIColor
    private var isActive = false

    var subtitleMaxYForTesting: CGFloat {
        subtitleLabel.frame.maxY
    }

    init(title: String, subtitle: String, systemImage: String, accent: UIColor) {
        self.accent = accent
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        layer.cornerCurve = .continuous
        layer.cornerRadius = 14
        layer.borderWidth = 0.5

        iconBadge.translatesAutoresizingMaskIntoConstraints = false
        iconBadge.isUserInteractionEnabled = false
        iconBadge.layer.cornerCurve = .continuous
        iconBadge.layer.cornerRadius = 8

        let symCfg = UIImage.SymbolConfiguration(pointSize: 14, weight: .semibold)
        iconView.translatesAutoresizingMaskIntoConstraints = false
        iconView.image = UIImage(systemName: systemImage, withConfiguration: symCfg)
        iconView.contentMode = .scaleAspectFit
        iconBadge.addSubview(iconView)

        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.font = .systemFont(ofSize: 11.5, weight: .semibold)
        titleLabel.textAlignment = .center
        titleLabel.text = title
        titleLabel.textColor = .label
        titleLabel.adjustsFontSizeToFitWidth = true
        titleLabel.minimumScaleFactor = 0.85

        subtitleLabel.translatesAutoresizingMaskIntoConstraints = false
        subtitleLabel.font = .systemFont(ofSize: 9.5, weight: .medium)
        subtitleLabel.textAlignment = .center
        subtitleLabel.text = subtitle
        subtitleLabel.adjustsFontSizeToFitWidth = true
        subtitleLabel.minimumScaleFactor = 0.85

        addSubview(iconBadge)
        addSubview(titleLabel)
        addSubview(subtitleLabel)

        NSLayoutConstraint.activate([
            iconBadge.centerXAnchor.constraint(equalTo: centerXAnchor),
            iconBadge.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            iconBadge.widthAnchor.constraint(equalToConstant: 26),
            iconBadge.heightAnchor.constraint(equalToConstant: 26),

            iconView.centerXAnchor.constraint(equalTo: iconBadge.centerXAnchor),
            iconView.centerYAnchor.constraint(equalTo: iconBadge.centerYAnchor),
            iconView.widthAnchor.constraint(equalToConstant: 16),
            iconView.heightAnchor.constraint(equalToConstant: 16),

            titleLabel.topAnchor.constraint(equalTo: iconBadge.bottomAnchor, constant: 5),
            titleLabel.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            titleLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),

            subtitleLabel.topAnchor.constraint(equalTo: titleLabel.bottomAnchor, constant: 1),
            subtitleLabel.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            subtitleLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            subtitleLabel.bottomAnchor.constraint(lessThanOrEqualTo: bottomAnchor, constant: -4),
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

    func configure(active: Bool, title: String, subtitle: String) {
        isActive = active
        titleLabel.text = title
        subtitleLabel.text = subtitle
        applyAppearance()
    }

    private static let idleFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.11)
            : UIColor.white.withAlphaComponent(0.62)
    }
    private static let idleBadgeFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.14)
            : UIColor.black.withAlphaComponent(0.06)
    }
    private static let idleBorder = UIColor { traits in
        UIColor.white.withAlphaComponent(traits.userInterfaceStyle == .dark ? 0.16 : 0.65)
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            applyAppearance()
        }
    }

    private func applyAppearance() {
        let resolvedTraits = traitCollection
        let dark = resolvedTraits.userInterfaceStyle == .dark
        let resolvedAccent = accent.resolvedColor(with: resolvedTraits)
        let activeTileFill = accent.withAlphaComponent(dark ? 0.22 : 0.14).resolvedColor(with: resolvedTraits)
        let activeTileBorder = accent.withAlphaComponent(dark ? 0.45 : 0.36).resolvedColor(with: resolvedTraits)

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        if isActive {
            backgroundColor = activeTileFill
            layer.backgroundColor = activeTileFill.cgColor
            layer.borderColor = activeTileBorder.cgColor
            iconBadge.backgroundColor = resolvedAccent
            iconBadge.layer.backgroundColor = resolvedAccent.cgColor
            iconView.tintColor = .white
            titleLabel.textColor = .label
            subtitleLabel.textColor = resolvedAccent
        } else {
            let fill = Self.idleFill.resolvedColor(with: resolvedTraits)
            let badgeFill = Self.idleBadgeFill.resolvedColor(with: resolvedTraits)
            backgroundColor = fill
            layer.backgroundColor = fill.cgColor
            layer.borderColor = Self.idleBorder.resolvedColor(with: resolvedTraits).cgColor
            iconBadge.backgroundColor = badgeFill
            iconBadge.layer.backgroundColor = badgeFill.cgColor
            iconView.tintColor = .label
            titleLabel.textColor = .label
            subtitleLabel.textColor = .secondaryLabel
        }
        CATransaction.commit()
    }

    override var isHighlighted: Bool {
        didSet {
            UIView.animate(withDuration: 0.12, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction]) {
                self.transform = self.isHighlighted ? CGAffineTransform(scaleX: 0.95, y: 0.95) : .identity
                self.alpha = self.isHighlighted ? 0.82 : 1.0
            }
        }
    }
}
