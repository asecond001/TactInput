import UIKit

@MainActor public protocol ClipboardHistoryPanelDelegate: AnyObject {
    func historyPanelDidSelectEntry(_ entry: ClipboardHistoryItem)
    func historyPanelDidTapRefresh()
    func historyPanelDidTapPushClipboard()
    func historyPanelDidTapClose()
}

/// Pure UIKit encrypted clipboard history panel rendered inside the Keyboard Extension.
public final class ClipboardHistoryPanelView: UIView, UITableViewDataSource, UITableViewDelegate {
    public weak var delegate: ClipboardHistoryPanelDelegate?

    private var entries: [ClipboardHistoryItem] = []
    private let headerStack = UIStackView()
    private let titleLabel = UILabel()
    private let pushButton: UIButton
    private let refreshButton: UIButton
    private let closeButton: UIButton
    private let tableView = UITableView(frame: .zero, style: .plain)
    private let emptyLabel = UILabel()

    private static let cellID = "TactClipboardCell"

    public override init(frame: CGRect) {
        self.pushButton = TactGlassUIKitFactory.makeGlassButton(title: "推送当前", systemImage: "arrow.up.circle", pointSize: 12)
        self.refreshButton = TactGlassUIKitFactory.makeGlassButton(title: "刷新", systemImage: "arrow.clockwise", pointSize: 12)
        self.closeButton = TactGlassUIKitFactory.makeGlassButton(title: "返回键盘", systemImage: "keyboard", prominent: true, tint: UIColor.systemBlue.withAlphaComponent(0.85), pointSize: 12)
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
        titleLabel.text = "E2EE 剪贴板历史"

        pushButton.addTarget(self, action: #selector(onPush), for: .touchUpInside)
        refreshButton.addTarget(self, action: #selector(onRefresh), for: .touchUpInside)
        closeButton.addTarget(self, action: #selector(onClose), for: .touchUpInside)

        headerStack.translatesAutoresizingMaskIntoConstraints = false
        headerStack.axis = .horizontal
        headerStack.alignment = .center
        headerStack.spacing = 6
        headerStack.addArrangedSubview(titleLabel)
        headerStack.addArrangedSubview(UIView())
        headerStack.addArrangedSubview(pushButton)
        headerStack.addArrangedSubview(refreshButton)
        headerStack.addArrangedSubview(closeButton)

        tableView.translatesAutoresizingMaskIntoConstraints = false
        tableView.backgroundColor = .clear
        tableView.separatorInset = UIEdgeInsets(top: 0, left: 12, bottom: 0, right: 12)
        tableView.dataSource = self
        tableView.delegate = self
        tableView.register(ClipboardEntryCell.self, forCellReuseIdentifier: Self.cellID)
        tableView.rowHeight = 52

        emptyLabel.translatesAutoresizingMaskIntoConstraints = false
        emptyLabel.font = .systemFont(ofSize: 13, weight: .regular)
        emptyLabel.textColor = .secondaryLabel
        emptyLabel.textAlignment = .center
        emptyLabel.numberOfLines = 0
        emptyLabel.text = "暂无已解密记录。\n请在 TactInput 主 App 中配置同步密钥并启动同步服务。"

        addSubview(headerStack)
        addSubview(tableView)
        addSubview(emptyLabel)

        NSLayoutConstraint.activate([
            headerStack.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            headerStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            headerStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            headerStack.heightAnchor.constraint(equalToConstant: 32),

            tableView.topAnchor.constraint(equalTo: headerStack.bottomAnchor, constant: 4),
            tableView.leadingAnchor.constraint(equalTo: leadingAnchor),
            tableView.trailingAnchor.constraint(equalTo: trailingAnchor),
            tableView.bottomAnchor.constraint(equalTo: bottomAnchor),

            emptyLabel.centerXAnchor.constraint(equalTo: tableView.centerXAnchor),
            emptyLabel.centerYAnchor.constraint(equalTo: tableView.centerYAnchor),
            emptyLabel.leadingAnchor.constraint(equalTo: tableView.leadingAnchor, constant: 24),
            emptyLabel.trailingAnchor.constraint(equalTo: tableView.trailingAnchor, constant: -24),
        ])
    }

    public func updateEntries(_ items: [ClipboardHistoryItem], badge: String) {
        entries = items
        titleLabel.text = "剪贴板 · \(badge)"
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
    private let previewLabel = UILabel()
    private let metaLabel = UILabel()

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        backgroundColor = .clear
        contentView.backgroundColor = .clear

        previewLabel.translatesAutoresizingMaskIntoConstraints = false
        previewLabel.font = .systemFont(ofSize: 14, weight: .medium)
        previewLabel.textColor = .label
        previewLabel.lineBreakMode = .byTruncatingTail

        metaLabel.translatesAutoresizingMaskIntoConstraints = false
        metaLabel.font = .systemFont(ofSize: 11, weight: .regular)
        metaLabel.textColor = .secondaryLabel

        contentView.addSubview(previewLabel)
        contentView.addSubview(metaLabel)

        NSLayoutConstraint.activate([
            previewLabel.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 7),
            previewLabel.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 12),
            previewLabel.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -12),

            metaLabel.topAnchor.constraint(equalTo: previewLabel.bottomAnchor, constant: 3),
            metaLabel.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 12),
            metaLabel.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -12),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func configure(item: ClipboardHistoryItem, index: Int) {
        previewLabel.text = "\(index). \(item.singleLinePreview)"
        let date = Date(timeIntervalSince1970: TimeInterval(item.createdAtMs) / 1000.0)
        let fmt = DateFormatter()
        fmt.dateFormat = "HH:mm:ss"
        metaLabel.text = "来源：\(item.sourceLabel)  ·  \(fmt.string(from: date))"
    }
}
