import UIKit

@MainActor public protocol QuickMenuPanelDelegate: AnyObject {
    func quickMenuDidTapToggleHaptic()
    func quickMenuDidTapCycleHapticStrength()
    func quickMenuDidTapToggleSound()
    func quickMenuDidTapTogglePinyinDisplayMode()
    func quickMenuDidTapToggleChineseScript()
    func quickMenuDidTapToggleFuzzy()
    func quickMenuDidTapOpenClipboard()
    func quickMenuDidTapOpenAppSettings()
    func quickMenuDidTapClose()
}

/// Clean matte Doubao-aligned 2x4 quick-action panel (zero Liquid Glass blur).
/// Built lazily on first tap so cold start stays under 150 ms / 35 MB budgets.
public final class QuickMenuPanelView: UIView {
    public weak var delegate: QuickMenuPanelDelegate?

    private static let panelFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.141, green: 0.149, blue: 0.165, alpha: 0.96)
            : UIColor(red: 0.941, green: 0.949, blue: 0.965, alpha: 0.96)
    }
    private static let panelBorder = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.08)
            : UIColor.black.withAlphaComponent(0.06)
    }
    private static let doubaoAccent = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.302, green: 0.545, blue: 1.0, alpha: 1.0)
            : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
    }
    private static let actionButtonFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.235, green: 0.247, blue: 0.275, alpha: 1.0)
            : UIColor.white
    }

    private let panelSurface = UIView()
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

    private let scriptTile: QuickTileControl
    private let fuzzyTile: QuickTileControl
    private let clipboardTile: QuickTileControl
    private let appSettingsTile: QuickTileControl

    private var allTiles: [QuickTileControl] {
        [
            hapticTile,
            hapticLevelTile,
            soundTile,
            pinyinModeTile,
            scriptTile,
            fuzzyTile,
            clipboardTile,
            appSettingsTile,
        ]
    }

    public var hasLiquidGlassContainerForTesting: Bool {
        false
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
        self.closeButton = Self.makeActionButton(title: "返回", systemImage: "chevron.down")
        self.hapticTile = QuickTileControl(
            title: "按键振动",
            subtitle: "已开启",
            systemImage: "iphone.radiowaves.left.and.right",
            accent: Self.doubaoAccent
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

        self.scriptTile = QuickTileControl(
            title: "简繁输出",
            subtitle: "简体中文",
            systemImage: "character.book.closed",
            accent: Self.doubaoAccent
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
            accent: Self.doubaoAccent
        )
        self.appSettingsTile = QuickTileControl(
            title: "完整设置",
            subtitle: "主应用",
            systemImage: "gearshape",
            accent: .systemGray
        )

        super.init(frame: frame)
        setupViews()
        applyPanelTheme()
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.applyPanelTheme()
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    public func updateGlassStyle(_ style: KeyboardGlassStyle) {
        _ = style
        applyPanelTheme()
    }

    private static func makeActionButton(title: String, systemImage: String) -> UIButton {
        var cfg = UIButton.Configuration.filled()
        cfg.title = title
        let symCfg = UIImage.SymbolConfiguration(pointSize: 11.5, weight: .semibold)
        cfg.image = UIImage(systemName: systemImage, withConfiguration: symCfg)
        cfg.imagePadding = 3
        cfg.cornerStyle = .capsule
        cfg.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
        cfg.baseBackgroundColor = actionButtonFill
        cfg.baseForegroundColor = .label
        cfg.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
            var out = incoming
            out.font = .systemFont(ofSize: 11.5, weight: .medium)
            return out
        }
        let btn = UIButton(configuration: cfg)
        btn.translatesAutoresizingMaskIntoConstraints = false
        return btn
    }

    private func applyPanelTheme() {
        let resolvedTraits = traitCollection
        let fill = Self.panelFill.resolvedColor(with: resolvedTraits)
        panelSurface.backgroundColor = fill
        panelSurface.layer.backgroundColor = fill.cgColor
        panelSurface.layer.borderColor = Self.panelBorder.resolvedColor(with: resolvedTraits).cgColor
        if var cfg = closeButton.configuration {
            cfg.baseBackgroundColor = Self.actionButtonFill.resolvedColor(with: resolvedTraits)
            cfg.baseForegroundColor = UIColor.label.resolvedColor(with: resolvedTraits)
            closeButton.configuration = cfg
        }
    }

    public override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            applyPanelTheme()
        }
    }

    private func setupViews() {
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear

        panelSurface.translatesAutoresizingMaskIntoConstraints = false
        panelSurface.layer.cornerCurve = .continuous
        panelSurface.layer.cornerRadius = 14
        panelSurface.layer.borderWidth = 0.5

        addSubview(panelSurface)
        NSLayoutConstraint.activate([
            panelSurface.topAnchor.constraint(equalTo: topAnchor, constant: 2),
            panelSurface.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            panelSurface.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            panelSurface.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -2),
        ])

        statusDot.translatesAutoresizingMaskIntoConstraints = false
        statusDot.backgroundColor = Self.doubaoAccent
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

        scriptTile.addTarget(self, action: #selector(onScript), for: .touchUpInside)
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
        for tile in [scriptTile, fuzzyTile, clipboardTile, appSettingsTile] {
            row2.addArrangedSubview(tile)
        }

        gridStack.translatesAutoresizingMaskIntoConstraints = false
        gridStack.axis = .vertical
        gridStack.distribution = .fillEqually
        gridStack.spacing = 6
        gridStack.addArrangedSubview(row1)
        gridStack.addArrangedSubview(row2)

        panelSurface.addSubview(headerStack)
        panelSurface.addSubview(headerDivider)
        panelSurface.addSubview(gridStack)

        NSLayoutConstraint.activate([
            statusDot.widthAnchor.constraint(equalToConstant: 7),
            statusDot.heightAnchor.constraint(equalToConstant: 7),
            badgePill.heightAnchor.constraint(equalToConstant: 19),
            closeButton.heightAnchor.constraint(equalToConstant: 26),

            headerStack.topAnchor.constraint(equalTo: panelSurface.topAnchor, constant: 7),
            headerStack.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor, constant: 12),
            headerStack.trailingAnchor.constraint(equalTo: panelSurface.trailingAnchor, constant: -12),
            headerStack.heightAnchor.constraint(equalToConstant: 26),

            headerDivider.topAnchor.constraint(equalTo: headerStack.bottomAnchor, constant: 5),
            headerDivider.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor, constant: 12),
            headerDivider.trailingAnchor.constraint(equalTo: panelSurface.trailingAnchor, constant: -12),
            headerDivider.heightAnchor.constraint(equalToConstant: 0.35),

            gridStack.topAnchor.constraint(equalTo: headerDivider.bottomAnchor, constant: 7),
            gridStack.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor, constant: 10),
            gridStack.trailingAnchor.constraint(equalTo: panelSurface.trailingAnchor, constant: -10),
            gridStack.bottomAnchor.constraint(equalTo: panelSurface.bottomAnchor, constant: -7),
        ])
    }

    public func updateState(
        settings: GestureSettings,
        imeConfig: ImeV2Config,
        isChinese: Bool,
        badge: String
    ) {
        _ = isChinese
        badgePill.text = "  \(badge)  "
        let isSynced = badge.contains("局域网") || badge.contains("中继")
        statusDot.backgroundColor = isSynced ? .systemGreen : Self.doubaoAccent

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
        scriptTile.configure(
            active: imeConfig.chinese_script == .traditional,
            title: "简繁输出",
            subtitle: imeConfig.chinese_script.label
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
    @objc private func onScript() { delegate?.quickMenuDidTapToggleChineseScript() }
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
        layer.cornerRadius = 11
        layer.shadowColor = UIColor.black.cgColor
        layer.shadowRadius = 0
        layer.shadowOffset = CGSize(width: 0, height: 1)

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
            ? UIColor(red: 0.275, green: 0.286, blue: 0.310, alpha: 1.0)
            : UIColor.white
    }
    private static let idleBadgeFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor.white.withAlphaComponent(0.12)
            : UIColor(red: 0.933, green: 0.945, blue: 0.965, alpha: 1.0)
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
        let activeTileFill = dark
            ? UIColor(red: 0.220, green: 0.275, blue: 0.365, alpha: 1.0)
            : UIColor(red: 0.918, green: 0.949, blue: 1.0, alpha: 1.0)

        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer.shadowOpacity = dark ? 0.35 : 0.12
        if isActive {
            backgroundColor = activeTileFill
            layer.backgroundColor = activeTileFill.cgColor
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
