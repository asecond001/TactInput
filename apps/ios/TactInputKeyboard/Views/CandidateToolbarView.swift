import UIKit

@MainActor public protocol CandidateToolbarDelegate: AnyObject {
    func toolbarDidTapPullClipboard()
    func toolbarDidTapPushClipboard()
    func toolbarDidTapToggleHistory()
    func toolbarDidTapToggleLanguage()
    func toolbarDidSelectCandidate(at index: Int)
    func toolbarDidTapPrevPage()
    func toolbarDidTapNextPage()
}

/// Top 42pt Liquid Glass toolbar / composing candidate bar.
public final class CandidateToolbarView: UIView {
    public weak var delegate: CandidateToolbarDelegate?

    private let idleStack = UIStackView()
    private let statusPill = UILabel()
    private let pullButton: UIButton
    private let pushButton: UIButton
    private let historyButton: UIButton
    private let langButton: UIButton

    private let composingContainer = UIView()
    private let preeditPill = UILabel()
    private let candidatesScroll = UIScrollView()
    private let candidatesStack = UIStackView()
    private let prevPageButton: UIButton
    private let nextPageButton: UIButton
    private var candidateButtons: [UIButton] = []

    private let toastLabel = UILabel()
    private var toastResetWorkItem: DispatchWorkItem?
    private var currentIsChinese = true

    public override init(frame: CGRect) {
        self.pullButton = TactGlassUIKitFactory.makeGlassButton(title: "拉取", systemImage: "arrow.down.circle", pointSize: 12)
        self.pushButton = TactGlassUIKitFactory.makeGlassButton(title: "推送", systemImage: "arrow.up.circle", pointSize: 12)
        self.historyButton = TactGlassUIKitFactory.makeGlassButton(title: "剪贴板", systemImage: "doc.on.clipboard", pointSize: 12)
        self.langButton = TactGlassUIKitFactory.makeGlassButton(title: "中", prominent: true, tint: UIColor.systemBlue.withAlphaComponent(0.82), pointSize: 13)
        self.prevPageButton = TactGlassUIKitFactory.makeGlassButton(title: nil, systemImage: "chevron.left", pointSize: 12)
        self.nextPageButton = TactGlassUIKitFactory.makeGlassButton(title: nil, systemImage: "chevron.right", pointSize: 12)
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

        // Idle mode toolbar
        idleStack.translatesAutoresizingMaskIntoConstraints = false
        idleStack.axis = .horizontal
        idleStack.alignment = .center
        idleStack.spacing = 6

        statusPill.translatesAutoresizingMaskIntoConstraints = false
        statusPill.font = .systemFont(ofSize: 11, weight: .semibold)
        statusPill.textColor = .secondaryLabel
        statusPill.text = "离线模式"
        statusPill.lineBreakMode = .byTruncatingTail
        statusPill.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        pullButton.addTarget(self, action: #selector(onPull), for: .touchUpInside)
        pushButton.addTarget(self, action: #selector(onPush), for: .touchUpInside)
        historyButton.addTarget(self, action: #selector(onHistory), for: .touchUpInside)
        langButton.addTarget(self, action: #selector(onToggleLang), for: .touchUpInside)

        let spacer = UIView()
        spacer.translatesAutoresizingMaskIntoConstraints = false
        spacer.setContentHuggingPriority(.defaultLow, for: .horizontal)

        idleStack.addArrangedSubview(statusPill)
        idleStack.addArrangedSubview(spacer)
        idleStack.addArrangedSubview(pullButton)
        idleStack.addArrangedSubview(pushButton)
        idleStack.addArrangedSubview(historyButton)
        idleStack.addArrangedSubview(langButton)

        addSubview(idleStack)
        NSLayoutConstraint.activate([
            idleStack.topAnchor.constraint(equalTo: topAnchor),
            idleStack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 4),
            idleStack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            idleStack.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        // Composing mode bar
        composingContainer.translatesAutoresizingMaskIntoConstraints = false
        composingContainer.isHidden = true

        preeditPill.translatesAutoresizingMaskIntoConstraints = false
        preeditPill.font = .monospacedSystemFont(ofSize: 12, weight: .semibold)
        preeditPill.textColor = .systemBlue
        preeditPill.backgroundColor = UIColor.systemBlue.withAlphaComponent(0.12)
        preeditPill.layer.cornerRadius = 10
        preeditPill.layer.masksToBounds = true
        preeditPill.textAlignment = .center

        candidatesScroll.translatesAutoresizingMaskIntoConstraints = false
        candidatesScroll.showsHorizontalScrollIndicator = false

        candidatesStack.translatesAutoresizingMaskIntoConstraints = false
        candidatesStack.axis = .horizontal
        candidatesStack.alignment = .center
        candidatesStack.spacing = 6

        candidatesScroll.addSubview(candidatesStack)
        NSLayoutConstraint.activate([
            candidatesStack.topAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.topAnchor),
            candidatesStack.bottomAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.bottomAnchor),
            candidatesStack.leadingAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.leadingAnchor),
            candidatesStack.trailingAnchor.constraint(equalTo: candidatesScroll.contentLayoutGuide.trailingAnchor),
            candidatesStack.heightAnchor.constraint(equalTo: candidatesScroll.frameLayoutGuide.heightAnchor),
        ])

        // Pre-allocate 9 reusable candidate pills (zero runtime allocation churn)
        for idx in 0..<9 {
            let btn = TactGlassUIKitFactory.makeGlassButton(title: "", pointSize: 15)
            btn.tag = idx
            btn.isHidden = true
            btn.addTarget(self, action: #selector(onCandidateTap(_:)), for: .touchUpInside)
            candidateButtons.append(btn)
            candidatesStack.addArrangedSubview(btn)
        }

        prevPageButton.addTarget(self, action: #selector(onPrevPage), for: .touchUpInside)
        nextPageButton.addTarget(self, action: #selector(onNextPage), for: .touchUpInside)

        composingContainer.addSubview(preeditPill)
        composingContainer.addSubview(candidatesScroll)
        composingContainer.addSubview(prevPageButton)
        composingContainer.addSubview(nextPageButton)

        NSLayoutConstraint.activate([
            preeditPill.leadingAnchor.constraint(equalTo: composingContainer.leadingAnchor, constant: 4),
            preeditPill.centerYAnchor.constraint(equalTo: composingContainer.centerYAnchor),
            preeditPill.heightAnchor.constraint(equalToConstant: 26),
            preeditPill.widthAnchor.constraint(greaterThanOrEqualToConstant: 44),

            candidatesScroll.leadingAnchor.constraint(equalTo: preeditPill.trailingAnchor, constant: 6),
            candidatesScroll.topAnchor.constraint(equalTo: composingContainer.topAnchor),
            candidatesScroll.bottomAnchor.constraint(equalTo: composingContainer.bottomAnchor),
            candidatesScroll.trailingAnchor.constraint(equalTo: prevPageButton.leadingAnchor, constant: -4),

            prevPageButton.centerYAnchor.constraint(equalTo: composingContainer.centerYAnchor),
            prevPageButton.trailingAnchor.constraint(equalTo: nextPageButton.leadingAnchor, constant: -4),
            prevPageButton.widthAnchor.constraint(equalToConstant: 30),

            nextPageButton.centerYAnchor.constraint(equalTo: composingContainer.centerYAnchor),
            nextPageButton.trailingAnchor.constraint(equalTo: composingContainer.trailingAnchor, constant: -4),
            nextPageButton.widthAnchor.constraint(equalToConstant: 30),
        ])

        addSubview(composingContainer)
        NSLayoutConstraint.activate([
            composingContainer.topAnchor.constraint(equalTo: topAnchor),
            composingContainer.leadingAnchor.constraint(equalTo: leadingAnchor),
            composingContainer.trailingAnchor.constraint(equalTo: trailingAnchor),
            composingContainer.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        // Transient toast banner
        toastLabel.translatesAutoresizingMaskIntoConstraints = false
        toastLabel.font = .systemFont(ofSize: 12, weight: .semibold)
        toastLabel.textColor = .white
        toastLabel.backgroundColor = UIColor.label.withAlphaComponent(0.84)
        toastLabel.textAlignment = .center
        toastLabel.layer.cornerRadius = 14
        toastLabel.layer.masksToBounds = true
        toastLabel.isHidden = true
        addSubview(toastLabel)
        NSLayoutConstraint.activate([
            toastLabel.centerXAnchor.constraint(equalTo: centerXAnchor),
            toastLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            toastLabel.heightAnchor.constraint(equalToConstant: 28),
            toastLabel.widthAnchor.constraint(greaterThanOrEqualToConstant: 140),
        ])
    }

    public func updateContext(_ context: TactImeContext) {
        if currentIsChinese != context.isChinese {
            currentIsChinese = context.isChinese
            var cfg = langButton.configuration
            cfg?.title = context.isChinese ? "中" : "EN"
            langButton.configuration = cfg
        }

        let composing = !context.preedit.isEmpty
        idleStack.isHidden = composing
        composingContainer.isHidden = !composing
        guard composing else { return }

        let displayPreedit = context.segmentedPreedit.isEmpty ? context.preedit : context.segmentedPreedit
        preeditPill.text = " \(displayPreedit) "

        for (idx, btn) in candidateButtons.enumerated() {
            if idx < context.candidates.count {
                var cfg = btn.configuration
                cfg?.title = "\(idx + 1). \(context.candidates[idx])"
                cfg?.baseForegroundColor = idx == 0 ? .systemBlue : .label
                btn.configuration = cfg
                btn.isHidden = false
            } else {
                btn.isHidden = true
            }
        }
        candidatesScroll.setContentOffset(.zero, animated: false)
        prevPageButton.isEnabled = context.hasPrevPage
        nextPageButton.isEnabled = context.hasNextPage
    }

    public func updateStatusBadge(_ badge: String) {
        statusPill.text = badge
    }

    public func updateHistoryActive(_ active: Bool) {
        var cfg = historyButton.configuration
        cfg?.title = active ? "返回" : "剪贴板"
        historyButton.configuration = cfg
    }

    public func showToast(_ message: String) {
        toastResetWorkItem?.cancel()
        toastLabel.text = "  \(message)  "
        toastLabel.isHidden = false
        let item = DispatchWorkItem { [weak self] in
            self?.toastLabel.isHidden = true
        }
        toastResetWorkItem = item
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.6, execute: item)
    }

    @objc private func onPull() { delegate?.toolbarDidTapPullClipboard() }
    @objc private func onPush() { delegate?.toolbarDidTapPushClipboard() }
    @objc private func onHistory() { delegate?.toolbarDidTapToggleHistory() }
    @objc private func onToggleLang() { delegate?.toolbarDidTapToggleLanguage() }
    @objc private func onPrevPage() { delegate?.toolbarDidTapPrevPage() }
    @objc private func onNextPage() { delegate?.toolbarDidTapNextPage() }
    @objc private func onCandidateTap(_ sender: UIButton) {
        delegate?.toolbarDidSelectCandidate(at: sender.tag)
    }
}
