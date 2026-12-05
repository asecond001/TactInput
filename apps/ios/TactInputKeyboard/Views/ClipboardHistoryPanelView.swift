import UIKit

@MainActor public protocol ClipboardHistoryPanelDelegate: AnyObject {
    func historyPanelDidSelectEntry(_ entry: ClipboardHistoryItem)
    func historyPanelDidTapRefresh()
    func historyPanelDidTapPushClipboard()
    func historyPanelDidTapClose()
}

/// Pure UIKit Doubao-aligned matte clipboard history panel rendered inside the Keyboard Extension.
public final class ClipboardHistoryPanelView: UIView, UITableViewDataSource, UITableViewDelegate {
    public weak var delegate: ClipboardHistoryPanelDelegate?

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
    private static let buttonFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.235, green: 0.247, blue: 0.275, alpha: 1.0)
            : UIColor.white
    }

    private var entries: [ClipboardHistoryItem] = []
    private let panelSurface = UIView()
    private let headerStack = UIStackView()
    private let titleLabel = UILabel()
    private let badgePill = UILabel()
    private let pushButton: UIButton
    private let refreshButton: UIButton
    private let closeButton: UIButton
    private let headerDivider = UIView()
    private let tableView = UITableView(frame: .zero, style: .plain)
    private let emptyLabel = UILabel()

    private static let cellID = "TactClipboardCell"

    public var hasLiquidGlassContainerForTesting: Bool {
        false
    }

    public override init(frame: CGRect) {
        self.pushButton = Self.makeMatteButton(title: "推送", systemImage: "arrow.up.circle")
        self.refreshButton = Self.makeMatteButton(title: nil, systemImage: "arrow.clockwise")
        self.closeButton = Self.makeMatteButton(title: "返回", systemImage: "chevron.down")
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

    private static func makeMatteButton(title: String?, systemImage: String) -> UIButton {
        var cfg = UIButton.Configuration.filled()
        cfg.title = title
        let symCfg = UIImage.SymbolConfiguration(pointSize: 11.5, weight: .semibold)
        cfg.image = UIImage(systemName: systemImage, withConfiguration: symCfg)
        cfg.imagePadding = title == nil ? 0 : 3
        cfg.cornerStyle = .capsule
        cfg.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 8, bottom: 4, trailing: 8)
        cfg.baseBackgroundColor = buttonFill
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
        let resolvedBtnFill = Self.buttonFill.resolvedColor(with: resolvedTraits)
        let resolvedLabel = UIColor.label.resolvedColor(with: resolvedTraits)
        for btn in [pushButton, refreshButton, closeButton] {
            if var cfg = btn.configuration {
                cfg.baseBackgroundColor = resolvedBtnFill
                cfg.baseForegroundColor = resolvedLabel
                btn.configuration = cfg
            }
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

        titleLabel.font = .systemFont(ofSize: 13.5, weight: .semibold)
        titleLabel.textColor = .label
        titleLabel.text = "剪贴板"
        titleLabel.setContentCompressionResistancePriority(.required, for: .horizontal)

        badgePill.translatesAutoresizingMaskIntoConstraints = false
        badgePill.font = .systemFont(ofSize: 10.5, weight: .medium)
        badgePill.textColor = .secondaryLabel
        badgePill.lineBreakMode = .byTruncatingTail
        badgePill.adjustsFontSizeToFitWidth = true
        badgePill.minimumScaleFactor = 0.78
        badgePill.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        badgePill.layer.cornerCurve = .continuous
        badgePill.layer.cornerRadius = 9.5
        badgePill.layer.masksToBounds = true
        badgePill.backgroundColor = UIColor.secondarySystemFill
        badgePill.text = "  离线模式  "

        for btn in [pushButton, refreshButton, closeButton] {
            btn.setContentCompressionResistancePriority(.required, for: .horizontal)
        }
        refreshButton.accessibilityLabel = "刷新剪贴板历史"

        pushButton.addTarget(self, action: #selector(onPush), for: .touchUpInside)
        refreshButton.addTarget(self, action: #selector(onRefresh), for: .touchUpInside)
        closeButton.addTarget(self, action: #selector(onClose), for: .touchUpInside)

        headerStack.translatesAutoresizingMaskIntoConstraints = false
        headerStack.axis = .horizontal
        headerStack.alignment = .center
        headerStack.spacing = 6
        headerStack.addArrangedSubview(titleLabel)
        headerStack.addArrangedSubview(badgePill)
        headerStack.addArrangedSubview(UIView())
        headerStack.addArrangedSubview(pushButton)
        headerStack.addArrangedSubview(refreshButton)
        headerStack.addArrangedSubview(closeButton)

        headerDivider.translatesAutoresizingMaskIntoConstraints = false
        headerDivider.backgroundColor = UIColor.separator.withAlphaComponent(0.24)

        tableView.translatesAutoresizingMaskIntoConstraints = false
        tableView.backgroundColor = .clear
        tableView.separatorStyle = .none
        tableView.delaysContentTouches = false
        tableView.contentInset = UIEdgeInsets(top: 6, left: 0, bottom: 6, right: 0)
        tableView.dataSource = self
        tableView.delegate = self
        tableView.register(ClipboardEntryCell.self, forCellReuseIdentifier: Self.cellID)
        tableView.rowHeight = 56

        emptyLabel.translatesAutoresizingMaskIntoConstraints = false
        emptyLabel.font = .systemFont(ofSize: 13, weight: .regular)
        emptyLabel.textColor = .secondaryLabel
        emptyLabel.textAlignment = .center
        emptyLabel.numberOfLines = 0
        emptyLabel.text = "暂无已解密记录\n请在 TactInput 主 App 中开启同步服务"

        panelSurface.addSubview(headerStack)
        panelSurface.addSubview(headerDivider)
        panelSurface.addSubview(tableView)
        panelSurface.addSubview(emptyLabel)

        NSLayoutConstraint.activate([
            badgePill.heightAnchor.constraint(equalToConstant: 19),
            pushButton.heightAnchor.constraint(equalToConstant: 26),
            refreshButton.heightAnchor.constraint(equalToConstant: 26),
            closeButton.heightAnchor.constraint(equalToConstant: 26),

            headerStack.topAnchor.constraint(equalTo: panelSurface.topAnchor, constant: 10),
            headerStack.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor, constant: 12),
            headerStack.trailingAnchor.constraint(equalTo: panelSurface.trailingAnchor, constant: -12),
            headerStack.heightAnchor.constraint(equalToConstant: 28),

            headerDivider.topAnchor.constraint(equalTo: headerStack.bottomAnchor, constant: 7),
            headerDivider.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor, constant: 12),
            headerDivider.trailingAnchor.constraint(equalTo: panelSurface.trailingAnchor, constant: -12),
            headerDivider.heightAnchor.constraint(equalToConstant: 0.35),

            tableView.topAnchor.constraint(equalTo: headerDivider.bottomAnchor),
            tableView.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor),
            tableView.trailingAnchor.constraint(equalTo: panelSurface.trailingAnchor),
            tableView.bottomAnchor.constraint(equalTo: panelSurface.bottomAnchor),

            emptyLabel.centerXAnchor.constraint(equalTo: tableView.centerXAnchor),
            emptyLabel.centerYAnchor.constraint(equalTo: tableView.centerYAnchor),
            emptyLabel.leadingAnchor.constraint(equalTo: tableView.leadingAnchor, constant: 24),
            emptyLabel.trailingAnchor.constraint(equalTo: tableView.trailingAnchor, constant: -24),
        ])
    }

    public func updateEntries(_ items: [ClipboardHistoryItem], badge: String) {
        entries = items
        badgePill.text = "  \(badge)  "
        emptyLabel.isHidden = !items.isEmpty
        tableView.reloadData()
    }

    public func tableView(_ tableView: UITableView, numberOfRowsInSection section: Int) -> Int {
        entries.count
    }

    public func tableView(_ tableView: UITableView, cellForRowAt indexPath: IndexPath) -> UITableViewCell {
        guard let cell = tableView.dequeueReusableCell(withIdentifier: Self.cellID, for: indexPath) as? ClipboardEntryCell else {
            return UITableViewCell()
        }
        cell.configure(item: entries[indexPath.row], index: indexPath.row + 1)
        return cell
    }

    public func tableView(_ tableView: UITableView, didSelectRowAt indexPath: IndexPath) {
        tableView.deselectRow(at: indexPath, animated: true)
        delegate?.historyPanelDidSelectEntry(entries[indexPath.row])
    }

    @objc private func onPush() { delegate?.historyPanelDidTapPushClipboard() }
    @objc private func onRefresh() { delegate?.historyPanelDidTapRefresh() }
    @objc private func onClose() { delegate?.historyPanelDidTapClose() }
}

private final class ClipboardEntryCell: UITableViewCell {
    private static let timeFormatter: DateFormatter = {
        let fmt = DateFormatter()
        fmt.dateFormat = "HH:mm:ss"
        return fmt
    }()

    private static let doubaoAccent = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.302, green: 0.545, blue: 1.0, alpha: 1.0)
            : UIColor(red: 0.141, green: 0.408, blue: 0.949, alpha: 1.0)
    }

    private let cardView = UIView()
    private let indexLabel = UILabel()
    private let previewLabel = UILabel()
    private let metaLabel = UILabel()

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        selectionStyle = .none
        backgroundColor = .clear
        contentView.backgroundColor = .clear

        cardView.translatesAutoresizingMaskIntoConstraints = false
        cardView.layer.cornerCurve = .continuous
        cardView.layer.cornerRadius = 10
        cardView.layer.shadowColor = UIColor.black.cgColor
        cardView.layer.shadowRadius = 0
        cardView.layer.shadowOffset = CGSize(width: 0, height: 1)

        indexLabel.translatesAutoresizingMaskIntoConstraints = false
        indexLabel.font = .systemFont(ofSize: 11, weight: .semibold)
        indexLabel.textAlignment = .center
        indexLabel.textColor = Self.doubaoAccent
        indexLabel.layer.cornerCurve = .continuous
        indexLabel.layer.cornerRadius = 9
        indexLabel.layer.masksToBounds = true
        indexLabel.backgroundColor = Self.doubaoAccent.withAlphaComponent(0.14)

        previewLabel.translatesAutoresizingMaskIntoConstraints = false
        previewLabel.font = .systemFont(ofSize: 13.5, weight: .medium)
        previewLabel.textColor = .label
        previewLabel.lineBreakMode = .byTruncatingTail

        metaLabel.translatesAutoresizingMaskIntoConstraints = false
        metaLabel.font = .systemFont(ofSize: 11, weight: .regular)
        metaLabel.textColor = .secondaryLabel

        cardView.addSubview(indexLabel)
        cardView.addSubview(previewLabel)
        cardView.addSubview(metaLabel)
        contentView.addSubview(cardView)

        NSLayoutConstraint.activate([
            cardView.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 3),
            cardView.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -3),
            cardView.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 10),
            cardView.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -10),

            indexLabel.leadingAnchor.constraint(equalTo: cardView.leadingAnchor, constant: 10),
            indexLabel.centerYAnchor.constraint(equalTo: cardView.centerYAnchor),
            indexLabel.widthAnchor.constraint(equalToConstant: 20),
            indexLabel.heightAnchor.constraint(equalToConstant: 20),

            previewLabel.topAnchor.constraint(equalTo: cardView.topAnchor, constant: 7),
            previewLabel.leadingAnchor.constraint(equalTo: indexLabel.trailingAnchor, constant: 9),
            previewLabel.trailingAnchor.constraint(equalTo: cardView.trailingAnchor, constant: -10),

            metaLabel.topAnchor.constraint(equalTo: previewLabel.bottomAnchor, constant: 2),
            metaLabel.leadingAnchor.constraint(equalTo: indexLabel.trailingAnchor, constant: 9),
            metaLabel.trailingAnchor.constraint(equalTo: cardView.trailingAnchor, constant: -10),
        ])

        applyCardAppearance()
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _) in
            self.applyCardAppearance()
        }
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private static let cardFill = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.275, green: 0.286, blue: 0.310, alpha: 1.0)
            : UIColor.white
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window != nil {
            applyCardAppearance()
        }
    }

    private func applyCardAppearance() {
        let resolvedTraits = traitCollection
        let dark = resolvedTraits.userInterfaceStyle == .dark
        let fill = Self.cardFill.resolvedColor(with: resolvedTraits)
        cardView.backgroundColor = fill
        cardView.layer.backgroundColor = fill.cgColor
        cardView.layer.shadowOpacity = dark ? 0.35 : 0.12
    }

    override func setHighlighted(_ highlighted: Bool, animated: Bool) {
        super.setHighlighted(highlighted, animated: animated)
        cardView.alpha = highlighted ? 0.72 : 1.0
    }

    func configure(item: ClipboardHistoryItem, index: Int) {
        indexLabel.text = "\(index)"
        previewLabel.text = item.singleLinePreview
        let date = Date(timeIntervalSince1970: TimeInterval(item.createdAtMs) / 1000.0)
        metaLabel.text = "\(item.sourceLabel)  ·  \(Self.timeFormatter.string(from: date))"
    }
}
