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
            List {
                Section("基础配置") {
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

                        HStack(spacing: 12) {
                            Button("随机生成") {
                                appState.generateAndApplyRandomSecret()
                            }
                            .tactGlassButton()

                            Button("复制链接") {
                                let uri = buildPairingUri(
                                    secret: appState.daemonConfig.secret ?? "",
                                    room: appState.daemonConfig.room ?? "",
                                    relay: appState.daemonConfig.relay,
                                    token: appState.daemonConfig.relay_token
                                )
                                if !uri.isEmpty {
                                    UIPasteboard.general.string = uri
                                    appState.statusMessage = "已复制配对链接"
                                }
                            }
                            .tactGlassButton()
                            .disabled((appState.daemonConfig.secret ?? "").isEmpty)

                            Button("剪贴板导入") {
                                importPairingFromClipboard()
                            }
                            .tactGlassButton()

                            Button {
                                showQRSheet = true
                            } label: {
                                Label("二维码", systemImage: "qrcode")
                            }
                            .tactGlassButton()
                            .disabled((appState.daemonConfig.secret ?? "").isEmpty)
                        }
                    }
                    .padding(.vertical, 4)

                    Toggle("自动发现局域网设备", isOn: Binding(
                        get: { !(appState.daemonConfig.no_lan_discovery ?? false) },
                        set: { appState.daemonConfig.no_lan_discovery = !$0 }
                    ))

                    Button {
                        saveAllSyncSettings()
                    } label: {
                        Label("保存并应用", systemImage: "checkmark.circle.fill")
                    }
                }

                Section {
                    DisclosureGroup("高级网络设置", isExpanded: $showAdvanced) {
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
                PairingQRSheet(
                    pairingURI: buildPairingUri(
                        secret: appState.daemonConfig.secret ?? "",
                        room: appState.daemonConfig.room ?? "",
                        relay: appState.daemonConfig.relay,
                        token: appState.daemonConfig.relay_token
                    )
                )
            }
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
        if raw.lowercased().hasPrefix("tactinput://pair"), let comps = URLComponents(string: raw) {
            let items = comps.queryItems ?? []
            guard let secret = items.first(where: { $0.name == "secret" })?.value?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !secret.isEmpty else {
                appState.statusMessage = "配对链接缺少密钥"
                return
            }
            appState.daemonConfig.secret = secret
            if let room = items.first(where: { $0.name == "room" })?.value {
                appState.daemonConfig.room = room.isEmpty ? nil : room
            }
            if let relay = items.first(where: { $0.name == "relay" })?.value, !relay.isEmpty {
                appState.daemonConfig.relay = relay
            }
            if let tok = items.first(where: { $0.name == "token" })?.value, !tok.isEmpty {
                authMode = .bearerToken
                authSecret = tok
                appState.daemonConfig.setRelayAuth(mode: .bearerToken, value: tok)
            }
            appState.daemonConfig.no_lan_discovery = false
            appState.saveSyncConfiguration(restartIfRunning: true)
            appState.statusMessage = "已从配对链接导入并应用同步配置"
            return
        }
        if raw.count == 64 && raw.unicodeScalars.allSatisfy({ CharacterSet(charactersIn: "0123456789abcdefABCDEF").contains($0) }) {
            appState.daemonConfig.secret = raw.lowercased()
            appState.daemonConfig.no_lan_discovery = false
            appState.saveSyncConfiguration(restartIfRunning: true)
            appState.statusMessage = "已导入 256 位同步密钥"
            return
        }
        appState.statusMessage = "剪贴板中未识别到有效的 TactInput 配对链接或密钥"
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

private func buildPairingUri(secret: String, room: String, relay: String?, token: String?) -> String {
    let sec = secret.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !sec.isEmpty else { return "" }
    var comps = URLComponents()
    comps.scheme = "tactinput"
    comps.host = "pair"
    var items = [
        URLQueryItem(name: "v", value: "1"),
        URLQueryItem(name: "secret", value: sec),
    ]
    let r = room.trimmingCharacters(in: .whitespacesAndNewlines)
    if !r.isEmpty { items.append(URLQueryItem(name: "room", value: r)) }
    if let rel = relay?.trimmingCharacters(in: .whitespacesAndNewlines), !rel.isEmpty {
        items.append(URLQueryItem(name: "relay", value: rel))
    }
    if let tok = token?.trimmingCharacters(in: .whitespacesAndNewlines), !tok.isEmpty {
        items.append(URLQueryItem(name: "token", value: tok))
    }
    comps.queryItems = items
    return comps.string ?? sec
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
