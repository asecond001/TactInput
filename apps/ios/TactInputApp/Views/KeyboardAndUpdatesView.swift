import SwiftUI

struct KeyboardAndUpdatesView: View {
    @EnvironmentObject private var appState: AppState
    @Environment(\.openURL) private var openURL
    @State private var showUpdateAdvanced = false

    var body: some View {
        NavigationStack {
            ScrollView {
                TactGlassContainer(spacing: 16) {
                    VStack(alignment: .leading, spacing: 16) {
                        swipeAndAppearanceCard
                        updatesCard
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                }
            }
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("设置与更新")
            .navigationBarTitleDisplayMode(.large)
        }
    }

    private var swipeAndAppearanceCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("滑动三功能与液态玻璃外观")
                    .font(.headline)
                Spacer()
                Text(appState.mmapDictReady ? "mmap 词库就绪" : "内置词库")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
            }

            Toggle("滑动输入 (Glide Typing)", isOn: $appState.gestureSettings.glideTypingEnabled)
            Toggle("滑动移动光标", isOn: $appState.gestureSettings.cursorMoveEnabled)
            if appState.gestureSettings.cursorMoveEnabled {
                Toggle("全键盘范围滑动移动光标（默认仅空格键）", isOn: $appState.gestureSettings.cursorFullKeyboard)
                    .font(.subheadline)
            }
            Toggle("单键上滑输入符号（垂直夹角 < 30°）", isOn: $appState.gestureSettings.swipeUpSymbolEnabled)
            Toggle("按键触觉反馈 (Haptics)", isOn: $appState.gestureSettings.hapticFeedbackEnabled)

            VStack(alignment: .leading, spacing: 6) {
                Text("键盘液态玻璃材质")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                Picker("键盘液态玻璃材质", selection: $appState.gestureSettings.glassStyle) {
                    ForEach(KeyboardGlassStyle.allCases, id: \.self) { st in
                        Text(st.label).tag(st)
                    }
                }
                .pickerStyle(.segmented)
            }

            Button {
                appState.saveGestureSettings()
            } label: {
                Label("保存并应用到键盘", systemImage: "sparkles")
            }
            .tactGlassButton(prominent: true)
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }

    private var updatesCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("软件版本与更新")
                    .font(.headline)
                Spacer()
                Text("当前版本：v\(TactAppGroup.appVersion)")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
            }

            Text(appState.updateStatusText)
                .font(.subheadline)

            Text(appState.updateShaText)
                .font(.caption2.monospaced())
                .foregroundStyle(.secondary)

            if !appState.updateNotesText.isEmpty {
                Text(appState.updateNotesText)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(10)
                    .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }

            HStack(spacing: 10) {
                Button {
                    Task { await appState.checkForUpdates() }
                } label: {
                    if appState.isCheckingUpdate {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Label("检查更新", systemImage: "arrow.triangle.2.circlepath")
                    }
                }
                .tactGlassButton(prominent: true)
                .disabled(appState.isCheckingUpdate)

                if let manifest = appState.availableManifest,
                   let url = URL(string: manifest.installer_url) {
                    Button {
                        openURL(url)
                    } label: {
                        Label("前往下载页面", systemImage: "arrow.up.right.square")
                    }
                    .tactGlassButton()
                }

                Spacer()

                Button(showUpdateAdvanced ? "高级更新源设置 ▾" : "高级更新源设置 ▸") {
                    withAnimation(.spring(duration: 0.25)) {
                        showUpdateAdvanced.toggle()
                    }
                }
                .font(.caption)
                .tactGlassButton()
            }

            Toggle("启动时自动检查更新", isOn: $appState.appSettings.auto_check_updates)
                .font(.subheadline)
                .onChange(of: appState.appSettings.auto_check_updates) { _, _ in
                    appState.saveAppSettings()
                }

            if showUpdateAdvanced {
                Divider()
                VStack(alignment: .leading, spacing: 10) {
                    Text("GitHub 仓库")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    TextField("asecond001/TactInput", text: $appState.appSettings.github_repo)
                        .textFieldStyle(.roundedBorder)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()

                    Text("自定义清单 URL（可选）")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    TextField("留空则默认使用 GitHub Releases 官方源", text: Binding(
                        get: { appState.appSettings.update_manifest_url ?? "" },
                        set: { appState.appSettings.update_manifest_url = $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
                    ))
                    .textFieldStyle(.roundedBorder)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()

                    Button("保存更新源") {
                        appState.saveAppSettings()
                    }
                    .tactGlassButton()
                }
            }
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }
}
