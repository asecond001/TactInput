import SwiftUI

struct KeyboardAndUpdatesView: View {
    @EnvironmentObject private var appState: AppState
    @Environment(\.openURL) private var openURL
    @State private var showUpdateAdvanced = false
    @State private var showDictAdvanced = false

    var body: some View {
        NavigationStack {
            ScrollView {
                TactGlassContainer(spacing: 16) {
                    VStack(alignment: .leading, spacing: 16) {
                        imeV2Card
                        dictPacksCard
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

    private var imeV2Card: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("拼音 V2 引擎与词库策略")
                    .font(.headline)
                Spacer()
                Text("与 PC 端同步架构")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
            }

            Stepper(value: $appState.imeConfig.page_size, in: 1...9) {
                Text("每页候选词数量：\(appState.imeConfig.page_size)")
                    .font(.subheadline)
            }

            Toggle("Shift 上屏当前原始拼音编码", isOn: $appState.imeConfig.shift_commit_raw_preedit)
                .font(.subheadline)
            Toggle("自动记忆多字词组 (自动造词)", isOn: $appState.imeConfig.auto_word_formation)
                .font(.subheadline)
            Toggle("纯离线上下文智能预测（前文语境与领域偏好）", isOn: $appState.imeConfig.contextual_prediction)
                .font(.subheadline)

            Divider()

            HStack {
                Toggle("模糊音匹配 (Fuzzy Pinyin)", isOn: $appState.imeConfig.fuzzy.enabled)
                    .font(.subheadline.weight(.medium))
            }

            if appState.imeConfig.fuzzy.enabled {
                Button {
                    appState.applySouthernFuzzyPreset()
                } label: {
                    Label("一键应用南方常用模糊音预设", systemImage: "wand.and.stars")
                }
                .font(.caption)
                .tactGlassButton()

                LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], alignment: .leading, spacing: 8) {
                    Toggle("z / zh", isOn: $appState.imeConfig.fuzzy.z_zh)
                    Toggle("c / ch", isOn: $appState.imeConfig.fuzzy.c_ch)
                    Toggle("s / sh", isOn: $appState.imeConfig.fuzzy.s_sh)
                    Toggle("l / n", isOn: $appState.imeConfig.fuzzy.l_n)
                    Toggle("f / h", isOn: $appState.imeConfig.fuzzy.f_h)
                    Toggle("r / l", isOn: $appState.imeConfig.fuzzy.r_l)
                    Toggle("k / g", isOn: $appState.imeConfig.fuzzy.k_g)
                    Toggle("an / ang", isOn: $appState.imeConfig.fuzzy.an_ang)
                    Toggle("en / eng", isOn: $appState.imeConfig.fuzzy.en_eng)
                    Toggle("in / ing", isOn: $appState.imeConfig.fuzzy.in_ing)
                    Toggle("ian / iang", isOn: $appState.imeConfig.fuzzy.ian_iang)
                    Toggle("uan / uang", isOn: $appState.imeConfig.fuzzy.uan_uang)
                    Toggle("u / ü(v)", isOn: $appState.imeConfig.fuzzy.u_v)
                }
                .font(.caption)
            }

            Divider()

            Toggle("中英混输与英文词库候选", isOn: $appState.imeConfig.mixed_en.enabled)
                .font(.subheadline.weight(.medium))
            if appState.imeConfig.mixed_en.enabled {
                Toggle("非拼音串自动英文置顶", isOn: $appState.imeConfig.mixed_en.auto_promote_non_pinyin)
                    .font(.caption)
                Toggle("大写字母进入行内英文拼写", isOn: $appState.imeConfig.mixed_en.inline_capital_english)
                    .font(.caption)
                Toggle("中英文边界自动补空格", isOn: $appState.imeConfig.mixed_en.auto_space_between_zh_en)
                    .font(.caption)
                Toggle("行内英文后自动使用半角标点（如 GitHub.）", isOn: $appState.imeConfig.mixed_en.english_punct_after_inline_en)
                    .font(.caption)
            }

            Toggle("中文模式使用全角标点", isOn: $appState.imeConfig.punctuation.chinese_punctuation)
                .font(.subheadline)
            Toggle("自动配对中文引号与括号（“” （） 【】 《》）", isOn: $appState.imeConfig.punctuation.auto_pair_quotes_and_brackets)
                .font(.caption)
            Toggle("数字后自动输入半角 . / : (如 3.14)", isOn: $appState.imeConfig.punctuation.smart_digit_halfwidth)
                .font(.caption)
            Toggle("允许 , / . 翻页候选词", isOn: $appState.imeConfig.punctuation.comma_period_paging)
                .font(.caption)

            Button {
                appState.saveImeConfig()
            } label: {
                Label("保存并应用拼音 V2 设置", systemImage: "character.textbox")
            }
            .tactGlassButton(prominent: true)
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }

    private var dictPacksCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("内置领域词库与在线更新")
                    .font(.headline)
                Spacer()
                Text("\(appState.installedDictPacks.count) 个词库")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
            }

            Text(appState.dictSyncStatusText)
                .font(.caption)
                .foregroundStyle(.secondary)

            if appState.installedDictPacks.isEmpty {
                Text("暂无已安装的扩展词库。")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            } else {
                ForEach(appState.installedDictPacks) { entry in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(alignment: .center, spacing: 8) {
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 6) {
                                    Text(entry.record.name)
                                        .font(.subheadline.weight(.semibold))
                                    Text(entry.source.badgeLabel)
                                        .font(.caption2.weight(.semibold))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(Color.accentColor.opacity(0.14), in: Capsule())
                                }
                                Text("\(entry.record.category) · v\(entry.record.version) · \(entry.record.entry_count) 词条")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Toggle(
                                "",
                                isOn: Binding(
                                    get: { entry.record.enabled },
                                    set: { newValue in
                                        appState.toggleDictPack(id: entry.record.id, enabled: newValue)
                                    }
                                )
                            )
                            .labelsHidden()
                        }

                        if entry.source == .builtinUpdated {
                            Button("恢复随包内置版本") {
                                appState.resetDictPackToBuiltin(id: entry.record.id)
                            }
                            .font(.caption2)
                            .tactGlassButton()
                        }
                    }
                    .padding(10)
                    .background(Color.primary.opacity(0.04), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                }
            }

            HStack(spacing: 10) {
                Button {
                    Task { await appState.syncDictPacks(force: true) }
                } label: {
                    if appState.isSyncingDicts {
                        ProgressView()
                            .controlSize(.small)
                    } else {
                        Label("检查并更新词库", systemImage: "books.vertical")
                    }
                }
                .tactGlassButton(prominent: true)
                .disabled(appState.isSyncingDicts)

                Spacer()

                Button(showDictAdvanced ? "词库源设置 ▾" : "词库源设置 ▸") {
                    withAnimation(.spring(duration: 0.25)) {
                        showDictAdvanced.toggle()
                    }
                }
                .font(.caption)
                .tactGlassButton()
            }

            Toggle("自动检查并更新词库", isOn: $appState.appSettings.auto_update_dicts)
                .font(.subheadline)
                .onChange(of: appState.appSettings.auto_update_dicts) { _, _ in
                    appState.saveAppSettings()
                }

            if showDictAdvanced {
                Divider()
                VStack(alignment: .leading, spacing: 8) {
                    Text("自定义词库清单 URL（可选）")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    TextField("留空则默认使用 GitHub Releases 官方词库源", text: Binding(
                        get: { appState.appSettings.dict_manifest_url ?? "" },
                        set: { appState.appSettings.dict_manifest_url = $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
                    ))
                    .textFieldStyle(.roundedBorder)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()

                    Button("保存词库源") {
                        appState.saveAppSettings()
                    }
                    .tactGlassButton()
                }
            }
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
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
