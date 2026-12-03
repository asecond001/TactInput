import SwiftUI
import UIKit

struct KeyboardAndUpdatesView: View {
    @EnvironmentObject private var appState: AppState

    private var enabledDictCount: Int {
        appState.installedDictPacks.filter(\.record.enabled).count
    }

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Toggle("按键振动", isOn: $appState.gestureSettings.hapticFeedbackEnabled)
                    if appState.gestureSettings.hapticFeedbackEnabled {
                        VStack(alignment: .leading, spacing: 8) {
                            Text("振动档位")
                                .font(.subheadline)
                            Picker("振动档位", selection: $appState.gestureSettings.hapticStrength) {
                                ForEach(KeyboardHapticStrength.allCases, id: \.self) { strength in
                                    Text(strength.label).tag(strength)
                                }
                            }
                            .pickerStyle(.segmented)
                        }
                        .padding(.vertical, 2)

                        Button {
                            triggerHapticPreview(appState.gestureSettings.hapticStrength)
                        } label: {
                            HStack {
                                Text("试按当前档位")
                                Spacer()
                                Text(appState.gestureSettings.hapticStrength.label)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                    Toggle("按键音效", isOn: $appState.gestureSettings.soundFeedbackEnabled)

                    Picker("拼音显示", selection: $appState.gestureSettings.pinyinDisplayMode) {
                        ForEach(PinyinDisplayMode.allCases, id: \.self) { mode in
                            Text(mode.label).tag(mode)
                        }
                    }

                    NavigationLink {
                        ToolbarCustomizationView()
                    } label: {
                        HStack {
                            Text("菜单栏自定义")
                            Spacer()
                            Text("\(appState.gestureSettings.toolbarActions.count) 项")
                                .foregroundStyle(.secondary)
                        }
                    }

                    NavigationLink {
                        GestureAppearanceSettingsView()
                    } label: {
                        HStack {
                            Text("手势与外观")
                            Spacer()
                            Text(appState.gestureSettings.glassStyle.label)
                                .foregroundStyle(.secondary)
                        }
                    }
                } header: {
                    Text("键盘与反馈")
                } footer: {
                    Text("按键振动、独立音效与快捷跳转需在系统键盘设置开启「允许完全访问」")
                }

                Section("输入与词库") {
                    NavigationLink {
                        PinyinSettingsView()
                    } label: {
                        HStack {
                            Text("拼音与标点")
                            Spacer()
                            Text("\(appState.imeConfig.page_size) 词/页")
                                .foregroundStyle(.secondary)
                        }
                    }

                    NavigationLink {
                        FuzzyPinyinSettingsView()
                    } label: {
                        HStack {
                            Text("模糊音")
                            Spacer()
                            Text(appState.imeConfig.fuzzy.enabled ? "已开启" : "关闭")
                                .foregroundStyle(.secondary)
                        }
                    }

                    NavigationLink {
                        DictPacksSettingsView()
                    } label: {
                        HStack {
                            Text("扩展词库")
                            Spacer()
                            Text("\(enabledDictCount)/\(appState.installedDictPacks.count)")
                                .foregroundStyle(.secondary)
                        }
                    }
                }

                Section("关于") {
                    NavigationLink {
                        SoftwareUpdatesView()
                    } label: {
                        HStack {
                            Text("软件更新")
                            Spacer()
                            Text("v\(TactAppGroup.appVersion)")
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .listStyle(.insetGrouped)
            .scrollContentBackground(.hidden)
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("设置")
            .navigationBarTitleDisplayMode(.large)
        }
        .onChange(of: appState.gestureSettings) { _, _ in
            appState.saveGestureSettings()
        }
        .onChange(of: appState.gestureSettings.hapticStrength) { _, newValue in
            if appState.gestureSettings.hapticFeedbackEnabled {
                triggerHapticPreview(newValue)
            }
        }
        .onChange(of: appState.imeConfig) { _, _ in
            appState.saveImeConfig()
        }
        .onChange(of: appState.appSettings) { _, _ in
            appState.saveAppSettings()
        }
    }

    private func triggerHapticPreview(_ strength: KeyboardHapticStrength) {
        let style: UIImpactFeedbackGenerator.FeedbackStyle
        let intensity: CGFloat
        switch strength {
        case .subtle:
            style = .light
            intensity = 0.42
        case .light:
            style = .rigid
            intensity = 0.45
        case .medium:
            style = .rigid
            intensity = 0.68
        case .firm:
            style = .rigid
            intensity = 0.90
        case .strong:
            style = .medium
            intensity = 0.95
        }
        let gen = UIImpactFeedbackGenerator(style: style)
        gen.prepare()
        gen.impactOccurred(intensity: intensity)
    }
}

private struct ToolbarCustomizationView: View {
    @EnvironmentObject private var appState: AppState

    private var availableActions: [KeyboardToolbarAction] {
        let selected = Set(appState.gestureSettings.toolbarActions)
        return KeyboardToolbarAction.allCases.filter { !selected.contains($0) }
    }

    var body: some View {
        List {
            Section("预览") {
                HStack(spacing: 8) {
                    previewCircle(systemName: "square.grid.2x2")
                    ForEach(appState.gestureSettings.toolbarActions) { action in
                        if action == .languageToggle {
                            Text("中")
                                .font(.caption.weight(.semibold))
                                .frame(width: 32, height: 32)
                                .background(Color.primary.opacity(0.08), in: Circle())
                        } else {
                            previewCircle(systemName: action.symbolName)
                        }
                    }
                    Spacer()
                    previewCircle(systemName: "chevron.down")
                }
                .padding(.vertical, 4)
            }

            Section("已显示（最多 \(KeyboardToolbarAction.maxToolbarActions) 项，可拖动排序）") {
                ForEach(appState.gestureSettings.toolbarActions) { action in
                    HStack(spacing: 12) {
                        Image(systemName: action.symbolName)
                            .frame(width: 22)
                            .foregroundStyle(.tint)
                        Text(action.title)
                        Spacer()
                        Button(role: .destructive) {
                            removeAction(action)
                        } label: {
                            Image(systemName: "minus.circle.fill")
                        }
                        .buttonStyle(.borderless)
                    }
                }
                .onMove(perform: moveActions)
            }

            if !availableActions.isEmpty {
                Section("可添加") {
                    ForEach(availableActions) { action in
                        HStack(spacing: 12) {
                            Image(systemName: action.symbolName)
                                .frame(width: 22)
                                .foregroundStyle(.secondary)
                            Text(action.title)
                            Spacer()
                            Button {
                                addAction(action)
                            } label: {
                                Image(systemName: "plus.circle.fill")
                            }
                            .buttonStyle(.borderless)
                            .disabled(appState.gestureSettings.toolbarActions.count >= KeyboardToolbarAction.maxToolbarActions)
                        }
                    }
                }
            }

            Section {
                Button("恢复默认") {
                    appState.gestureSettings.toolbarActions = KeyboardToolbarAction.defaultActions
                }
            }
        }
        .environment(\.editMode, .constant(.active))
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("菜单栏自定义")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func previewCircle(systemName: String) -> some View {
        Image(systemName: systemName)
            .font(.system(size: 13, weight: .medium))
            .frame(width: 32, height: 32)
            .background(Color.primary.opacity(0.08), in: Circle())
    }

    private func moveActions(from source: IndexSet, to destination: Int) {
        var list = appState.gestureSettings.toolbarActions
        list.move(fromOffsets: source, toOffset: destination)
        appState.gestureSettings.toolbarActions = KeyboardToolbarAction.normalized(list)
    }

    private func removeAction(_ action: KeyboardToolbarAction) {
        appState.gestureSettings.toolbarActions.removeAll { $0 == action }
    }

    private func addAction(_ action: KeyboardToolbarAction) {
        var list = appState.gestureSettings.toolbarActions
        guard list.count < KeyboardToolbarAction.maxToolbarActions else { return }
        list.append(action)
        appState.gestureSettings.toolbarActions = KeyboardToolbarAction.normalized(list)
    }
}

private struct GestureAppearanceSettingsView: View {
    @EnvironmentObject private var appState: AppState

    private var glideTypingBinding: Binding<Bool> {
        Binding(
            get: { appState.gestureSettings.glideTypingEnabled },
            set: { enabled in
                withAnimation(.easeInOut(duration: 0.2)) {
                    appState.gestureSettings.setGlideTypingEnabled(enabled)
                }
            }
        )
    }

    private var swipeUpSymbolBinding: Binding<Bool> {
        Binding(
            get: { appState.gestureSettings.swipeUpSymbolEnabled },
            set: { enabled in
                withAnimation(.easeInOut(duration: 0.2)) {
                    appState.gestureSettings.setSwipeUpSymbolEnabled(enabled)
                }
            }
        )
    }

    var body: some View {
        List {
            Section {
                Toggle("上滑输入符号", isOn: swipeUpSymbolBinding)
                Toggle("滑动输入", isOn: glideTypingBinding)
                Toggle("滑动移动光标", isOn: $appState.gestureSettings.cursorMoveEnabled)
                if appState.gestureSettings.cursorMoveEnabled {
                    Toggle("全键盘移动光标", isOn: $appState.gestureSettings.cursorFullKeyboard)
                }
            } header: {
                Text("滑动手势")
            } footer: {
                Text("上滑输入符号与滑动输入互斥，开启其一会自动关闭另一项；上滑后左右滑动可选符号变体")
            }

            Section("按键材质") {
                KeycapMaterialPreviewCard(
                    glassStyle: appState.gestureSettings.glassStyle,
                    swipeUpEnabled: appState.gestureSettings.swipeUpSymbolEnabled,
                    glideEnabled: appState.gestureSettings.glideTypingEnabled
                )
                .listRowInsets(EdgeInsets(top: 10, leading: 12, bottom: 10, trailing: 12))

                Picker("按键风格", selection: $appState.gestureSettings.glassStyle) {
                    ForEach(KeyboardGlassStyle.allCases, id: \.self) { style in
                        Text(style.label).tag(style)
                    }
                }
                .pickerStyle(.segmented)
            }
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("手势与外观")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct KeycapMaterialPreviewCard: View {
    @Environment(\.colorScheme) private var colorScheme
    let glassStyle: KeyboardGlassStyle
    let swipeUpEnabled: Bool
    let glideEnabled: Bool

    private let row0Keys: [(String, String)] = [("q", "1"), ("w", "2"), ("e", "3"), ("r", "4"), ("t", "5"), ("y", "6")]
    private let row1Keys: [(String, String)] = [("a", "@"), ("s", "#"), ("d", "$"), ("f", "%"), ("g", "&")]

    private var isDark: Bool { colorScheme == .dark }
    private var isClear: Bool { glassStyle == .clear }

    private var letterFill: Color {
        isDark
            ? Color.white.opacity(isClear ? 0.16 : 0.24)
            : Color.white.opacity(isClear ? 0.68 : 0.92)
    }

    private var letterBorder: Color {
        Color.white.opacity(isDark ? 0.22 : 0.60)
    }

    private var functionFill: Color {
        isDark
            ? Color.white.opacity(isClear ? 0.09 : 0.12)
            : Color.black.opacity(isClear ? 0.08 : 0.11)
    }

    private var functionBorder: Color {
        Color.white.opacity(isDark ? 0.14 : 0.25)
    }

    var body: some View {
        ZStack {
            // Vivid wallpaper backdrop so regular vs clear glass contrast is immediately visible.
            LinearGradient(
                colors: isDark
                    ? [Color(red: 0.12, green: 0.18, blue: 0.36), Color(red: 0.26, green: 0.15, blue: 0.34), Color(red: 0.08, green: 0.24, blue: 0.28)]
                    : [Color(red: 0.65, green: 0.80, blue: 0.99), Color(red: 0.86, green: 0.74, blue: 0.98), Color(red: 0.66, green: 0.92, blue: 0.88)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )

            Circle()
                .fill(Color.blue.opacity(isDark ? 0.38 : 0.30))
                .frame(width: 110, height: 110)
                .offset(x: -95, y: -32)
                .blur(radius: 16)

            Circle()
                .fill(Color.pink.opacity(isDark ? 0.34 : 0.26))
                .frame(width: 120, height: 120)
                .offset(x: 90, y: 24)
                .blur(radius: 18)

            VStack(alignment: .leading, spacing: 3) {
                Text("TactInput 预览背景")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.primary.opacity(0.65))
                Text("输入更跟手，材质更通透")
                    .font(.caption.weight(.medium))
                    .foregroundStyle(.primary.opacity(0.50))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .padding(10)

            VStack(spacing: 6) {
                // Mini borderless candidate bar
                HStack(spacing: 12) {
                    Text("你好")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                    Text("拟好")
                        .font(.system(size: 13))
                        .foregroundStyle(.primary)
                    Text("霓虹")
                        .font(.system(size: 13))
                        .foregroundStyle(.primary)
                    Spacer()
                    Image(systemName: "chevron.down")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.secondary)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 5)
                .background(.ultraThinMaterial, in: Capsule())

                // Mini keyboard rows with live keycap material + gesture overlay above letters
                ZStack {
                    VStack(spacing: 5) {
                        HStack(spacing: 5) {
                            ForEach(row0Keys, id: \.0) { letter, hint in
                                previewKeycap(title: letter, hint: swipeUpEnabled ? hint : nil, isFunction: false)
                            }
                        }
                        HStack(spacing: 5) {
                            previewKeycap(title: "⇧", hint: nil, isFunction: true, width: 34)
                            ForEach(row1Keys, id: \.0) { letter, hint in
                                previewKeycap(title: letter, hint: swipeUpEnabled ? hint : nil, isFunction: false)
                            }
                            previewKeycap(title: "⌫", hint: nil, isFunction: true, width: 34)
                        }
                    }

                    if glideEnabled {
                        Canvas { ctx, size in
                            var path = Path()
                            path.move(to: CGPoint(x: size.width * 0.22, y: size.height * 0.25))
                            path.addQuadCurve(
                                to: CGPoint(x: size.width * 0.56, y: size.height * 0.72),
                                control: CGPoint(x: size.width * 0.40, y: size.height * 0.16)
                            )
                            path.addQuadCurve(
                                to: CGPoint(x: size.width * 0.80, y: size.height * 0.28),
                                control: CGPoint(x: size.width * 0.72, y: size.height * 0.76)
                            )
                            ctx.stroke(
                                path,
                                with: .color(Color.accentColor.opacity(0.75)),
                                style: StrokeStyle(lineWidth: 4.5, lineCap: .round, lineJoin: .round)
                            )
                        }
                        .allowsHitTesting(false)
                    }
                }

                HStack {
                    Spacer()
                    Text(isClear ? "通透液态玻璃 · 轻盈透景" : "标准液态玻璃 · 清晰高对比")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 2)
                        .background(.thinMaterial, in: Capsule())
                }
            }
            .padding(10)
            .background(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .fill(isClear ? AnyShapeStyle(.ultraThinMaterial) : AnyShapeStyle(.regularMaterial))
                    .opacity(isClear ? 0.65 : 0.88)
            )
            .padding(.horizontal, 6)
            .padding(.top, 28)
            .padding(.bottom, 6)
        }
        .frame(height: 170)
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .animation(.easeInOut(duration: 0.2), value: glassStyle)
    }

    @ViewBuilder
    private func previewKeycap(title: String, hint: String?, isFunction: Bool, width: CGFloat? = nil) -> some View {
        ZStack(alignment: .topTrailing) {
            RoundedRectangle(cornerRadius: 7, style: .continuous)
                .fill(isFunction ? functionFill : letterFill)
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .strokeBorder(isFunction ? functionBorder : letterBorder, lineWidth: 0.6)
                )
                .shadow(color: .black.opacity(isDark ? 0.20 : 0.10), radius: 0.8, x: 0, y: 1)

            Text(title)
                .font(.system(size: isFunction ? 12 : 16, weight: isFunction ? .medium : .regular))
                .foregroundStyle(.primary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)

            if let hint {
                Text(hint)
                    .font(.system(size: 8, weight: .semibold))
                    .foregroundStyle(.secondary)
                    .padding(.top, 2)
                    .padding(.trailing, 3)
            }
        }
        .frame(maxWidth: width ?? .infinity)
        .frame(width: width, height: 34)
    }
}

private struct PinyinSettingsView: View {
    @EnvironmentObject private var appState: AppState

    var body: some View {
        List {
            Section("基础") {
                Stepper(value: $appState.imeConfig.page_size, in: 1...9) {
                    HStack {
                        Text("每页候选词")
                        Spacer()
                        Text("\(appState.imeConfig.page_size)")
                            .foregroundStyle(.secondary)
                    }
                }
                Toggle("自动造词", isOn: $appState.imeConfig.auto_word_formation)
                Toggle("上下文预测", isOn: $appState.imeConfig.contextual_prediction)
                Toggle("Shift 上屏拼音", isOn: $appState.imeConfig.shift_commit_raw_preedit)
            }

            Section("中英混输") {
                Toggle("中英混输", isOn: $appState.imeConfig.mixed_en.enabled)
                if appState.imeConfig.mixed_en.enabled {
                    Toggle("非拼音英文置顶", isOn: $appState.imeConfig.mixed_en.auto_promote_non_pinyin)
                    Toggle("大写字母行内英文", isOn: $appState.imeConfig.mixed_en.inline_capital_english)
                    Toggle("中英文自动空格", isOn: $appState.imeConfig.mixed_en.auto_space_between_zh_en)
                    Toggle("英文后半角标点", isOn: $appState.imeConfig.mixed_en.english_punct_after_inline_en)
                }
            }

            Section("标点与翻页") {
                Toggle("中文全角标点", isOn: $appState.imeConfig.punctuation.chinese_punctuation)
                Toggle("引号括号自动配对", isOn: $appState.imeConfig.punctuation.auto_pair_quotes_and_brackets)
                Toggle("数字后半角标点", isOn: $appState.imeConfig.punctuation.smart_digit_halfwidth)
                Toggle("逗号句号翻页", isOn: $appState.imeConfig.punctuation.comma_period_paging)
            }
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("拼音与标点")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct FuzzyPinyinSettingsView: View {
    @EnvironmentObject private var appState: AppState

    var body: some View {
        List {
            Section {
                Toggle("启用模糊音", isOn: $appState.imeConfig.fuzzy.enabled)
                if appState.imeConfig.fuzzy.enabled {
                    Button {
                        appState.applySouthernFuzzyPreset()
                    } label: {
                        Label("应用南方常用预设", systemImage: "wand.and.stars")
                    }
                }
            }

            if appState.imeConfig.fuzzy.enabled {
                Section("声母") {
                    Toggle("z / zh", isOn: $appState.imeConfig.fuzzy.z_zh)
                    Toggle("c / ch", isOn: $appState.imeConfig.fuzzy.c_ch)
                    Toggle("s / sh", isOn: $appState.imeConfig.fuzzy.s_sh)
                    Toggle("l / n", isOn: $appState.imeConfig.fuzzy.l_n)
                    Toggle("f / h", isOn: $appState.imeConfig.fuzzy.f_h)
                    Toggle("r / l", isOn: $appState.imeConfig.fuzzy.r_l)
                    Toggle("k / g", isOn: $appState.imeConfig.fuzzy.k_g)
                }

                Section("韵母") {
                    Toggle("an / ang", isOn: $appState.imeConfig.fuzzy.an_ang)
                    Toggle("en / eng", isOn: $appState.imeConfig.fuzzy.en_eng)
                    Toggle("in / ing", isOn: $appState.imeConfig.fuzzy.in_ing)
                    Toggle("ian / iang", isOn: $appState.imeConfig.fuzzy.ian_iang)
                    Toggle("uan / uang", isOn: $appState.imeConfig.fuzzy.uan_uang)
                    Toggle("u / ü(v)", isOn: $appState.imeConfig.fuzzy.u_v)
                }
            }
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("模糊音")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct DictPacksSettingsView: View {
    @EnvironmentObject private var appState: AppState
    @State private var showCustomURL = false

    var body: some View {
        List {
            Section("已安装词库") {
                if appState.installedDictPacks.isEmpty {
                    Text("暂无扩展词库")
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(appState.installedDictPacks) { entry in
                        VStack(alignment: .leading, spacing: 6) {
                            Toggle(isOn: Binding(
                                get: { entry.record.enabled },
                                set: { appState.toggleDictPack(id: entry.record.id, enabled: $0) }
                            )) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(entry.record.name)
                                    Text("\(entry.source.badgeLabel) · v\(entry.record.version) · \(entry.record.entry_count) 词")
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            if entry.source == .builtinUpdated {
                                Button("恢复内置版本") {
                                    appState.resetDictPackToBuiltin(id: entry.record.id)
                                }
                                .font(.caption)
                            }
                        }
                        .padding(.vertical, 2)
                    }
                }
            }

            Section {
                Button {
                    Task { await appState.syncDictPacks(force: true) }
                } label: {
                    HStack {
                        Text(appState.isSyncingDicts ? "正在更新词库..." : "检查词库更新")
                        Spacer()
                        if appState.isSyncingDicts {
                            ProgressView()
                        }
                    }
                }
                .disabled(appState.isSyncingDicts)

                Toggle("自动更新词库", isOn: $appState.appSettings.auto_update_dicts)

                DisclosureGroup("自定义词库源", isExpanded: $showCustomURL) {
                    TextField("清单 URL（留空使用默认源）", text: Binding(
                        get: { appState.appSettings.dict_manifest_url ?? "" },
                        set: { appState.appSettings.dict_manifest_url = $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
                    ))
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                }
            } footer: {
                Text(appState.dictSyncStatusText)
            }
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("扩展词库")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct SoftwareUpdatesView: View {
    @EnvironmentObject private var appState: AppState
    @Environment(\.openURL) private var openURL
    @State private var showAdvanced = false

    var body: some View {
        List {
            Section {
                HStack {
                    Text("当前版本")
                    Spacer()
                    Text("v\(TactAppGroup.appVersion)")
                        .foregroundStyle(.secondary)
                }
                Text(appState.updateStatusText)
                    .font(.subheadline)
                if !appState.updateNotesText.isEmpty {
                    Text(appState.updateNotesText)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }

            Section {
                Button {
                    Task { await appState.checkForUpdates() }
                } label: {
                    HStack {
                        Text(appState.isCheckingUpdate ? "正在检查..." : "检查更新")
                        Spacer()
                        if appState.isCheckingUpdate {
                            ProgressView()
                        }
                    }
                }
                .disabled(appState.isCheckingUpdate)

                if let manifest = appState.availableManifest,
                   let url = URL(string: manifest.installer_url) {
                    Button("前往下载页面") {
                        openURL(url)
                    }
                }

                Toggle("启动时自动检查", isOn: $appState.appSettings.auto_check_updates)

                DisclosureGroup("自定义更新源", isExpanded: $showAdvanced) {
                    TextField("GitHub 仓库", text: $appState.appSettings.github_repo)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                    TextField("清单 URL（可选）", text: Binding(
                        get: { appState.appSettings.update_manifest_url ?? "" },
                        set: { appState.appSettings.update_manifest_url = $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
                    ))
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                }
            } footer: {
                Text(appState.updateShaText)
                    .font(.caption2.monospaced())
            }
        }
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("软件更新")
        .navigationBarTitleDisplayMode(.inline)
    }
}
