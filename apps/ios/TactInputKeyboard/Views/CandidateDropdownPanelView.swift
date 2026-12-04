import UIKit

@MainActor public protocol CandidateDropdownPanelDelegate: AnyObject {
    func candidateDropdownDidSelectCandidate(at globalIndex: Int)
    func candidateDropdownDidLongPressCandidate(at globalIndex: Int)
    func candidateDropdownDidTapBackspace()
    func candidateDropdownDidTapCollapse()
}

/// Pure UIKit scrollable grid of borderless candidates shown when expanding the dropdown chevron.
/// Built lazily on first tap so keyboard cold start and `< 35 MB` Jetsam budgets remain untouched.
public final class CandidateDropdownPanelView: UIView {
    public weak var delegate: CandidateDropdownPanelDelegate?

    private static let cellReuseID = "BorderlessCandidateCell"

    private var candidates: [String] = []
    private let collectionView: UICollectionView
    private let footerSeparator = UIView()
    private let footerView = UIView()
    private let backspaceButton: UIButton
    private let countLabel = UILabel()
    private let collapseButton: UIButton

    public override init(frame: CGRect) {
        let layout = UICollectionViewFlowLayout()
        layout.scrollDirection = .vertical
        layout.minimumInteritemSpacing = 4
        layout.minimumLineSpacing = 4
        layout.sectionInset = UIEdgeInsets(top: 6, left: 6, bottom: 6, right: 6)

        self.collectionView = UICollectionView(frame: .zero, collectionViewLayout: layout)
        self.backspaceButton = Self.makeFooterButton(title: "删除", tint: .label)
        self.collapseButton = Self.makeFooterButton(title: "收起", tint: .systemBlue)

        super.init(frame: frame)
        setupViews()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    private static func makeFooterButton(title: String, tint: UIColor) -> UIButton {
        var cfg = UIButton.Configuration.plain()
        cfg.title = title
        cfg.baseForegroundColor = tint
        cfg.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 12, bottom: 4, trailing: 12)
        cfg.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { incoming in
            var out = incoming
            out.font = UIFont.systemFont(ofSize: 13, weight: .medium)
            return out
        }
        let btn = UIButton(configuration: cfg)
        btn.translatesAutoresizingMaskIntoConstraints = false
        return btn
    }

    private func setupViews() {
        translatesAutoresizingMaskIntoConstraints = false
        isOpaque = false
        backgroundColor = .clear

        collectionView.translatesAutoresizingMaskIntoConstraints = false
        collectionView.isOpaque = false
        collectionView.backgroundColor = .clear
        collectionView.delaysContentTouches = false
        collectionView.showsVerticalScrollIndicator = true
        collectionView.alwaysBounceVertical = true
        collectionView.dataSource = self
        collectionView.delegate = self
        collectionView.register(BorderlessCandidateCell.self, forCellWithReuseIdentifier: Self.cellReuseID)

        let longPress = UILongPressGestureRecognizer(target: self, action: #selector(handleLongPress(_:)))
        longPress.minimumPressDuration = 0.45
        collectionView.addGestureRecognizer(longPress)

        footerSeparator.translatesAutoresizingMaskIntoConstraints = false
        footerSeparator.backgroundColor = UIColor.separator.withAlphaComponent(0.35)

        footerView.translatesAutoresizingMaskIntoConstraints = false
        footerView.backgroundColor = .clear

        countLabel.translatesAutoresizingMaskIntoConstraints = false
        countLabel.font = .systemFont(ofSize: 12, weight: .regular)
        countLabel.textColor = .secondaryLabel
        countLabel.textAlignment = .center

        backspaceButton.addTarget(self, action: #selector(onBackspace), for: .touchUpInside)
        collapseButton.addTarget(self, action: #selector(onCollapse), for: .touchUpInside)

        footerView.addSubview(backspaceButton)
        footerView.addSubview(countLabel)
        footerView.addSubview(collapseButton)

        addSubview(collectionView)
        addSubview(footerSeparator)
        addSubview(footerView)

        NSLayoutConstraint.activate([
            collectionView.topAnchor.constraint(equalTo: topAnchor),
            collectionView.leadingAnchor.constraint(equalTo: leadingAnchor),
            collectionView.trailingAnchor.constraint(equalTo: trailingAnchor),
            collectionView.bottomAnchor.constraint(equalTo: footerSeparator.topAnchor),

            footerSeparator.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            footerSeparator.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            footerSeparator.heightAnchor.constraint(equalToConstant: 0.5),
            footerSeparator.bottomAnchor.constraint(equalTo: footerView.topAnchor),

            footerView.leadingAnchor.constraint(equalTo: leadingAnchor),
            footerView.trailingAnchor.constraint(equalTo: trailingAnchor),
            footerView.bottomAnchor.constraint(equalTo: bottomAnchor),
            footerView.heightAnchor.constraint(equalToConstant: 36),

            backspaceButton.leadingAnchor.constraint(equalTo: footerView.leadingAnchor, constant: 6),
            backspaceButton.centerYAnchor.constraint(equalTo: footerView.centerYAnchor),

            countLabel.centerXAnchor.constraint(equalTo: footerView.centerXAnchor),
            countLabel.centerYAnchor.constraint(equalTo: footerView.centerYAnchor),

            collapseButton.trailingAnchor.constraint(equalTo: footerView.trailingAnchor, constant: -6),
            collapseButton.centerYAnchor.constraint(equalTo: footerView.centerYAnchor),
        ])
    }

    public func updateCandidates(_ items: [String]) {
        guard items != candidates else { return }
        candidates = items
        countLabel.text = items.isEmpty ? "暂无候选" : "共 \(items.count) 项候选"
        UIView.performWithoutAnimation {
            collectionView.reloadData()
            if !items.isEmpty {
                collectionView.setContentOffset(.zero, animated: false)
            }
        }
    }

    @objc private func onBackspace() {
        delegate?.candidateDropdownDidTapBackspace()
    }

    @objc private func onCollapse() {
        delegate?.candidateDropdownDidTapCollapse()
    }

    @objc private func handleLongPress(_ recognizer: UILongPressGestureRecognizer) {
        guard recognizer.state == .began else { return }
        let pt = recognizer.location(in: collectionView)
        guard let indexPath = collectionView.indexPathForItem(at: pt) else { return }
        delegate?.candidateDropdownDidLongPressCandidate(at: indexPath.item)
    }
}

extension CandidateDropdownPanelView: UICollectionViewDataSource, UICollectionViewDelegateFlowLayout {
    public func collectionView(_ collectionView: UICollectionView, numberOfItemsInSection section: Int) -> Int {
        candidates.count
    }

    public func collectionView(_ collectionView: UICollectionView, cellForItemAt indexPath: IndexPath) -> UICollectionViewCell {
        guard let cell = collectionView.dequeueReusableCell(withReuseIdentifier: Self.cellReuseID, for: indexPath) as? BorderlessCandidateCell else {
            return UICollectionViewCell()
        }
        cell.configure(text: candidates[indexPath.item], isFirst: indexPath.item == 0)
        return cell
    }

    public func collectionView(_ collectionView: UICollectionView, didSelectItemAt indexPath: IndexPath) {
        delegate?.candidateDropdownDidSelectCandidate(at: indexPath.item)
    }

    public func collectionView(
        _ collectionView: UICollectionView,
        layout collectionViewLayout: UICollectionViewLayout,
        sizeForItemAt indexPath: IndexPath
    ) -> CGSize {
        let text = candidates[indexPath.item] as NSString
        let font = UIFont.systemFont(ofSize: 17, weight: indexPath.item == 0 ? .semibold : .regular)
        let textWidth = ceil(text.size(withAttributes: [.font: font]).width)
        let maxW = max(80, collectionView.bounds.width - 16)
        let w = min(maxW, max(56, textWidth + 24))
        return CGSize(width: w, height: 38)
    }
}

private final class BorderlessCandidateCell: UICollectionViewCell {
    private let label = UILabel()

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        contentView.backgroundColor = .clear
        layer.borderWidth = 0
        contentView.layer.borderWidth = 0
        layer.cornerCurve = .continuous
        layer.cornerRadius = 8

        label.translatesAutoresizingMaskIntoConstraints = false
        label.textAlignment = .center
        label.numberOfLines = 1
        label.lineBreakMode = .byTruncatingTail
        label.allowsDefaultTighteningForTruncation = true
        contentView.addSubview(label)
        NSLayoutConstraint.activate([
            label.topAnchor.constraint(equalTo: contentView.topAnchor),
            label.bottomAnchor.constraint(equalTo: contentView.bottomAnchor),
            label.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 6),
            label.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -6),
        ])
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var isHighlighted: Bool {
        didSet {
            backgroundColor = isHighlighted ? UIColor.systemBlue.withAlphaComponent(0.14) : .clear
        }
    }

    func configure(text: String, isFirst: Bool) {
        label.text = text
        label.font = .systemFont(ofSize: 17, weight: isFirst ? .semibold : .regular)
        label.textColor = isFirst ? .systemBlue : .label
    }
}
