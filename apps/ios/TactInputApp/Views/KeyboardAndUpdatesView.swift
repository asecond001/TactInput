import SwiftUI
import UIKit

struct KeyboardAndUpdatesView: View {
    @EnvironmentObject private var appState: AppState

    private var glassStyle: KeyboardGlassStyle {
        appState.gestureSettings.glassStyle
    }

    private var enabledDictCount: Int {
        appState.installedDictPacks.filter(\.record.enabled).count
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                TactGlassContainer(spacing: 16) {
                    VStack(alignment: .leading, spacing: 16) {
                        settingsHeroCard
                        keyboardFeedbackCard
                        inputLexiconCard
                        appearanceThemeCard
                        aboutCard
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                }
            }
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("设置")
            .navigationBarTitleDisplayMode(.large)
        }
        .onChange(of: appState.gestureSettings) { _, _ in
            appState.saveGestureSettings()
        }
        .onChange(of: appState.gestureSettings.hapticStrength) { _, newValue in
            guard !appState.consumeSuppressedHapticPreview(for: newValue) else { return }
            if appState.gestureSettings.hapticFeedbackEnabled {
                triggerHapticPreview(newValue)
            }
        }
        .onChange(of: appState.imeConfig) { _, _ in
            appState.saveImeConfig()
        }
        .onChange(of: appState.appSettings.app_theme) { _, _ in
            appState.saveAppSettings()
        }
        .onChange(of: appState.appSettings.auto_update_dicts) { _, _ in
            appState.saveAppSettings()
        }
        .onChange(of: appState.appSettings.dict_manifest_url) { _, _ in
            appState.saveAppSettings()
        }
    }

    private var settingsHeroCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                Image("BrandIcon")
                    .resizable()
                    .scaledToFit()
                    .frame(width: 46, height: 46)
                    .clipShape(RoundedRectangle(cornerRadius: 13, style: .continuous))

                VStack(alignment: .leading, spacing: 3) {
                    Text("TactInput 偏好设置")
                        .font(.headline.weight(.bold))
                    Text("豆包风格纯离线 26 键 · 零网络隔离")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }

                Spacer()

                Text("v\(TactAppGroup.appVersion)")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.tint)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .tactLiquidGlassPill(style: glassStyle, tint: Color.accentColor.opacity(0.25), interactive: false)
            }

            TactGlassContainer(spacing: 6) {
                HStack(spacing: 6) {
                    heroTagPill(icon: "checkmark.shield.fill", text: "纯离线内核", tint: .green)
                    heroTagPill(icon: "character.book.closed.fill", text: appState.imeConfig.chinese_script.shortLabel, tint: .blue)
                    heroTagPill(icon: "sparkles", text: glassStyle.label, tint: .purple)
                    Spacer(minLength: 0)
                }
            }
        }
        .padding(14)
        .tactLiquidGlassCard(cornerRadius: 24, style: glassStyle, tint: Color.accentColor.opacity(0.10), interactive: false)
    }

    private func heroTagPill(icon: String, text: String, tint: Color) -> some View {
        HStack(spacing: 4) {
            Image(systemName: icon)
                .font(.caption2.weight(.semibold))
            Text(text)
                .font(.caption2.weight(.semibold))
                .lineLimit(1)
                .minimumScaleFactor(0.75)
        }
        .foregroundStyle(tint)
        .padding(.horizontal, 8)
        .padding(.vertical, 5)
        .tactLiquidGlassPill(style: glassStyle, tint: tint.opacity(0.20), interactive: false)
    }

    private var keyboardFeedbackCard: some View {
        LiquidGlassSettingsCard(
            title: "键盘与反馈",
            footer: "按键振动、独立音效与快捷跳转需在系统键盘设置开启「允许完全访问」",
            style: glassStyle
        ) {
            settingsToggleRow(
                icon: "iphone.radiowaves.left.and.right",
                tint: .blue,
                title: "按键振动",
                isOn: $appState.gestureSettings.hapticFeedbackEnabled
            )

            if appState.gestureSettings.hapticFeedbackEnabled {
                LiquidGlassRowDivider()
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Text("振动档位")
                            .font(.subheadline.weight(.medium))
                        Spacer()
                        Button {
                            triggerHapticPreview(appState.gestureSettings.hapticStrength)
                        } label: {
                            Label("试按 · \(appState.gestureSettings.hapticStrength.label)", systemImage: "hand.tap")
                                .font(.caption.weight(.semibold))
                        }
                        .tactGlassButton()
                    }

                    LiquidGlassSegmentedPills(
                        options: KeyboardHapticStrength.allCases.map { ($0, $0.label) },
                        selection: $appState.gestureSettings.hapticStrength,
                        style: glassStyle
                    )
                }
                .padding(.vertical, 10)
            }

            LiquidGlassRowDivider()
            settingsToggleRow(
                icon: "speaker.wave.2.fill",
                tint: .orange,
                title: "按键音效",
                isOn: $appState.gestureSettings.soundFeedbackEnabled
            )

            LiquidGlassRowDivider()
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 10) {
                    LiquidGlassSettingsIconBadge(systemName: "character.cursor.ibeam", tint: .purple, style: glassStyle)
                    Text("拼音显示位置")
                        .font(.body)
                }
                LiquidGlassSegmentedPills(
                    options: PinyinDisplayMode.allCases.map { ($0, $0.label) },
                    selection: $appState.gestureSettings.pinyinDisplayMode,
                    style: glassStyle
                )
            }
            .padding(.vertical, 10)

            LiquidGlassRowDivider()
            NavigationLink {
                ToolbarCustomizationView()
            } label: {
                settingsNavRowContent(
                    icon: "square.grid.2x2",
                    tint: .teal,
                    title: "工具栏自定义",
                    value: "\(appState.gestureSettings.toolbarActions.count) 项"
                )
            }
            .buttonStyle(.plain)

            LiquidGlassRowDivider()
            NavigationLink {
                GestureAppearanceSettingsView()
            } label: {
                settingsNavRowContent(
                    icon: "hand.draw.fill",
                    tint: .indigo,
                    title: "手势与布局预览",
                    value: appState.gestureSettings.gestureInputMode.label
                )
            }
            .buttonStyle(.plain)
        }
    }

    private var inputLexiconCard: some View {
        LiquidGlassSettingsCard(
            title: "输入与词库",
            footer: "简繁输出模式实时同步 PC v0.8.2 词组级简繁消歧引擎",
            style: glassStyle
        ) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 10) {
                    LiquidGlassSettingsIconBadge(systemName: "character.book.closed.fill", tint: .blue, style: glassStyle)
                    Text("简繁输出模式")
                        .font(.body)
                    Spacer()
                    Text(appState.imeConfig.chinese_script.shortLabel)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .tactLiquidGlassPill(style: glassStyle, tint: nil, interactive: false)
                }
                LiquidGlassSegmentedPills(
                    options: ChineseScriptMode.allCases.map { ($0, $0.label) },
                    selection: $appState.imeConfig.chinese_script,
                    style: glassStyle
                )
            }
            .padding(.vertical, 10)

            LiquidGlassRowDivider()
            NavigationLink {
                PinyinSettingsView()
            } label: {
                settingsNavRowContent(
                    icon: "textformat.abc",
                    tint: .cyan,
                    title: "拼音与标点",
                    value: appState.imeConfig.mixed_en.enabled ? "中英混输" : "纯拼音"
                )
            }
            .buttonStyle(.plain)

            LiquidGlassRowDivider()
            NavigationLink {
                FuzzyPinyinSettingsView()
            } label: {
                settingsNavRowContent(
                    icon: "sparkles",
                    tint: .mint,
                    title: "模糊音",
                    value: appState.imeConfig.fuzzy.enabled ? "已开启" : "关闭"
                )
            }
            .buttonStyle(.plain)

            LiquidGlassRowDivider()
            NavigationLink {
                DictPacksSettingsView()
            } label: {
                settingsNavRowContent(
                    icon: "books.vertical.fill",
                    tint: .pink,
                    title: "扩展词库",
                    value: "\(enabledDictCount)/\(appState.installedDictPacks.count)"
                )
            }
            .buttonStyle(.plain)
        }
    }

    private var appearanceThemeCard: some View {
        LiquidGlassSettingsCard(
            title: "界面液态玻璃与主题",
            footer: "液态玻璃材质作用于设置界面卡片、药丸与控件；键盘保持纯正豆包哑光手感",
            style: glassStyle
        ) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 10) {
                    LiquidGlassSettingsIconBadge(systemName: "drop.halffull", tint: .purple, style: glassStyle)
                    Text("设置液态玻璃质感")
                        .font(.body)
                }
                LiquidGlassSegmentedPills(
                    options: KeyboardGlassStyle.allCases.map { ($0, $0.label) },
                    selection: $appState.gestureSettings.glassStyle,
                    style: glassStyle
                )
            }
            .padding(.vertical, 10)

            LiquidGlassRowDivider()
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 10) {
                    LiquidGlassSettingsIconBadge(systemName: "circle.lefthalf.filled", tint: .orange, style: glassStyle)
                    Text("应用主题模式")
                        .font(.body)
                }
                LiquidGlassSegmentedPills(
                    options: AppThemeMode.allCases.map { ($0, $0.label) },
                    selection: $appState.appSettings.app_theme,
                    style: glassStyle
                )
            }
            .padding(.vertical, 10)
        }
    }

    private var aboutCard: some View {
        LiquidGlassSettingsCard(title: "关于", style: glassStyle) {
            infoRow(icon: "tag.fill", tint: .blue, title: "当前版本", value: "v\(TactAppGroup.appVersion)")
            LiquidGlassRowDivider()
            infoRow(icon: "lock.shield.fill", tint: .green, title: "输入内核", value: "纯离线 · 零网络权限")
            LiquidGlassRowDivider()
            infoRow(icon: "keyboard.badge.ellipsis", tint: .indigo, title: "键盘布局", value: "豆包风格 26 键")
            LiquidGlassRowDivider()
            infoRow(icon: "airplane.circle.fill", tint: .teal, title: "分发渠道", value: "TestFlight / App Store")
        }
    }

    private func settingsToggleRow(
        icon: String,
        tint: Color,
        title: String,
        isOn: Binding<Bool>
    ) -> some View {
        Toggle(isOn: isOn) {
            HStack(spacing: 10) {
                LiquidGlassSettingsIconBadge(systemName: icon, tint: tint, style: glassStyle)
                Text(title)
                    .font(.body)
            }
        }
        .padding(.vertical, 9)
    }

    private func settingsNavRowContent(
        icon: String,
        tint: Color,
        title: String,
        value: String
    ) -> some View {
        HStack(spacing: 10) {
            LiquidGlassSettingsIconBadge(systemName: icon, tint: tint, style: glassStyle)
            Text(title)
                .font(.body)
                .foregroundStyle(.primary)
            Spacer()
            Text(value)
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 9)
                .padding(.vertical, 4)
                .tactLiquidGlassPill(style: glassStyle, tint: nil, interactive: false)
            Image(systemName: "chevron.right")
                .font(.caption.weight(.semibold))
                .foregroundStyle(.tertiary)
        }
        .padding(.vertical, 9)
        .contentShape(Rectangle())
    }

    private func infoRow(icon: String, tint: Color, title: String, value: String) -> some View {
        HStack(spacing: 10) {
            LiquidGlassSettingsIconBadge(systemName: icon, tint: tint, style: glassStyle)
            Text(title)
                .font(.body)
            Spacer()
            Text(value)
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        .padding(.vertical, 9)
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

    private var glassStyle: KeyboardGlassStyle {
        appState.gestureSettings.glassStyle
    }

    private var availableActions: [KeyboardToolbarAction] {
        let selected = Set(appState.gestureSettings.toolbarActions)
        return KeyboardToolbarAction.allCases.filter { !selected.contains($0) }
    }

    var body: some View {
        List {
            Section("豆包风格扁平工具栏预览") {
                HStack(spacing: 6) {
                    previewIcon("square.grid.2x2")
                    ForEach(appState.gestureSettings.toolbarActions) { action in
                        switch action {
                        case .languageToggle:
                            Text("中")
                                .font(.system(size: 12.5, weight: .semibold))
                                .frame(width: 24, height: 24)
                        case .scriptToggle:
                            Text(appState.imeConfig.chinese_script.compactGlyph)
                                .font(.system(size: 12.5, weight: .semibold))
                                .frame(width: 24, height: 24)
                        default:
                            previewIcon(action.symbolName)
                        }
                    }
                    Spacer(minLength: 4)
                    previewIcon("keyboard.chevron.compact.down")
                }
                .padding(.vertical, 6)
                .listRowBackground(glassListRowBackground)
            }

            Section("已显示（最多 \(KeyboardToolbarAction.maxToolbarActions) 项，可拖动排序）") {
                ForEach(appState.gestureSettings.toolbarActions) { action in
                    HStack(spacing: 12) {
                        LiquidGlassSettingsIconBadge(systemName: action.symbolName, tint: .blue, style: glassStyle)
                        Text(action.title)
                        Spacer()
                        Button(role: .destructive) {
                            removeAction(action)
                        } label: {
                            Image(systemName: "minus.circle.fill")
                        }
                        .buttonStyle(.borderless)
                    }
                    .listRowBackground(glassListRowBackground)
                }
                .onMove(perform: moveActions)
            }

            if !availableActions.isEmpty {
                Section("可添加") {
                    ForEach(availableActions) { action in
                        HStack(spacing: 12) {
                            LiquidGlassSettingsIconBadge(systemName: action.symbolName, tint: .secondary, style: glassStyle)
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
                        .listRowBackground(glassListRowBackground)
                    }
                }
            }

            Section {
                Button {
                    appState.gestureSettings.toolbarActions = KeyboardToolbarAction.defaultActions
                } label: {
                    Label("恢复默认工具栏", systemImage: "arrow.counterclockwise")
                        .frame(maxWidth: .infinity)
                }
                .tactGlassButton()
                .listRowBackground(Color.clear)
            }
        }
        .environment(\.editMode, .constant(.active))
        .listStyle(.insetGrouped)
        .scrollContentBackground(.hidden)
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("工具栏自定义")
        .navigationBarTitleDisplayMode(.inline)
    }

    private var glassListRowBackground: some View {
        Rectangle()
            .fill(glassStyle == .clear ? AnyShapeStyle(.ultraThinMaterial) : AnyShapeStyle(.regularMaterial))
    }

    private func previewIcon(_ systemName: String) -> some View {
        Image(systemName: systemName)
            .font(.system(size: 14.5, weight: .regular))
            .foregroundStyle(.primary)
            .frame(width: 24, height: 24)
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

    private var glassStyle: KeyboardGlassStyle {
        appState.gestureSettings.glassStyle
    }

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
        ScrollView {
            TactGlassContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    LiquidGlassSettingsCard(title: "豆包风格键盘实时预览", style: glassStyle) {
                        DoubaoKeyboardPreviewCard(
                            swipeUpEnabled: appState.gestureSettings.swipeUpSymbolEnabled,
                            glideEnabled: appState.gestureSettings.glideTypingEnabled
                        )
                        .padding(.vertical, 8)
                    }

                    LiquidGlassSettingsCard(
                        title: "滑动手势",
                        footer: "上滑输入符号与滑动输入互斥，开启其一会自动关闭另一项；上滑后左右滑动可选符号变体",
                        style: glassStyle
                    ) {
                        Toggle(isOn: swipeUpSymbolBinding) {
                            HStack(spacing: 10) {
                                LiquidGlassSettingsIconBadge(systemName: "arrow.up.square.fill", tint: .blue, style: glassStyle)
                                Text("上滑输入符号")
                            }
                        }
                        .padding(.vertical, 9)

                        LiquidGlassRowDivider()
                        Toggle(isOn: glideTypingBinding) {
                            HStack(spacing: 10) {
                                LiquidGlassSettingsIconBadge(systemName: "scribble.variable", tint: .purple, style: glassStyle)
                                Text("滑动输入")
                            }
                        }
                        .padding(.vertical, 9)

                        LiquidGlassRowDivider()
                        Toggle(isOn: $appState.gestureSettings.cursorMoveEnabled) {
                            HStack(spacing: 10) {
                                LiquidGlassSettingsIconBadge(systemName: "arrow.left.and.right", tint: .teal, style: glassStyle)
                                Text("滑动移动光标")
                            }
                        }
                        .padding(.vertical, 9)

                        if appState.gestureSettings.cursorMoveEnabled {
                            LiquidGlassRowDivider()
                            Toggle(isOn: $appState.gestureSettings.cursorFullKeyboard) {
                                HStack(spacing: 10) {
                                    LiquidGlassSettingsIconBadge(systemName: "rectangle.compress.vertical", tint: .indigo, style: glassStyle)
                                    Text("全键盘移动光标")
                                }
                            }
                            .padding(.vertical, 9)
                        }
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
            }
        }
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("手势与布局预览")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct DoubaoKeyboardPreviewCard: View {
    @Environment(\.colorScheme) private var colorScheme
    let swipeUpEnabled: Bool
    let glideEnabled: Bool

    private let row0Keys: [(String, String)] = [("q", "1"), ("w", "2"), ("e", "3"), ("r", "4"), ("t", "5"), ("y", "6")]
    private let row1Keys: [(String, String)] = [("a", "@"), ("s", "#"), ("d", "$"), ("f", "%"), ("g", "&")]

    private var isDark: Bool { colorScheme == .dark }

    private var trayFill: Color {
        isDark
            ? Color(red: 0.141, green: 0.149, blue: 0.165)
            : Color(red: 0.914, green: 0.925, blue: 0.945)
    }

    private var letterFill: Color {
        isDark
            ? Color(red: 0.314, green: 0.325, blue: 0.349)
            : Color.white
    }

    private var functionFill: Color {
        isDark
            ? Color(red: 0.204, green: 0.212, blue: 0.231)
            : Color(red: 0.702, green: 0.733, blue: 0.784).opacity(0.92)
    }

    private var doubaoBlue: Color {
        isDark
            ? Color(red: 0.231, green: 0.510, blue: 0.965)
            : Color(red: 0.141, green: 0.408, blue: 0.949)
    }

    var body: some View {
        VStack(spacing: 6) {
            // Flat borderless Doubao candidate strip
            HStack(spacing: 14) {
                Text("你好")
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundStyle(doubaoBlue)
                Text("拟好")
                    .font(.system(size: 13.5))
                    .foregroundStyle(.primary)
                Text("霓虹")
                    .font(.system(size: 13.5))
                    .foregroundStyle(.primary)
                Spacer()
                Image(systemName: "chevron.down")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.secondary)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .overlay(alignment: .bottom) {
                Divider().opacity(0.35)
            }

            // Key rows + bottom Doubao row
            ZStack {
                VStack(spacing: 6) {
                    HStack(spacing: 4.5) {
                        ForEach(row0Keys, id: \.0) { letter, hint in
                            previewKeycap(title: letter, hint: swipeUpEnabled ? hint : nil, style: .letter)
                        }
                    }
                    HStack(spacing: 4.5) {
                        previewKeycap(title: "⇧", hint: nil, style: .function, width: 32)
                        ForEach(row1Keys, id: \.0) { letter, hint in
                            previewKeycap(title: letter, hint: swipeUpEnabled ? hint : nil, style: .letter)
                        }
                        previewKeycap(title: "⌫", hint: nil, style: .function, width: 32)
                    }
                    HStack(spacing: 4.5) {
                        previewKeycap(title: "123", hint: nil, style: .function, width: 34)
                        previewKeycap(title: "中/英", hint: nil, style: .function, width: 38)
                        previewKeycap(title: "，", hint: nil, style: .letter, width: 26)
                        previewKeycap(title: "空格", hint: nil, style: .space)
                        previewKeycap(title: "。", hint: nil, style: .letter, width: 26)
                        previewKeycap(title: "发送", hint: nil, style: .prominent, width: 46)
                    }
                }

                if glideEnabled {
                    Canvas { ctx, size in
                        var path = Path()
                        path.move(to: CGPoint(x: size.width * 0.22, y: size.height * 0.16))
                        path.addQuadCurve(
                            to: CGPoint(x: size.width * 0.56, y: size.height * 0.48),
                            control: CGPoint(x: size.width * 0.40, y: size.height * 0.10)
                        )
                        path.addQuadCurve(
                            to: CGPoint(x: size.width * 0.80, y: size.height * 0.20),
                            control: CGPoint(x: size.width * 0.72, y: size.height * 0.50)
                        )
                        ctx.stroke(
                            path,
                            with: .color(doubaoBlue.opacity(0.78)),
                            style: StrokeStyle(lineWidth: 4.0, lineCap: .round, lineJoin: .round)
                        )
                    }
                    .allowsHitTesting(false)
                }
            }
        }
        .padding(10)
        .background(trayFill, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private enum KeyPreviewStyle {
        case letter
        case function
        case space
        case prominent
    }

    @ViewBuilder
    private func previewKeycap(title: String, hint: String?, style: KeyPreviewStyle, width: CGFloat? = nil) -> some View {
        let fill: Color = switch style {
        case .letter, .space: letterFill
        case .function: functionFill
        case .prominent: doubaoBlue
        }
        let fg: Color = switch style {
        case .prominent: .white
        case .space: .secondary
        case .letter, .function: .primary
        }
        ZStack(alignment: .top) {
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .fill(fill)
                .shadow(color: .black.opacity(isDark ? 0.45 : 0.24), radius: 0, x: 0, y: 1)

            Text(title)
                .font(.system(size: style == .letter ? 15 : 11, weight: style == .prominent ? .semibold : .regular))
                .foregroundStyle(fg)
                .offset(y: hint != nil ? 2 : 0)
                .frame(maxWidth: .infinity, maxHeight: .infinity)

            if let hint {
                Text(hint)
                    .font(.system(size: 7.5, weight: .medium))
                    .foregroundStyle(.tertiary)
                    .padding(.top, 1.5)
            }
        }
        .frame(maxWidth: width ?? .infinity)
        .frame(width: width, height: 30)
    }
}

private struct PinyinSettingsView: View {
    @EnvironmentObject private var appState: AppState

    private var glassStyle: KeyboardGlassStyle {
        appState.gestureSettings.glassStyle
    }

    var body: some View {
        ScrollView {
            TactGlassContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    LiquidGlassSettingsCard(title: "基础", style: glassStyle) {
                        Toggle(isOn: $appState.imeConfig.auto_word_formation) {
                            HStack(spacing: 10) {
                                LiquidGlassSettingsIconBadge(systemName: "wand.and.stars.inverse", tint: .blue, style: glassStyle)
                                Text("自动造词")
                            }
                        }
                        .padding(.vertical, 9)

                        LiquidGlassRowDivider()
                        Toggle(isOn: $appState.imeConfig.contextual_prediction) {
                            HStack(spacing: 10) {
                                LiquidGlassSettingsIconBadge(systemName: "text.bubble.fill", tint: .teal, style: glassStyle)
                                Text("上下文预测")
                            }
                        }
                        .padding(.vertical, 9)
                    }

                    LiquidGlassSettingsCard(title: "中英混输", style: glassStyle) {
                        Toggle(isOn: $appState.imeConfig.mixed_en.enabled) {
                            HStack(spacing: 10) {
                                LiquidGlassSettingsIconBadge(systemName: "a.magnify", tint: .indigo, style: glassStyle)
                                Text("启用中英混输")
                            }
                        }
                        .padding(.vertical, 9)

                        if appState.imeConfig.mixed_en.enabled {
                            LiquidGlassRowDivider()
                            Toggle("非拼音英文置顶", isOn: $appState.imeConfig.mixed_en.auto_promote_non_pinyin)
                                .padding(.vertical, 9)
                            LiquidGlassRowDivider()
                            Toggle("大写字母行内英文", isOn: $appState.imeConfig.mixed_en.inline_capital_english)
                                .padding(.vertical, 9)
                            LiquidGlassRowDivider()
                            Toggle("中英文自动空格", isOn: $appState.imeConfig.mixed_en.auto_space_between_zh_en)
                                .padding(.vertical, 9)
                            LiquidGlassRowDivider()
                            Toggle("英文后半角标点", isOn: $appState.imeConfig.mixed_en.english_punct_after_inline_en)
                                .padding(.vertical, 9)
                        }
                    }

                    LiquidGlassSettingsCard(title: "标点符号", style: glassStyle) {
                        Toggle("中文全角标点", isOn: $appState.imeConfig.punctuation.chinese_punctuation)
                            .padding(.vertical, 9)
                        LiquidGlassRowDivider()
                        Toggle("引号括号自动配对", isOn: $appState.imeConfig.punctuation.auto_pair_quotes_and_brackets)
                            .padding(.vertical, 9)
                        LiquidGlassRowDivider()
                        Toggle("数字后半角标点", isOn: $appState.imeConfig.punctuation.smart_digit_halfwidth)
                            .padding(.vertical, 9)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
            }
        }
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("拼音与标点")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct FuzzyPinyinSettingsView: View {
    @EnvironmentObject private var appState: AppState

    private var glassStyle: KeyboardGlassStyle {
        appState.gestureSettings.glassStyle
    }

    var body: some View {
        ScrollView {
            TactGlassContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    LiquidGlassSettingsCard(style: glassStyle) {
                        Toggle(isOn: $appState.imeConfig.fuzzy.enabled) {
                            HStack(spacing: 10) {
                                LiquidGlassSettingsIconBadge(systemName: "sparkles", tint: .mint, style: glassStyle)
                                Text("启用模糊音")
                            }
                        }
                        .padding(.vertical, 9)

                        if appState.imeConfig.fuzzy.enabled {
                            LiquidGlassRowDivider()
                            Button {
                                appState.applySouthernFuzzyPreset()
                            } label: {
                                Label("应用南方常用预设", systemImage: "wand.and.stars")
                                    .frame(maxWidth: .infinity)
                            }
                            .tactGlassButton()
                            .padding(.vertical, 10)
                        }
                    }

                    if appState.imeConfig.fuzzy.enabled {
                        LiquidGlassSettingsCard(title: "声母", style: glassStyle) {
                            Toggle("z / zh", isOn: $appState.imeConfig.fuzzy.z_zh).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("c / ch", isOn: $appState.imeConfig.fuzzy.c_ch).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("s / sh", isOn: $appState.imeConfig.fuzzy.s_sh).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("l / n", isOn: $appState.imeConfig.fuzzy.l_n).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("f / h", isOn: $appState.imeConfig.fuzzy.f_h).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("r / l", isOn: $appState.imeConfig.fuzzy.r_l).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("k / g", isOn: $appState.imeConfig.fuzzy.k_g).padding(.vertical, 8)
                        }

                        LiquidGlassSettingsCard(title: "韵母", style: glassStyle) {
                            Toggle("an / ang", isOn: $appState.imeConfig.fuzzy.an_ang).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("en / eng", isOn: $appState.imeConfig.fuzzy.en_eng).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("in / ing", isOn: $appState.imeConfig.fuzzy.in_ing).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("ian / iang", isOn: $appState.imeConfig.fuzzy.ian_iang).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("uan / uang", isOn: $appState.imeConfig.fuzzy.uan_uang).padding(.vertical, 8)
                            LiquidGlassRowDivider()
                            Toggle("u / ü(v)", isOn: $appState.imeConfig.fuzzy.u_v).padding(.vertical, 8)
                        }
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
            }
        }
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("模糊音")
        .navigationBarTitleDisplayMode(.inline)
    }
}

private struct DictPacksSettingsView: View {
    @EnvironmentObject private var appState: AppState
    @State private var showCustomURL = false

    private var glassStyle: KeyboardGlassStyle {
        appState.gestureSettings.glassStyle
    }

    var body: some View {
        ScrollView {
            TactGlassContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    LiquidGlassSettingsCard(title: "已安装词库", style: glassStyle) {
                        if appState.installedDictPacks.isEmpty {
                            Text("暂无扩展词库")
                                .foregroundStyle(.secondary)
                                .padding(.vertical, 12)
                        } else {
                            ForEach(Array(appState.installedDictPacks.enumerated()), id: \.element.id) { idx, entry in
                                if idx > 0 {
                                    LiquidGlassRowDivider()
                                }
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
                                        .tactGlassButton()
                                    }
                                }
                                .padding(.vertical, 8)
                            }
                        }
                    }

                    LiquidGlassSettingsCard(
                        title: "词库同步",
                        footer: appState.dictSyncStatusText,
                        style: glassStyle
                    ) {
                        Button {
                            Task { await appState.syncDictPacks(force: true) }
                        } label: {
                            HStack {
                                Text(appState.isSyncingDicts ? "正在更新词库..." : "检查词库更新")
                                Spacer()
                                if appState.isSyncingDicts {
                                    ProgressView()
                                } else {
                                    Image(systemName: "arrow.triangle.2.circlepath")
                                }
                            }
                            .frame(maxWidth: .infinity)
                        }
                        .tactGlassButton(prominent: true)
                        .disabled(appState.isSyncingDicts)
                        .padding(.vertical, 8)

                        LiquidGlassRowDivider()
                        Toggle("自动更新词库", isOn: $appState.appSettings.auto_update_dicts)
                            .padding(.vertical, 9)

                        LiquidGlassRowDivider()
                        DisclosureGroup("自定义词库源", isExpanded: $showCustomURL) {
                            TextField("清单 URL（留空使用默认源）", text: Binding(
                                get: { appState.appSettings.dict_manifest_url ?? "" },
                                set: { appState.appSettings.dict_manifest_url = $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
                            ))
                            .keyboardType(.URL)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .padding(.vertical, 6)
                        }
                        .padding(.vertical, 8)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 12)
            }
        }
        .background(LiquidGlassCanvasBackground())
        .navigationTitle("扩展词库")
        .navigationBarTitleDisplayMode(.inline)
    }
}
