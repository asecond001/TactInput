import AVFoundation
import CoreImage.CIFilterBuiltins
import SwiftUI
import UIKit

struct SyncSettingsView: View {
    private enum CloudRelaySetupMode: String, CaseIterable {
        case cloudflareProvision
        case existingRelay

        var label: String {
            switch self {
            case .cloudflareProvision: return "一键部署 Cloudflare"
            case .existingRelay: return "连接已有中继"
            }
        }
    }

    @EnvironmentObject private var appState: AppState
    @State private var showSecret = false
    @State private var showAdvanced = false
    @State private var showQRSheet = false
    @State private var showQRScanner = false

    @State private var relaySetupMode: CloudRelaySetupMode = .cloudflareProvision
    @State private var cfWorkerName = CloudflareRelayProvisioner.defaultWorkerScriptName
    @State private var cfApiToken = ""
    @State private var cfAccountId = ""
    @State private var quickRelayUrl = ""
    @State private var quickRelayToken = ""

    @State private var authMode: RelayAuthMode = .none
    @State private var authSecret: String = ""
    @State private var lanPeersText: String = ""
    @State private var lanPortText: String = "0"

    private var hasSecret: Bool {
        !(appState.daemonConfig.secret ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var hasRelay: Bool {
        !(appState.daemonConfig.relay ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    private var syncHeadline: String {
        guard hasSecret else {
            return "尚未开启同步：点击「一键开启同步」自动生成密钥与配对二维码"
        }
        let prefix = String((appState.derivedRoomIdPreview ?? "已就绪").prefix(8))
        if hasRelay {
            return "已开启端到端同步（局域网 + 云端中继 · 房间 \(prefix)…）"
        }
        return "已开启局域网自动同步（房间 \(prefix)…，可直接扫码配对）"
    }

    var body: some View {
        NavigationStack {
            List {
                // Card 1: 1-Click Enable + Pairing QR / Scanner / Clipboard
                Section {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack(spacing: 8) {
                            Circle()
                                .fill(hasSecret ? (appState.syncStatus.serviceRunning ? Color.green : Color.blue) : Color.secondary)
                                .frame(width: 9, height: 9)
                            Text(syncHeadline)
                                .font(.subheadline.weight(.medium))
                                .fixedSize(horizontal: false, vertical: true)
                        }

                        Text("同 Wi-Fi 下无需服务器即可自动发现并端到端加密同步；扫码或复制配对链接导入其他设备即可。")
                            .font(.caption)
                            .foregroundStyle(.secondary)

                        Button {
                            appState.oneClickEnableSync()
                            loadLocalFields()
                        } label: {
                            Label(
                                appState.syncStatus.serviceRunning && hasSecret ? "重启同步服务" : "一键开启同步",
                                systemImage: appState.syncStatus.serviceRunning && hasSecret ? "arrow.clockwise.circle.fill" : "bolt.circle.fill"
                            )
                            .frame(maxWidth: .infinity)
                        }
                        .tactGlassButton(prominent: true)

                        LazyVGrid(columns: [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)], spacing: 10) {
                            Button {
                                showQRScanner = true
                            } label: {
                                Label("扫码配对", systemImage: "qrcode.viewfinder")
                                    .frame(maxWidth: .infinity)
                            }
                            .tactGlassButton()

                            Button {
                                importPairingFromClipboard()
                            } label: {
                                Label("剪贴板导入", systemImage: "doc.on.clipboard")
                                    .frame(maxWidth: .infinity)
                            }
                            .tactGlassButton()

                            Button {
                                let uri = appState.currentPairingURI()
                                if !uri.isEmpty {
                                    UIPasteboard.general.string = uri
                                    appState.statusMessage = "已复制配对链接"
                                }
                            } label: {
                                Label("复制配对链接", systemImage: "link")
                                    .frame(maxWidth: .infinity)
                            }
                            .tactGlassButton()
                            .disabled(!hasSecret)

                            Button {
                                showQRSheet = true
                            } label: {
                                Label("显示二维码", systemImage: "qrcode")
                                    .frame(maxWidth: .infinity)
                            }
                            .tactGlassButton()
                            .disabled(!hasSecret)
                        }
                    }
                    .padding(.vertical, 4)
                } header: {
                    Text("一键开启与设备配对")
                }

                // Card 2: Cross-network Cloud Relay (Optional)
                Section {
                    Picker("中继方式", selection: $relaySetupMode) {
                        ForEach(CloudRelaySetupMode.allCases, id: \.self) { mode in
                            Text(mode.label).tag(mode)
                        }
                    }
                    .pickerStyle(.segmented)

                    if relaySetupMode == .cloudflareProvision {
                        HStack {
                            Text("Worker 名称")
                            TextField(CloudflareRelayProvisioner.defaultWorkerScriptName, text: $cfWorkerName)
                                .multilineTextAlignment(.trailing)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        SecureField("粘贴 Cloudflare API 令牌（Account:Read + Workers Scripts:Edit）", text: $cfApiToken)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()

                        HStack {
                            Text("Account ID")
                            TextField("可选（自动识别）", text: $cfAccountId)
                                .multilineTextAlignment(.trailing)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        if appState.isProvisioningRelay || !appState.relayProvisionStepText.isEmpty {
                            HStack(spacing: 8) {
                                if appState.isProvisioningRelay {
                                    ProgressView()
                                        .controlSize(.small)
                                }
                                Text(appState.relayProvisionStepText)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }

                        Button {
                            Task {
                                await appState.provisionCloudflareRelay(
                                    apiToken: cfApiToken,
                                    workerName: cfWorkerName,
                                    accountId: cfAccountId
                                )
                                loadLocalFields()
                            }
                        } label: {
                            Label(
                                appState.isProvisioningRelay ? "正在部署中继..." : "一键部署 Cloudflare 中继",
                                systemImage: "cloud.fill"
                            )
                            .frame(maxWidth: .infinity)
                        }
                        .tactGlassButton(prominent: true)
                        .disabled(appState.isProvisioningRelay || cfApiToken.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    } else {
                        HStack {
                            Text("中继 URL")
                            TextField("wss://tactinput-relay.xxx.workers.dev/ws", text: $quickRelayUrl)
                                .multilineTextAlignment(.trailing)
                                .keyboardType(.URL)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        SecureField("可选：中继 Bearer Token", text: $quickRelayToken)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()

                        Button {
                            appState.connectExistingRelay(rawURL: quickRelayUrl, token: quickRelayToken)
                            loadLocalFields()
                        } label: {
                            Label("保存并连接中继", systemImage: "checkmark.circle.fill")
                                .frame(maxWidth: .infinity)
                        }
                        .tactGlassButton(prominent: true)
                        .disabled(quickRelayUrl.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                } header: {
                    Text("跨网云端中继（可选）")
                } footer: {
                    Text("免费部署个人专用 Zero-Knowledge 中继到您的 Cloudflare 账号，支持跨网络端到端同步。")
                }

                // Card 3: Advanced Network Settings (Collapsed by default)
                Section {
                    DisclosureGroup("高级同步设置", isExpanded: $showAdvanced) {
                        HStack {
                            Text("设备名称")
                            TextField("ios-iphone", text: bindingString(\.device_id))
                                .multilineTextAlignment(.trailing)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        VStack(alignment: .leading, spacing: 8) {
                            HStack {
                                Text("同步密钥")
                                Spacer()
                                Button("重新生成") {
                                    appState.generateAndApplyRandomSecret()
                                }
                                .font(.caption)
                                .buttonStyle(.borderless)
                                Button {
                                    showSecret.toggle()
                                } label: {
                                    Image(systemName: showSecret ? "eye.slash" : "eye")
                                }
                                .buttonStyle(.borderless)
                            }

                            if showSecret {
                                TextField("输入或生成 256 位密钥", text: bindingString(\.secret))
                                    .font(.footnote.monospaced())
                                    .textInputAutocapitalization(.never)
                                    .autocorrectionDisabled()
                            } else {
                                SecureField("输入或生成 256 位密钥", text: bindingString(\.secret))
                                    .textInputAutocapitalization(.never)
                                    .autocorrectionDisabled()
                            }
                        }
                        .padding(.vertical, 4)

                        HStack {
                            Text("房间名称")
                            TextField("home / work", text: bindingString(\.room))
                                .multilineTextAlignment(.trailing)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        if let roomPreview = appState.derivedRoomIdPreview {
                            Text("房间 ID：\(roomPreview)")
                                .font(.caption2.monospaced())
                                .foregroundStyle(.secondary)
                        }

                        Toggle("自动发现局域网设备", isOn: Binding(
                            get: { !(appState.daemonConfig.no_lan_discovery ?? false) },
                            set: { appState.daemonConfig.no_lan_discovery = !$0 }
                        ))

                        HStack {
                            Text("中继 URL")
                            TextField("wss://...", text: bindingString(\.relay))
                                .multilineTextAlignment(.trailing)
                                .keyboardType(.URL)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        Picker("中继认证", selection: $authMode) {
                            ForEach(RelayAuthMode.allCases, id: \.self) { mode in
                                Text(mode.label).tag(mode)
                            }
                        }

                        if authMode != .none {
                            SecureField("认证密钥", text: $authSecret)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        Picker("路由策略", selection: Binding(
                            get: { appState.daemonConfig.routing ?? .lanFirst },
                            set: { appState.daemonConfig.routing = $0 }
                        )) {
                            ForEach(RoutingMode.allCases, id: \.self) { r in
                                Text(r.label).tag(r)
                            }
                        }

                        HStack {
                            Text("局域网端口")
                            TextField("0", text: $lanPortText)
                                .multilineTextAlignment(.trailing)
                                .keyboardType(.numberPad)
                        }

                        HStack {
                            Text("静态节点")
                            TextField("192.168.1.10:41778", text: $lanPeersText)
                                .multilineTextAlignment(.trailing)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                        }

                        Toggle("同时镜像到中继", isOn: Binding(
                            get: { appState.daemonConfig.mirror_to_relay_when_connected ?? false },
                            set: { appState.daemonConfig.mirror_to_relay_when_connected = $0 }
                        ))

                        Stepper(
                            "历史上限：\(appState.daemonConfig.max_history_entries ?? 500) 条",
                            value: Binding(
                                get: { appState.daemonConfig.max_history_entries ?? 500 },
                                set: { appState.daemonConfig.max_history_entries = $0 }
                            ),
                            in: 50...2000,
                            step: 50
                        )

                        Button {
                            saveAllSyncSettings()
                        } label: {
                            Label("保存高级设置", systemImage: "checkmark.circle.fill")
                        }
                    }
                } footer: {
                    Text(appState.statusMessage)
                }
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("同步")
            .navigationBarTitleDisplayMode(.large)
            .onAppear(perform: loadLocalFields)
            .sheet(isPresented: $showQRSheet) {
                PairingQRSheet(pairingURI: appState.currentPairingURI())
            }
            .sheet(isPresented: $showQRScanner) {
                PairingQRScannerSheet { code in
                    if appState.importPairingPayload(code) {
                        loadLocalFields()
                        showQRScanner = false
                    }
                }
            }
        }
    }

    private func loadLocalFields() {
        let view = appState.daemonConfig.relayAuthView
        authMode = view.mode
        authSecret = view.secret
        quickRelayUrl = appState.daemonConfig.relay ?? ""
        quickRelayToken = appState.daemonConfig.relay_token ?? ""
        lanPortText = String(appState.daemonConfig.lan_port ?? 0)
        lanPeersText = (appState.daemonConfig.lan_peers ?? []).joined(separator: ", ")
    }

    private func saveAllSyncSettings() {
        if let port = UInt16(lanPortText.trimmingCharacters(in: .whitespacesAndNewlines)) {
            appState.daemonConfig.lan_port = port
        } else {
            appState.statusMessage = "端口号无效（0~65535）"
            return
        }
        let peers = lanPeersText
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        appState.daemonConfig.lan_peers = peers
        appState.daemonConfig.setRelayAuth(mode: authMode, value: authSecret)
        appState.saveSyncConfiguration(restartIfRunning: true)
    }

    private func importPairingFromClipboard() {
        let raw = (UIPasteboard.general.string ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty else {
            appState.statusMessage = "剪贴板为空"
            return
        }
        if appState.importPairingPayload(raw) {
            loadLocalFields()
        }
    }

    private func bindingString(_ keyPath: WritableKeyPath<DaemonFileConfig, String?>) -> Binding<String> {
        Binding(
            get: { appState.daemonConfig[keyPath: keyPath] ?? "" },
            set: { newVal in
                let trimmed = newVal.trimmingCharacters(in: .whitespacesAndNewlines)
                appState.daemonConfig[keyPath: keyPath] = trimmed.isEmpty ? nil : newVal
            }
        )
    }
}

private struct PairingQRSheet: View {
    @Environment(\.dismiss) private var dismiss
    let pairingURI: String
    private let context = CIContext()
    private let filter = CIFilter.qrCodeGenerator()

    var body: some View {
        NavigationStack {
            VStack(spacing: 18) {
                Text("配对二维码")
                    .font(.title3.weight(.bold))
                if let img = generateQRImage(from: pairingURI) {
                    Image(uiImage: img)
                        .interpolation(.none)
                        .resizable()
                        .scaledToFit()
                        .frame(width: 220, height: 220)
                        .padding(14)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                }
                Text("在 Windows 端点击「粘贴配对码导入」或扫描此二维码即可连接")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                Spacer()
            }
            .padding(22)
            .background(LiquidGlassCanvasBackground())
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("关闭") { dismiss() }
                }
            }
        }
    }

    private func generateQRImage(from string: String) -> UIImage? {
        filter.message = Data(string.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage,
              let cg = context.createCGImage(output, from: output.extent) else {
            return nil
        }
        return UIImage(cgImage: cg)
    }
}

private struct PairingQRScannerSheet: View {
    @Environment(\.dismiss) private var dismiss
    let onScanned: (String) -> Void
    @State private var unavailableReason: String?

    var body: some View {
        NavigationStack {
            ZStack {
                if let reason = unavailableReason {
                    VStack(spacing: 14) {
                        Image(systemName: "camera.metering.unknown")
                            .font(.largeTitle)
                            .foregroundStyle(.secondary)
                        Text(reason)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 24)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(LiquidGlassCanvasBackground())
                } else {
                    QRScannerCameraView(onScanned: onScanned) { reason in
                        unavailableReason = reason
                    }
                    .ignoresSafeArea(edges: .bottom)

                    VStack {
                        Spacer()
                        Text("将取景框对准 PC 或其他设备展示的 TactInput 配对二维码")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 14)
                            .padding(.vertical, 8)
                            .background(.black.opacity(0.6), in: Capsule())
                            .padding(.bottom, 28)
                    }
                }
            }
            .navigationTitle("扫码配对")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("关闭") { dismiss() }
                }
            }
        }
    }
}

private struct QRScannerCameraView: UIViewControllerRepresentable {
    let onScanned: (String) -> Void
    let onUnavailable: (String) -> Void

    func makeUIViewController(context: Context) -> QRScannerCameraController {
        let controller = QRScannerCameraController()
        controller.onScanned = onScanned
        controller.onUnavailable = onUnavailable
        return controller
    }

    func updateUIViewController(_ uiViewController: QRScannerCameraController, context: Context) {}
}

private final class CaptureSessionBox: @unchecked Sendable {
    let session = AVCaptureSession()
}

@MainActor
private final class QRScannerCameraController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onScanned: ((String) -> Void)?
    var onUnavailable: ((String) -> Void)?

    private var captureSessionBox: CaptureSessionBox?
    private var previewLayer: AVCaptureVideoPreviewLayer?
    private var hasHandledCode = false

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        configureCamera()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        stopCapture()
    }

    private func configureCamera() {
        let status = AVCaptureDevice.authorizationStatus(for: .video)
        switch status {
        case .authorized:
            startCaptureSession()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { granted in
                Task { @MainActor [weak self] in
                    if granted {
                        self?.startCaptureSession()
                    } else {
                        self?.onUnavailable?("未授予相机权限，请前往系统设置允许 TactInput 使用相机，或使用「剪贴板导入」")
                    }
                }
            }
        case .denied, .restricted:
            onUnavailable?("相机权限已关闭，请前往系统设置开启或直接使用「剪贴板导入」")
        @unknown default:
            onUnavailable?("当前设备不支持相机扫码")
        }
    }

    private func startCaptureSession() {
        guard captureSessionBox == nil else { return }
        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device) else {
            onUnavailable?("当前设备无可用摄像头（可点击右上角关闭后改用「剪贴板导入」）")
            return
        }
        let box = CaptureSessionBox()
        let session = box.session
        guard session.canAddInput(input) else {
            onUnavailable?("无法初始化摄像头输入")
            return
        }
        session.addInput(input)

        let output = AVCaptureMetadataOutput()
        guard session.canAddOutput(output) else {
            onUnavailable?("无法初始化二维码识别输出")
            return
        }
        session.addOutput(output)
        output.setMetadataObjectsDelegate(self, queue: DispatchQueue.main)
        if output.availableMetadataObjectTypes.contains(.qr) {
            output.metadataObjectTypes = [.qr]
        }

        let layer = AVCaptureVideoPreviewLayer(session: session)
        layer.videoGravity = .resizeAspectFill
        layer.frame = view.bounds
        view.layer.addSublayer(layer)

        self.captureSessionBox = box
        self.previewLayer = layer

        DispatchQueue.global(qos: .userInitiated).async {
            box.session.startRunning()
        }
    }

    private func stopCapture() {
        guard let box = captureSessionBox else { return }
        captureSessionBox = nil
        DispatchQueue.global(qos: .utility).async {
            if box.session.isRunning {
                box.session.stopRunning()
            }
        }
    }

    nonisolated func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        let code = metadataObjects
            .compactMap { ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue }
            .first(where: { !$0.isEmpty })
        guard let code else { return }
        Task { @MainActor [weak self] in
            guard let self, !self.hasHandledCode else { return }
            self.hasHandledCode = true
            self.stopCapture()
            self.onScanned?(code)
        }
    }
}
