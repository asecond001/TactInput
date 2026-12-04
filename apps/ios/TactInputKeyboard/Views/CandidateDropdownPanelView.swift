import UIKit

@MainActor public protocol CandidateDropdownPanelDelegate: AnyObject {
    func candidateDropdownDidSelectCandidate(at globalIndex: Int)
    func candidateDropdownDidLongPressCandidate(at globalIndex: Int)
    func candidateDropdownDidTapBackspace()
    func candidateDropdownDidTapCollapse()
}

/// Pure UIKit Liquid Glass scrollable grid of borderless candidates shown when expanding the dropdown chevron.
/// Built lazily on first tap so keyboard cold start and `< 35 MB` Jetsam budgets remain untouched.
public final class CandidateDropdownPanelView: UIView {
    public weak var delegate: CandidateDropdownPanelDelegate?

    private static let cellReuseID = "BorderlessCandidateCell"

    private var candidates: [String] = []
    private var lastLayoutWidth: CGFloat = 0
    private let glassSurface: LiquidGlassSurfaceView
    private let collectionView: UICollectionView
    private let footerSeparator = UIView()
    private let footerView = UIView()
    private let backspaceButton: UIButton
    private let countLabel = UILabel()
    private let collapseButton: UIButton

    public var hasLiquidGlassContainerForTesting: Bool {
        glassSurface.superview === self
    }

    public override init(frame: CGRect) {
        self.glassSurface = LiquidGlassSurfaceView(
            style: .regular,
            shape: .fixed(18),
            interactive: false,
            tintColor: nil
        )
        let layout = UICollectionViewFlowLayout()
        layout.scrollDirection = .vertical
        layout.minimumInteritemSpacing = 4
        layout.minimumLineSpacing = 4
        layout.sectionInset = UIEdgeInsets(top: 8, left: 8, bottom: 8, right: 8)

        self.collectionView = UICollectionView(frame: .zero, collectionViewLayout: layout)
        self.backspaceButton = Self.makeFooterButton(title: "删除", systemImage: "delete.left", tint: .label)
        self.collapseButton = Self.makeFooterButton(title: "收起", systemImage: "chevron.up", tint: .systemBlue)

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

    public override func layoutSubviews() {
        super.layoutSubviews()
        let w = bounds.width
        if w > 0, abs(w - lastLayoutWidth) > 0.5 {
            lastLayoutWidth = w
            collectionView.collectionViewLayout.invalidateLayout()
        }
    }

    private static func makeFooterButton(title: String, systemImage: String, tint: UIColor) -> UIButton {
        let btn = TactGlassUIKitFactory.makeGlassButton(
            title: title,
            systemImage: systemImage,
            prominent: false,
            tint: nil,
            pointSize: 12
        )
        if var cfg = btn.configuration {
            cfg.baseForegroundColor = tint
            cfg.contentInsets = NSDirectionalEdgeInsets(top: 4, leading: 10, bottom: 4, trailing: 10)
            cfg.imagePadding = 4
            btn.configuration = cfg
        }
        return btn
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
        footerSeparator.backgroundColor = UIColor.separator.withAlphaComponent(0.24)

        footerView.translatesAutoresizingMaskIntoConstraints = false
        footerView.backgroundColor = .clear

        countLabel.translatesAutoresizingMaskIntoConstraints = false
        countLabel.font = .systemFont(ofSize: 11.5, weight: .medium)
        countLabel.textColor = .secondaryLabel
        countLabel.textAlignment = .center

        backspaceButton.addTarget(self, action: #selector(onBackspace), for: .touchUpInside)
        collapseButton.addTarget(self, action: #selector(onCollapse), for: .touchUpInside)

        footerView.addSubview(backspaceButton)
        footerView.addSubview(countLabel)
        footerView.addSubview(collapseButton)

        content.addSubview(collectionView)
        content.addSubview(footerSeparator)
        content.addSubview(footerView)

        NSLayoutConstraint.activate([
            collectionView.topAnchor.constraint(equalTo: content.topAnchor),
            collectionView.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            collectionView.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            collectionView.bottomAnchor.constraint(equalTo: footerSeparator.topAnchor),

            footerSeparator.leadingAnchor.constraint(equalTo: content.leadingAnchor, constant: 12),
            footerSeparator.trailingAnchor.constraint(equalTo: content.trailingAnchor, constant: -12),
            footerSeparator.heightAnchor.constraint(equalToConstant: 0.35),
            footerSeparator.bottomAnchor.constraint(equalTo: footerView.topAnchor),

            footerView.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            footerView.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            footerView.bottomAnchor.constraint(equalTo: content.bottomAnchor),
            footerView.heightAnchor.constraint(equalToConstant: 40),

            backspaceButton.leadingAnchor.constraint(equalTo: footerView.leadingAnchor, constant: 10),
            backspaceButton.centerYAnchor.constraint(equalTo: footerView.centerYAnchor),
            backspaceButton.heightAnchor.constraint(equalToConstant: 26),

            countLabel.centerXAnchor.constraint(equalTo: footerView.centerXAnchor),
            countLabel.centerYAnchor.constraint(equalTo: footerView.centerYAnchor),

            collapseButton.trailingAnchor.constraint(equalTo: footerView.trailingAnchor, constant: -10),
            collapseButton.centerYAnchor.constraint(equalTo: footerView.centerYAnchor),
            collapseButton.heightAnchor.constraint(equalToConstant: 26),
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
        let font = UIFont.systemFont(ofSize: 17.5, weight: indexPath.item == 0 ? .semibold : .regular)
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
        layer.cornerRadius = 10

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
            backgroundColor = isHighlighted ? UIColor.systemBlue.withAlphaComponent(0.16) : .clear
        }
    }

    override func prepareForReuse() {
        super.prepareForReuse()
        backgroundColor = .clear
    }

    func configure(text: String, isFirst: Bool) {
        label.text = text
        label.font = .systemFont(ofSize: 17.5, weight: isFirst ? .semibold : .regular)
        label.textColor = isFirst ? .systemBlue : .label
    }
}
