import SwiftUI
import CoreImage.CIFilterBuiltins

struct SyncSettingsView: View {
    @EnvironmentObject private var appState: AppState
    @State private var showSecret = false
    @State private var showAdvanced = false
    @State private var showQRSheet = false
    @State private var authMode: RelayAuthMode = .none
    @State private var authSecret: String = ""
    @State private var lanPeersText: String = ""
    @State private var lanPortText: String = "0"

    var body: some View {
        NavigationStack {
            ScrollView {
                TactGlassContainer(spacing: 16) {
                    VStack(alignment: .leading, spacing: 16) {
                        basicSyncCard
                        advancedNetworkCard
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                }
            }
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("多设备同步")
            .navigationBarTitleDisplayMode(.large)
            .onAppear(perform: loadLocalFields)
            .sheet(isPresented: $showQRSheet) {
                PairingQRSheet(secret: appState.daemonConfig.secret ?? "", room: appState.daemonConfig.room ?? "")
            }
        }
    }

    private var basicSyncCard: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("基础同步配置")
                .font(.headline)

            VStack(alignment: .leading, spacing: 6) {
                Text("设备名称")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                TextField("例如 ios-iphone", text: bindingString(\.device_id))
                    .textFieldStyle(.roundedBorder)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
            }

            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("同步密钥")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Spacer()
                    Toggle("显示", isOn: $showSecret)
                        .labelsHidden()
                    Text(showSecret ? "明文显示" : "隐藏")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }

                if showSecret {
                    TextField("输入或随机生成 256 位同步密钥", text: bindingString(\.secret))
                        .font(.footnote.monospaced())
                        .textFieldStyle(.roundedBorder)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                } else {
                    SecureField("输入或随机生成 256 位同步密钥", text: bindingString(\.secret))
                        .textFieldStyle(.roundedBorder)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                }

                HStack(spacing: 8) {
                    Button("随机生成") {
                        appState.generateAndApplyRandomSecret()
                    }
                    .tactGlassButton()

                    Button("复制密钥") {
                        if let s = appState.daemonConfig.secret, !s.isEmpty {
                            UIPasteboard.general.string = s
                            appState.statusMessage = "已复制同步密钥到系统剪贴板"
                        }
                    }
                    .tactGlassButton()

                    Button {
                        showQRSheet = true
                    } label: {
                        Label("配对码", systemImage: "qrcode")
                    }
                    .tactGlassButton()
                    .disabled((appState.daemonConfig.secret ?? "").isEmpty)
                }
            }

            Toggle("自动发现局域网设备（同 Wi-Fi / 局域网免配置直连）", isOn: Binding(
                get: { !(appState.daemonConfig.no_lan_discovery ?? false) },
                set: { appState.daemonConfig.no_lan_discovery = !$0 }
            ))
            .font(.subheadline)

            HStack {
                Button {
                    saveAllSyncSettings()
                } label: {
                    Label("保存并应用", systemImage: "checkmark.circle.fill")
                }
                .tactGlassButton(prominent: true)

                Spacer()

                Button {
                    withAnimation(.spring(duration: 0.28)) {
                        showAdvanced.toggle()
                    }
                } label: {
                    Text(showAdvanced ? "高级网络设置 ▾" : "高级网络设置 ▸")
                        .font(.subheadline.weight(.medium))
                }
                .tactGlassButton()
            }
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }

    @ViewBuilder
    private var advancedNetworkCard: some View {
        if showAdvanced {
            VStack(alignment: .leading, spacing: 14) {
                Text("高级网络设置")
                    .font(.headline)

                VStack(alignment: .leading, spacing: 4) {
                    Text("房间命名空间（可选）")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    TextField("例如 home 或 work", text: bindingString(\.room))
                        .textFieldStyle(.roundedBorder)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    Text(appState.derivedRoomIdPreview.map { "派生房间 ID：\($0)" } ?? "派生房间 ID：请输入或随机生成同步密钥")
                        .font(.caption2.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }

                VStack(alignment: .leading, spacing: 4) {
                    Text("中继服务器 URL（可选）")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    TextField("例如 wss://relay.example.com/ws", text: bindingString(\.relay))
                        .textFieldStyle(.roundedBorder)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                }

                VStack(alignment: .leading, spacing: 6) {
                    Text("中继认证方式")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Picker("中继认证方式", selection: $authMode) {
                        ForEach(RelayAuthMode.allCases, id: \.self) { mode in
                            Text(mode.label).tag(mode)
                        }
                    }
                    .pickerStyle(.menu)

                    if authMode != .none {
                        SecureField("认证令牌 / HMAC 密钥", text: $authSecret)
                            .textFieldStyle(.roundedBorder)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    Text("网络路由策略")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    Picker("网络路由策略", selection: Binding(
                        get: { appState.daemonConfig.routing ?? .lanFirst },
                        set: { appState.daemonConfig.routing = $0 }
                    )) {
                        ForEach(RoutingMode.allCases, id: \.self) { r in
                            Text(r.label).tag(r)
                        }
                    }
                    .pickerStyle(.menu)
                }

                HStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("局域网端口 (0=自动)")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                        TextField("0", text: $lanPortText)
                            .textFieldStyle(.roundedBorder)
                            .keyboardType(.numberPad)
                    }
                    VStack(alignment: .leading, spacing: 4) {
                        Text("静态节点 ip:port（逗号分隔）")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                        TextField("192.168.1.10:41778", text: $lanPeersText)
                            .textFieldStyle(.roundedBorder)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                    }
                }

                Toggle("同时镜像至中继服务器（跨网与局域网设备同时在线）", isOn: Binding(
                    get: { appState.daemonConfig.mirror_to_relay_when_connected ?? false },
                    set: { appState.daemonConfig.mirror_to_relay_when_connected = $0 }
                ))
                .font(.subheadline)

                Stepper(
                    "本地历史保留上限：\(appState.daemonConfig.max_history_entries ?? 500) 条",
                    value: Binding(
                        get: { appState.daemonConfig.max_history_entries ?? 500 },
                        set: { appState.daemonConfig.max_history_entries = $0 }
                    ),
                    in: 50...2000,
                    step: 50
                )
                .font(.subheadline)
            }
            .padding(16)
            .tactLiquidGlassCard(cornerRadius: 20)
            .transition(.opacity.combined(with: .move(edge: .top)))
        }
    }

    private func loadLocalFields() {
        let view = appState.daemonConfig.relayAuthView
        authMode = view.mode
        authSecret = view.secret
        lanPortText = String(appState.daemonConfig.lan_port ?? 0)
        lanPeersText = (appState.daemonConfig.lan_peers ?? []).joined(separator: ", ")
    }

    private func saveAllSyncSettings() {
        if let port = UInt16(lanPortText.trimmingCharacters(in: .whitespacesAndNewlines)) {
            appState.daemonConfig.lan_port = port
        } else {
            appState.statusMessage = "局域网端口号无效（请输入 0~65535）"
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
    let secret: String
    let room: String
    private let context = CIContext()
    private let filter = CIFilter.qrCodeGenerator()

    var body: some View {
        NavigationStack {
            VStack(spacing: 18) {
                Text("多设备配对密钥二维码")
                    .font(.title3.weight(.bold))
                if let img = generateQRImage(from: pairingJSON) {
                    Image(uiImage: img)
                        .interpolation(.none)
                        .resizable()
                        .scaledToFit()
                        .frame(width: 220, height: 220)
                        .padding(14)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                }
                Text("在另一台设备输入相同「同步密钥」与「房间命名空间」即可端到端互通，零知识中继与局域网均无法读取明文。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal)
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

    private var pairingJSON: String {
        let payload: [String: String] = ["secret": secret, "room": room]
        let data = (try? JSONSerialization.data(withJSONObject: payload)) ?? Data()
        return String(data: data, encoding: .utf8) ?? secret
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
