import Foundation

/// Network routing strategy matching PC `apps/windows-app/src/config.rs::RoutingMode`.
public enum RoutingMode: String, Codable, CaseIterable, Sendable {
    case lanFirst = "lan-first"
    case lanOnly = "lan-only"
    case relayOnly = "relay-only"

    public var label: String {
        switch self {
        case .lanFirst: return "局域网直连优先（中继回退）"
        case .lanOnly: return "仅局域网直连"
        case .relayOnly: return "仅通过中继服务器"
        }
    }
}

/// Relay authentication mode matching PC `apps/windows-app/src/config.rs::RelayAuthMode`.
public enum RelayAuthMode: String, Codable, CaseIterable, Sendable {
    case none
    case bearerToken
    case hmacSha256

    public var label: String {
        switch self {
        case .none: return "无认证"
        case .bearerToken: return "静态令牌 (Bearer Token)"
        case .hmacSha256: return "HMAC-SHA256 签名密钥"
        }
    }
}

/// Exact field-for-field contract with PC `%LOCALAPPDATA%\TactInput\data\config.json`
/// (`apps/windows-app/src/config.rs::DaemonFileConfig`).
public struct DaemonFileConfig: Codable, Equatable, Sendable {
    public var device_id: String?
    public var pipe: String?
    public var relay: String?
    public var relay_token: String?
    public var relay_hmac_secret: String?
    public var room: String?
    public var secret: String?
    public var lan_port: UInt16?
    public var lan_peers: [String]?
    public var no_lan_discovery: Bool?
    public var routing: RoutingMode?
    public var db: String?
    public var headless: Bool?
    public var max_history_entries: Int?
    public var mirror_to_relay_when_connected: Bool?
    public var shutdown_event: String?

    public init(
        device_id: String? = nil,
        pipe: String? = nil,
        relay: String? = nil,
        relay_token: String? = nil,
        relay_hmac_secret: String? = nil,
        room: String? = nil,
        secret: String? = nil,
        lan_port: UInt16? = 0,
        lan_peers: [String]? = nil,
        no_lan_discovery: Bool? = false,
        routing: RoutingMode? = .lanFirst,
        db: String? = nil,
        headless: Bool? = nil,
        max_history_entries: Int? = 500,
        mirror_to_relay_when_connected: Bool? = false,
        shutdown_event: String? = nil
    ) {
        self.device_id = device_id
        self.pipe = pipe
        self.relay = relay
        self.relay_token = relay_token
        self.relay_hmac_secret = relay_hmac_secret
        self.room = room
        self.secret = secret
        self.lan_port = lan_port
        self.lan_peers = lan_peers
        self.no_lan_discovery = no_lan_discovery
        self.routing = routing
        self.db = db
        self.headless = headless
        self.max_history_entries = max_history_entries
        self.mirror_to_relay_when_connected = mirror_to_relay_when_connected
        self.shutdown_event = shutdown_event
    }

    public static func recommendedDefaults(dbPath: String? = nil) -> DaemonFileConfig {
        DaemonFileConfig(
            device_id: defaultDeviceID(),
            pipe: nil,
            relay: nil,
            relay_token: nil,
            relay_hmac_secret: nil,
            room: nil,
            secret: nil,
            lan_port: 0,
            lan_peers: [],
            no_lan_discovery: false,
            routing: .lanFirst,
            db: dbPath ?? TactAppGroup.clipboardDBURL().path,
            headless: nil,
            max_history_entries: 500,
            mirror_to_relay_when_connected: false,
            shutdown_event: nil
        )
    }

    public static func defaultDeviceID() -> String {
        let host = ProcessInfo.processInfo.hostName
            .replacingOccurrences(of: ".local", with: "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
            .filter { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" }
        if !host.isEmpty {
            return "ios-\(host.prefix(24))"
        }
        return "ios-\(UUID().uuidString.prefix(8).lowercased())"
    }

    public var relayAuthView: (mode: RelayAuthMode, secret: String) {
        if let hmac = relay_hmac_secret?.trimmingCharacters(in: .whitespacesAndNewlines), !hmac.isEmpty {
            return (.hmacSha256, hmac)
        }
        if let token = relay_token?.trimmingCharacters(in: .whitespacesAndNewlines), !token.isEmpty {
            return (.bearerToken, token)
        }
        return (.none, "")
    }

    public mutating func setRelayAuth(mode: RelayAuthMode, value: String) {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        switch mode {
        case .none:
            relay_token = nil
            relay_hmac_secret = nil
        case .bearerToken:
            relay_hmac_secret = nil
            relay_token = trimmed.isEmpty ? nil : trimmed
        case .hmacSha256:
            relay_token = nil
            relay_hmac_secret = trimmed.isEmpty ? nil : trimmed
        }
    }

    public static func loadOrDefault(from url: URL, defaultDBPath: String? = nil) -> DaemonFileConfig {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(DaemonFileConfig.self, from: data) else {
            return recommendedDefaults(dbPath: defaultDBPath)
        }
        return parsed
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(self, to: url)
    }
}

/// UI color theme preference matching PC `apps/windows-app/src/config.rs::AppThemeMode` (v0.9.0).
public enum AppThemeMode: String, Codable, CaseIterable, Sendable {
    case system
    case light
    case dark

    public var label: String {
        switch self {
        case .system: return "跟随系统"
        case .light: return "浅色"
        case .dark: return "深色"
        }
    }
}

/// Update & Host App preferences matching PC `app_settings.json`.
public struct AppSettings: Codable, Equatable, Sendable {
    public var auto_check_updates: Bool
    public var update_manifest_url: String?
    public var github_repo: String
    public var auto_start_sync: Bool
    public var auto_update_dicts: Bool
    public var dict_manifest_url: String?
    public var last_dict_sync_unix_secs: UInt64
    public var app_theme: AppThemeMode

    public init(
        auto_check_updates: Bool = true,
        update_manifest_url: String? = nil,
        github_repo: String = TactAppGroup.defaultGitHubRepo,
        auto_start_sync: Bool = true,
        auto_update_dicts: Bool = true,
        dict_manifest_url: String? = nil,
        last_dict_sync_unix_secs: UInt64 = 0,
        app_theme: AppThemeMode = .system
    ) {
        self.auto_check_updates = auto_check_updates
        self.update_manifest_url = update_manifest_url
        self.github_repo = github_repo.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? TactAppGroup.defaultGitHubRepo
            : github_repo
        self.auto_start_sync = auto_start_sync
        self.auto_update_dicts = auto_update_dicts
        self.dict_manifest_url = dict_manifest_url
        self.last_dict_sync_unix_secs = last_dict_sync_unix_secs
        self.app_theme = app_theme
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = AppSettings()
        self.auto_check_updates = try c.decodeIfPresent(Bool.self, forKey: .auto_check_updates) ?? d.auto_check_updates
        self.update_manifest_url = try c.decodeIfPresent(String.self, forKey: .update_manifest_url)
        let repo = try c.decodeIfPresent(String.self, forKey: .github_repo) ?? d.github_repo
        self.github_repo = repo.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? TactAppGroup.defaultGitHubRepo
            : repo
        self.auto_start_sync = try c.decodeIfPresent(Bool.self, forKey: .auto_start_sync) ?? d.auto_start_sync
        self.auto_update_dicts = try c.decodeIfPresent(Bool.self, forKey: .auto_update_dicts) ?? d.auto_update_dicts
        self.dict_manifest_url = try c.decodeIfPresent(String.self, forKey: .dict_manifest_url)
        self.last_dict_sync_unix_secs = try c.decodeIfPresent(UInt64.self, forKey: .last_dict_sync_unix_secs) ?? d.last_dict_sync_unix_secs
        self.app_theme = try c.decodeIfPresent(AppThemeMode.self, forKey: .app_theme) ?? d.app_theme
    }

    public static func loadOrDefault(from url: URL) -> AppSettings {
        guard let data = try? Data(contentsOf: url),
              var parsed = try? JSONDecoder().decode(AppSettings.self, from: data) else {
            return AppSettings()
        }
        if parsed.github_repo.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            parsed.github_repo = TactAppGroup.defaultGitHubRepo
        }
        return parsed
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(self, to: url)
    }
}

/// Liquid Glass material style selectable for the Keyboard Extension and Host UI.
public enum KeyboardGlassStyle: String, Codable, CaseIterable, Sendable {
    case regular
    case clear

    public var label: String {
        switch self {
        case .regular: return "标准液态玻璃"
        case .clear: return "通透液态玻璃"
        }
    }
}

/// Tactile haptic intensity for keyboard key presses (5 crisp levels).
public enum KeyboardHapticStrength: String, Codable, CaseIterable, Sendable {
    case subtle
    case light
    case medium
    case firm
    case strong

    public var label: String {
        switch self {
        case .subtle: return "微弱"
        case .light: return "轻柔"
        case .medium: return "清脆"
        case .firm: return "扎实"
        case .strong: return "强劲"
        }
    }

    public var nextLevel: KeyboardHapticStrength {
        let all = Self.allCases
        guard let idx = all.firstIndex(of: self) else { return .medium }
        return all[(idx + 1) % all.count]
    }
}

/// Where active Pinyin preedit is displayed during Chinese composition.
public enum PinyinDisplayMode: String, Codable, CaseIterable, Sendable {
    case aboveCandidates
    case inlineInInputBox

    public var label: String {
        switch self {
        case .aboveCandidates: return "候选词上方"
        case .inlineInInputBox: return "输入框内显示"
        }
    }

    public var shortLabel: String {
        switch self {
        case .aboveCandidates: return "候选上方"
        case .inlineInInputBox: return "输入框内"
        }
    }
}

/// Mutually exclusive primary letter-key swipe gesture mode.
public enum KeyboardGestureInputMode: String, Codable, CaseIterable, Sendable {
    case swipeUpSymbol
    case glideTyping
    case off

    public var label: String {
        switch self {
        case .swipeUpSymbol: return "上滑输入符号"
        case .glideTyping: return "滑动输入"
        case .off: return "关闭"
        }
    }
}

/// Output Chinese script variant matching PC `core-rust/tact-core/src/ime/config.rs::ChineseScriptMode` (v0.8.2).
public enum ChineseScriptMode: String, Codable, CaseIterable, Sendable {
    case simplified
    case traditional

    public var label: String {
        switch self {
        case .simplified: return "简体中文"
        case .traditional: return "繁体中文"
        }
    }

    public var shortLabel: String {
        switch self {
        case .simplified: return "简体"
        case .traditional: return "繁体"
        }
    }

    public var compactGlyph: String {
        switch self {
        case .simplified: return "简"
        case .traditional: return "繁"
        }
    }
}

/// Customizable action buttons displayed on the idle keyboard top bar.
public enum KeyboardToolbarAction: String, Codable, CaseIterable, Identifiable, Sendable {
    case clipboard
    case settings
    case languageToggle
    case scriptToggle
    case pullClipboard
    case pushClipboard
    case hapticToggle
    case soundToggle

    public var id: String { rawValue }

    public static let maxToolbarActions = 5
    public static let defaultActions: [KeyboardToolbarAction] = [
        .clipboard,
        .scriptToggle,
        .hapticToggle,
        .settings,
    ]

    public var title: String {
        switch self {
        case .clipboard: return "剪贴板"
        case .settings: return "设置"
        case .languageToggle: return "中/英"
        case .scriptToggle: return "简/繁"
        case .pullClipboard: return "拉取"
        case .pushClipboard: return "推送"
        case .hapticToggle: return "振动"
        case .soundToggle: return "音效"
        }
    }

    public var symbolName: String {
        switch self {
        case .clipboard: return "doc.on.clipboard"
        case .settings: return "gearshape"
        case .languageToggle: return "globe"
        case .scriptToggle: return "character.book.closed"
        case .pullClipboard: return "arrow.down.circle"
        case .pushClipboard: return "arrow.up.circle"
        case .hapticToggle: return "iphone.radiowaves.left.and.right"
        case .soundToggle: return "speaker.wave.2"
        }
    }

    public var fallbackGlyph: String {
        switch self {
        case .clipboard: return "剪"
        case .settings: return "设"
        case .languageToggle: return "中"
        case .scriptToggle: return "简"
        case .pullClipboard: return "↓"
        case .pushClipboard: return "↑"
        case .hapticToggle: return "振"
        case .soundToggle: return "音"
        }
    }

    public static func normalized(_ actions: [KeyboardToolbarAction]) -> [KeyboardToolbarAction] {
        var seen = Set<KeyboardToolbarAction>()
        var result: [KeyboardToolbarAction] = []
        for action in actions where seen.insert(action).inserted {
            result.append(action)
            if result.count >= maxToolbarActions {
                break
            }
        }
        return result
    }
}

/// Swipe 3-in-1, feedback, toolbar customization & Liquid Glass preferences shared via App Group.
public struct GestureSettings: Codable, Equatable, Sendable {
    public var glideTypingEnabled: Bool
    public var cursorMoveEnabled: Bool
    public var cursorFullKeyboard: Bool
    public var swipeUpSymbolEnabled: Bool
    public var hapticFeedbackEnabled: Bool
    public var hapticStrength: KeyboardHapticStrength
    public var soundFeedbackEnabled: Bool
    public var pinyinDisplayMode: PinyinDisplayMode
    public var toolbarActions: [KeyboardToolbarAction]
    public var glassStyle: KeyboardGlassStyle

    public init(
        glideTypingEnabled: Bool = false,
        cursorMoveEnabled: Bool = true,
        cursorFullKeyboard: Bool = false,
        swipeUpSymbolEnabled: Bool = true,
        hapticFeedbackEnabled: Bool = true,
        hapticStrength: KeyboardHapticStrength = .medium,
        soundFeedbackEnabled: Bool = true,
        pinyinDisplayMode: PinyinDisplayMode = .aboveCandidates,
        toolbarActions: [KeyboardToolbarAction] = KeyboardToolbarAction.defaultActions,
        glassStyle: KeyboardGlassStyle = .regular
    ) {
        let resolvedSwipeUp = swipeUpSymbolEnabled
        let resolvedGlide = resolvedSwipeUp ? false : glideTypingEnabled
        self.glideTypingEnabled = resolvedGlide
        self.cursorMoveEnabled = cursorMoveEnabled
        self.cursorFullKeyboard = cursorFullKeyboard
        self.swipeUpSymbolEnabled = resolvedSwipeUp
        self.hapticFeedbackEnabled = hapticFeedbackEnabled
        self.hapticStrength = hapticStrength
        self.soundFeedbackEnabled = soundFeedbackEnabled
        self.pinyinDisplayMode = pinyinDisplayMode
        self.toolbarActions = KeyboardToolbarAction.normalized(toolbarActions)
        self.glassStyle = glassStyle
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = GestureSettings()
        let decodedGlide = try c.decodeIfPresent(Bool.self, forKey: .glideTypingEnabled) ?? d.glideTypingEnabled
        let decodedSwipeUp = try c.decodeIfPresent(Bool.self, forKey: .swipeUpSymbolEnabled) ?? d.swipeUpSymbolEnabled
        if decodedGlide && decodedSwipeUp {
            // Normalize legacy configs where both were enabled simultaneously.
            self.swipeUpSymbolEnabled = true
            self.glideTypingEnabled = false
        } else {
            self.swipeUpSymbolEnabled = decodedSwipeUp
            self.glideTypingEnabled = decodedGlide
        }
        self.cursorMoveEnabled = try c.decodeIfPresent(Bool.self, forKey: .cursorMoveEnabled) ?? d.cursorMoveEnabled
        self.cursorFullKeyboard = try c.decodeIfPresent(Bool.self, forKey: .cursorFullKeyboard) ?? d.cursorFullKeyboard
        self.hapticFeedbackEnabled = try c.decodeIfPresent(Bool.self, forKey: .hapticFeedbackEnabled) ?? d.hapticFeedbackEnabled
        self.hapticStrength = try c.decodeIfPresent(KeyboardHapticStrength.self, forKey: .hapticStrength) ?? d.hapticStrength
        self.soundFeedbackEnabled = try c.decodeIfPresent(Bool.self, forKey: .soundFeedbackEnabled) ?? d.soundFeedbackEnabled
        self.pinyinDisplayMode = try c.decodeIfPresent(PinyinDisplayMode.self, forKey: .pinyinDisplayMode) ?? d.pinyinDisplayMode
        let rawActions = try c.decodeIfPresent([KeyboardToolbarAction].self, forKey: .toolbarActions) ?? d.toolbarActions
        self.toolbarActions = KeyboardToolbarAction.normalized(rawActions)
        self.glassStyle = try c.decodeIfPresent(KeyboardGlassStyle.self, forKey: .glassStyle) ?? d.glassStyle
    }

    public var gestureInputMode: KeyboardGestureInputMode {
        get {
            if swipeUpSymbolEnabled { return .swipeUpSymbol }
            if glideTypingEnabled { return .glideTyping }
            return .off
        }
        set {
            switch newValue {
            case .swipeUpSymbol:
                swipeUpSymbolEnabled = true
                glideTypingEnabled = false
            case .glideTyping:
                glideTypingEnabled = true
                swipeUpSymbolEnabled = false
            case .off:
                swipeUpSymbolEnabled = false
                glideTypingEnabled = false
            }
        }
    }

    public mutating func setSwipeUpSymbolEnabled(_ enabled: Bool) {
        swipeUpSymbolEnabled = enabled
        if enabled {
            glideTypingEnabled = false
        }
    }

    public mutating func setGlideTypingEnabled(_ enabled: Bool) {
        glideTypingEnabled = enabled
        if enabled {
            swipeUpSymbolEnabled = false
        }
    }

    public static func loadOrDefault(from url: URL) -> GestureSettings {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(GestureSettings.self, from: data) else {
            return GestureSettings()
        }
        return parsed
    }

    public func save(to url: URL) throws {
        var copy = self
        if copy.glideTypingEnabled && copy.swipeUpSymbolEnabled {
            copy.glideTypingEnabled = false
        }
        copy.toolbarActions = KeyboardToolbarAction.normalized(copy.toolbarActions)
        try AtomicJSONStorage.write(copy, to: url)
    }
}

/// Fuzzy Pinyin rules matching PC `core-rust/tact-core/src/ime/config.rs::FuzzyPinyinConfig`.
public struct FuzzyPinyinSettings: Codable, Equatable, Sendable {
    public var enabled: Bool
    public var z_zh: Bool
    public var c_ch: Bool
    public var s_sh: Bool
    public var l_n: Bool
    public var f_h: Bool
    public var r_l: Bool
    public var k_g: Bool
    public var an_ang: Bool
    public var en_eng: Bool
    public var in_ing: Bool
    public var ian_iang: Bool
    public var uan_uang: Bool
    public var u_v: Bool
    public var penalty_q16: Int32

    public init(
        enabled: Bool = false,
        z_zh: Bool = false,
        c_ch: Bool = false,
        s_sh: Bool = false,
        l_n: Bool = false,
        f_h: Bool = false,
        r_l: Bool = false,
        k_g: Bool = false,
        an_ang: Bool = false,
        en_eng: Bool = false,
        in_ing: Bool = false,
        ian_iang: Bool = false,
        uan_uang: Bool = false,
        u_v: Bool = true,
        penalty_q16: Int32 = -3840
    ) {
        self.enabled = enabled
        self.z_zh = z_zh
        self.c_ch = c_ch
        self.s_sh = s_sh
        self.l_n = l_n
        self.f_h = f_h
        self.r_l = r_l
        self.k_g = k_g
        self.an_ang = an_ang
        self.en_eng = en_eng
        self.in_ing = in_ing
        self.ian_iang = ian_iang
        self.uan_uang = uan_uang
        self.u_v = u_v
        self.penalty_q16 = penalty_q16
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = FuzzyPinyinSettings()
        self.enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? d.enabled
        self.z_zh = try c.decodeIfPresent(Bool.self, forKey: .z_zh) ?? d.z_zh
        self.c_ch = try c.decodeIfPresent(Bool.self, forKey: .c_ch) ?? d.c_ch
        self.s_sh = try c.decodeIfPresent(Bool.self, forKey: .s_sh) ?? d.s_sh
        self.l_n = try c.decodeIfPresent(Bool.self, forKey: .l_n) ?? d.l_n
        self.f_h = try c.decodeIfPresent(Bool.self, forKey: .f_h) ?? d.f_h
        self.r_l = try c.decodeIfPresent(Bool.self, forKey: .r_l) ?? d.r_l
        self.k_g = try c.decodeIfPresent(Bool.self, forKey: .k_g) ?? d.k_g
        self.an_ang = try c.decodeIfPresent(Bool.self, forKey: .an_ang) ?? d.an_ang
        self.en_eng = try c.decodeIfPresent(Bool.self, forKey: .en_eng) ?? d.en_eng
        self.in_ing = try c.decodeIfPresent(Bool.self, forKey: .in_ing) ?? d.in_ing
        self.ian_iang = try c.decodeIfPresent(Bool.self, forKey: .ian_iang) ?? d.ian_iang
        self.uan_uang = try c.decodeIfPresent(Bool.self, forKey: .uan_uang) ?? d.uan_uang
        self.u_v = try c.decodeIfPresent(Bool.self, forKey: .u_v) ?? d.u_v
        self.penalty_q16 = try c.decodeIfPresent(Int32.self, forKey: .penalty_q16) ?? d.penalty_q16
    }

    public static var southernPreset: FuzzyPinyinSettings {
        FuzzyPinyinSettings(
            enabled: true,
            z_zh: true,
            c_ch: true,
            s_sh: true,
            l_n: true,
            f_h: true,
            r_l: false,
            k_g: false,
            an_ang: true,
            en_eng: true,
            in_ing: true,
            ian_iang: false,
            uan_uang: false,
            u_v: true,
            penalty_q16: -3840
        )
    }
}

/// Mixed ZH-EN configuration matching PC `core-rust/tact-core/src/ime/config.rs::MixedEnConfig`.
public struct MixedEnSettings: Codable, Equatable, Sendable {
    public var enabled: Bool
    public var auto_promote_non_pinyin: Bool
    public var inline_capital_english: Bool
    public var auto_space_between_zh_en: Bool
    public var english_punct_after_inline_en: Bool

    public init(
        enabled: Bool = true,
        auto_promote_non_pinyin: Bool = true,
        inline_capital_english: Bool = true,
        auto_space_between_zh_en: Bool = false,
        english_punct_after_inline_en: Bool = true
    ) {
        self.enabled = enabled
        self.auto_promote_non_pinyin = auto_promote_non_pinyin
        self.inline_capital_english = inline_capital_english
        self.auto_space_between_zh_en = auto_space_between_zh_en
        self.english_punct_after_inline_en = english_punct_after_inline_en
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = MixedEnSettings()
        self.enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? d.enabled
        self.auto_promote_non_pinyin = try c.decodeIfPresent(Bool.self, forKey: .auto_promote_non_pinyin) ?? d.auto_promote_non_pinyin
        self.inline_capital_english = try c.decodeIfPresent(Bool.self, forKey: .inline_capital_english) ?? d.inline_capital_english
        self.auto_space_between_zh_en = try c.decodeIfPresent(Bool.self, forKey: .auto_space_between_zh_en) ?? d.auto_space_between_zh_en
        self.english_punct_after_inline_en = try c.decodeIfPresent(Bool.self, forKey: .english_punct_after_inline_en) ?? d.english_punct_after_inline_en
    }
}

/// Punctuation & paging rules matching PC `core-rust/tact-core/src/ime/config.rs::PunctuationConfig`.
public struct PunctuationSettings: Codable, Equatable, Sendable {
    public var chinese_punctuation: Bool
    public var smart_digit_halfwidth: Bool
    public var comma_period_paging: Bool
    public var auto_pair_quotes_and_brackets: Bool

    public init(
        chinese_punctuation: Bool = true,
        smart_digit_halfwidth: Bool = true,
        comma_period_paging: Bool = false,
        auto_pair_quotes_and_brackets: Bool = false
    ) {
        self.chinese_punctuation = chinese_punctuation
        self.smart_digit_halfwidth = smart_digit_halfwidth
        self.comma_period_paging = comma_period_paging
        self.auto_pair_quotes_and_brackets = auto_pair_quotes_and_brackets
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = PunctuationSettings()
        self.chinese_punctuation = try c.decodeIfPresent(Bool.self, forKey: .chinese_punctuation) ?? d.chinese_punctuation
        self.smart_digit_halfwidth = try c.decodeIfPresent(Bool.self, forKey: .smart_digit_halfwidth) ?? d.smart_digit_halfwidth
        self.comma_period_paging = try c.decodeIfPresent(Bool.self, forKey: .comma_period_paging) ?? d.comma_period_paging
        self.auto_pair_quotes_and_brackets = try c.decodeIfPresent(Bool.self, forKey: .auto_pair_quotes_and_brackets) ?? d.auto_pair_quotes_and_brackets
    }
}

/// Complete V2 IME configuration matching PC `ime_config.json` (`tact-core/src/ime/config.rs::ImeConfig`).
public struct ImeV2Config: Codable, Equatable, Sendable {
    public var schema_version: UInt32
    public var chinese_script: ChineseScriptMode
    public var page_size: Int
    public var fuzzy: FuzzyPinyinSettings
    public var mixed_en: MixedEnSettings
    public var punctuation: PunctuationSettings
    public var shift_commit_raw_preedit: Bool
    public var auto_word_formation: Bool
    public var contextual_prediction: Bool

    public init(
        schema_version: UInt32 = 1,
        chinese_script: ChineseScriptMode = .simplified,
        page_size: Int = 5,
        fuzzy: FuzzyPinyinSettings = FuzzyPinyinSettings(),
        mixed_en: MixedEnSettings = MixedEnSettings(),
        punctuation: PunctuationSettings = PunctuationSettings(),
        shift_commit_raw_preedit: Bool = true,
        auto_word_formation: Bool = true,
        contextual_prediction: Bool = true
    ) {
        self.schema_version = schema_version
        self.chinese_script = chinese_script
        self.page_size = page_size
        self.fuzzy = fuzzy
        self.mixed_en = mixed_en
        self.punctuation = punctuation
        self.shift_commit_raw_preedit = shift_commit_raw_preedit
        self.auto_word_formation = auto_word_formation
        self.contextual_prediction = contextual_prediction
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = ImeV2Config()
        self.schema_version = try c.decodeIfPresent(UInt32.self, forKey: .schema_version) ?? d.schema_version
        self.chinese_script = try c.decodeIfPresent(ChineseScriptMode.self, forKey: .chinese_script) ?? d.chinese_script
        self.page_size = try c.decodeIfPresent(Int.self, forKey: .page_size) ?? d.page_size
        self.fuzzy = try c.decodeIfPresent(FuzzyPinyinSettings.self, forKey: .fuzzy) ?? d.fuzzy
        self.mixed_en = try c.decodeIfPresent(MixedEnSettings.self, forKey: .mixed_en) ?? d.mixed_en
        self.punctuation = try c.decodeIfPresent(PunctuationSettings.self, forKey: .punctuation) ?? d.punctuation
        self.shift_commit_raw_preedit = try c.decodeIfPresent(Bool.self, forKey: .shift_commit_raw_preedit) ?? d.shift_commit_raw_preedit
        self.auto_word_formation = try c.decodeIfPresent(Bool.self, forKey: .auto_word_formation) ?? d.auto_word_formation
        self.contextual_prediction = try c.decodeIfPresent(Bool.self, forKey: .contextual_prediction) ?? d.contextual_prediction
    }

    public func normalized() -> ImeV2Config {
        var copy = self
        copy.page_size = min(max(copy.page_size, 1), 9)
        if copy.schema_version == 0 {
            copy.schema_version = 1
        }
        return copy
    }

    public static func loadOrDefault(from url: URL) -> ImeV2Config {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(ImeV2Config.self, from: data) else {
            return ImeV2Config()
        }
        return parsed.normalized()
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(normalized(), to: url)
    }
}

/// Connection mode matching PC `SyncConnectionState`.
public enum SyncConnectionMode: String, Codable, Equatable, Sendable {
    case disconnected
    case lanDirect
    case relayConnected
    case lanAndRelay
}

/// Persisted sync status snapshot written by Host App and read by the offline Keyboard Extension.
public struct SyncStatusSnapshot: Codable, Equatable, Sendable {
    public var serviceRunning: Bool
    public var deviceId: String
    public var roomId: String
    public var mode: SyncConnectionMode
    public var lanPeerCount: Int
    public var connectedPeers: Int
    public var historyCount: Int
    public var lastSyncAtMs: UInt64?
    public var outboundPackets: UInt64
    public var inboundPackets: UInt64
    public var lanListenPort: UInt16?
    public var updatedAtMs: UInt64

    public init(
        serviceRunning: Bool = false,
        deviceId: String = "",
        roomId: String = "",
        mode: SyncConnectionMode = .disconnected,
        lanPeerCount: Int = 0,
        connectedPeers: Int = 0,
        historyCount: Int = 0,
        lastSyncAtMs: UInt64? = nil,
        outboundPackets: UInt64 = 0,
        inboundPackets: UInt64 = 0,
        lanListenPort: UInt16? = nil,
        updatedAtMs: UInt64 = 0
    ) {
        self.serviceRunning = serviceRunning
        self.deviceId = deviceId
        self.roomId = roomId
        self.mode = mode
        self.lanPeerCount = lanPeerCount
        self.connectedPeers = connectedPeers
        self.historyCount = historyCount
        self.lastSyncAtMs = lastSyncAtMs
        self.outboundPackets = outboundPackets
        self.inboundPackets = inboundPackets
        self.lanListenPort = lanListenPort
        self.updatedAtMs = updatedAtMs
    }

    /// Matches PC `ClipboardViewModel::status_badge()` strings.
    public var keyboardBadgeText: String {
        guard serviceRunning else { return "离线模式" }
        switch mode {
        case .disconnected:
            return "E2EE 待连"
        case .lanDirect:
            return "E2EE 局域网 · \(lanPeerCount)设备"
        case .relayConnected:
            return "E2EE 中继加密"
        case .lanAndRelay:
            return "E2EE 局域网+中继 · \(lanPeerCount)设备"
        }
    }

    /// Matches PC `Overview` card status label.
    public var overviewStatusText: String {
        guard serviceRunning else { return "未启动 · 离线输入法仍可独立使用" }
        switch mode {
        case .disconnected:
            return "运行中 · 仅本地加密缓存"
        case .lanDirect:
            return "运行中 · 局域网直连（\(lanPeerCount) 台设备）"
        case .relayConnected:
            return "运行中 · 中继服务器已连接（E2EE）"
        case .lanAndRelay:
            return "运行中 · 局域网（\(lanPeerCount) 台）+ 中继在线"
        }
    }

    public static func loadOrDefault(from url: URL) -> SyncStatusSnapshot {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(SyncStatusSnapshot.self, from: data) else {
            return SyncStatusSnapshot()
        }
        return parsed
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(self, to: url)
    }
}

/// Decrypted clipboard history item displayed in both Host App and Keyboard Extension.
public struct ClipboardHistoryItem: Identifiable, Codable, Equatable, Sendable {
    public let id: String
    public let text: String
    public let contentHash: String
    public let sourceDeviceId: String
    public let createdAtMs: UInt64
    public let isLocal: Bool

    public init(
        id: String,
        text: String,
        contentHash: String,
        sourceDeviceId: String,
        createdAtMs: UInt64,
        isLocal: Bool
    ) {
        self.id = id
        self.text = text
        self.contentHash = contentHash
        self.sourceDeviceId = sourceDeviceId
        self.createdAtMs = createdAtMs
        self.isLocal = isLocal
    }

    public var singleLinePreview: String {
        let collapsed = text
            .replacingOccurrences(of: "\r", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\t", with: " ")
            .split(whereSeparator: { $0.isWhitespace })
            .joined(separator: " ")
        if collapsed.count > 48 {
            return String(collapsed.prefix(48)) + "…"
        }
        return collapsed
    }

    public var sourceLabel: String {
        if isLocal { return "本机" }
        let trimmed = sourceDeviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return "远端" }
        return trimmed.count > 16 ? String(trimmed.prefix(16)) + "…" : trimmed
    }
}

/// Encrypted App Group outbox entry written by Keyboard Extension and drained by Host App.
public struct OutboxClipboardRequest: Codable, Equatable, Sendable {
    public let id: String
    public let text: String
    public let createdAtMs: UInt64

    public init(id: String = UUID().uuidString, text: String, createdAtMs: UInt64 = UInt64(Date().timeIntervalSince1970 * 1000)) {
        self.id = id
        self.text = text
        self.createdAtMs = createdAtMs
    }
}

public enum AtomicJSONStorage {
    public static func write<T: Encodable>(_ value: T, to url: URL) throws {
        let fm = FileManager.default
        let dir = url.deletingLastPathComponent()
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        let data = try encoder.encode(value)

        let tmp = url.appendingPathExtension("tmp")
        try data.write(to: tmp, options: [.atomic])
        if fm.fileExists(atPath: url.path) {
            _ = try? fm.replaceItemAt(url, withItemAt: tmp)
        } else {
            try fm.moveItem(at: tmp, to: url)
        }
    }
}

// MARK: - Layered Dictionary Manifests (matching PC dicts_active.json / builtin_manifest.json / dict-manifest.json)

public struct ActivePackRecordModel: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var category: String
    public var version: String
    public var updated_at: String
    public var filename: String
    public var sha256: String
    public var entry_count: UInt32
    public var enabled: Bool
    public var priority_bias: Int16
    public var license: String
    public var source_url: String?

    public init(
        id: String = "",
        name: String = "",
        category: String = "custom",
        version: String = "1.0.0",
        updated_at: String = "",
        filename: String = "",
        sha256: String = "",
        entry_count: UInt32 = 0,
        enabled: Bool = true,
        priority_bias: Int16 = -1500,
        license: String = "Local",
        source_url: String? = nil
    ) {
        self.id = id
        self.name = name
        self.category = category
        self.version = version
        self.updated_at = updated_at
        self.filename = filename
        self.sha256 = sha256
        self.entry_count = entry_count
        self.enabled = enabled
        self.priority_bias = priority_bias
        self.license = license
        self.source_url = source_url
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = ActivePackRecordModel()
        self.id = try c.decodeIfPresent(String.self, forKey: .id) ?? d.id
        self.name = try c.decodeIfPresent(String.self, forKey: .name) ?? d.name
        self.category = try c.decodeIfPresent(String.self, forKey: .category) ?? d.category
        self.version = try c.decodeIfPresent(String.self, forKey: .version) ?? d.version
        self.updated_at = try c.decodeIfPresent(String.self, forKey: .updated_at) ?? d.updated_at
        self.filename = try c.decodeIfPresent(String.self, forKey: .filename) ?? d.filename
        self.sha256 = try c.decodeIfPresent(String.self, forKey: .sha256) ?? d.sha256
        self.entry_count = try c.decodeIfPresent(UInt32.self, forKey: .entry_count) ?? d.entry_count
        self.enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? d.enabled
        self.priority_bias = try c.decodeIfPresent(Int16.self, forKey: .priority_bias) ?? d.priority_bias
        self.license = try c.decodeIfPresent(String.self, forKey: .license) ?? d.license
        self.source_url = try c.decodeIfPresent(String.self, forKey: .source_url)
    }
}

public struct ActiveDictManifestModel: Codable, Equatable, Sendable {
    public var schema_version: UInt32
    public var generation: UInt64
    public var base_zh_file: String?
    public var base_en_file: String?
    public var packs: [ActivePackRecordModel]
    public var subscription_urls: [String]

    public init(
        schema_version: UInt32 = 1,
        generation: UInt64 = 1,
        base_zh_file: String? = nil,
        base_en_file: String? = nil,
        packs: [ActivePackRecordModel] = [],
        subscription_urls: [String] = []
    ) {
        self.schema_version = schema_version
        self.generation = generation
        self.base_zh_file = base_zh_file
        self.base_en_file = base_en_file
        self.packs = packs
        self.subscription_urls = subscription_urls
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let d = ActiveDictManifestModel()
        self.schema_version = try c.decodeIfPresent(UInt32.self, forKey: .schema_version) ?? d.schema_version
        self.generation = try c.decodeIfPresent(UInt64.self, forKey: .generation) ?? d.generation
        self.base_zh_file = try c.decodeIfPresent(String.self, forKey: .base_zh_file)
        self.base_en_file = try c.decodeIfPresent(String.self, forKey: .base_en_file)
        self.packs = try c.decodeIfPresent([ActivePackRecordModel].self, forKey: .packs) ?? []
        self.subscription_urls = try c.decodeIfPresent([String].self, forKey: .subscription_urls) ?? []
    }

    public func normalized() -> ActiveDictManifestModel {
        var out = self
        var seen = Set<String>()
        var deduped: [ActivePackRecordModel] = []
        for var pack in out.packs.reversed() {
            pack.priority_bias = min(max(pack.priority_bias, -3000), 2000)
            let trimmedId = pack.id.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmedId.isEmpty || seen.insert(pack.id).inserted {
                deduped.append(pack)
            }
        }
        out.packs = deduped.reversed()
        return out
    }

    public static func loadOrDefault(from url: URL) -> ActiveDictManifestModel {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(ActiveDictManifestModel.self, from: data) else {
            return ActiveDictManifestModel()
        }
        return parsed.normalized()
    }

    public func save(to url: URL) throws {
        try AtomicJSONStorage.write(normalized(), to: url)
    }
}

public struct BuiltinDictManifestModel: Codable, Equatable, Sendable {
    public var schema_version: UInt32
    public var packs: [ActivePackRecordModel]

    public init(schema_version: UInt32 = 1, packs: [ActivePackRecordModel] = []) {
        self.schema_version = schema_version
        self.packs = packs
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.schema_version = try c.decodeIfPresent(UInt32.self, forKey: .schema_version) ?? 1
        self.packs = try c.decodeIfPresent([ActivePackRecordModel].self, forKey: .packs) ?? []
    }

    public static func loadOrDefault(from url: URL) -> BuiltinDictManifestModel {
        guard let data = try? Data(contentsOf: url),
              let parsed = try? JSONDecoder().decode(BuiltinDictManifestModel.self, from: data) else {
            return BuiltinDictManifestModel()
        }
        return parsed
    }
}

public struct DictSubscriptionPackModel: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var category: String
    public var version: String
    public var updated_at: String
    public var download_url: String
    public var sha256: String
    public var size_bytes: UInt64
    public var entry_count: UInt32
    public var license: String

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.id = try c.decode(String.self, forKey: .id)
        self.name = try c.decode(String.self, forKey: .name)
        self.category = try c.decodeIfPresent(String.self, forKey: .category) ?? ""
        self.version = try c.decode(String.self, forKey: .version)
        self.updated_at = try c.decodeIfPresent(String.self, forKey: .updated_at) ?? ""
        self.download_url = try c.decode(String.self, forKey: .download_url)
        self.sha256 = try c.decode(String.self, forKey: .sha256)
        self.size_bytes = try c.decodeIfPresent(UInt64.self, forKey: .size_bytes) ?? 0
        self.entry_count = try c.decodeIfPresent(UInt32.self, forKey: .entry_count) ?? 0
        self.license = try c.decodeIfPresent(String.self, forKey: .license) ?? ""
    }
}

public struct DictSubscriptionManifestModel: Codable, Equatable, Sendable {
    public var schema_version: UInt32
    public var generated_at: String
    public var packs: [DictSubscriptionPackModel]

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.schema_version = try c.decode(UInt32.self, forKey: .schema_version)
        self.generated_at = try c.decodeIfPresent(String.self, forKey: .generated_at) ?? ""
        self.packs = try c.decodeIfPresent([DictSubscriptionPackModel].self, forKey: .packs) ?? []
    }
}

public enum EffectivePackSource: String, Codable, Equatable, Sendable {
    case builtin
    case builtinUpdated
    case subscribed
    case local

    public var badgeLabel: String {
        switch self {
        case .builtin: return "内置"
        case .builtinUpdated: return "云端已更新"
        case .subscribed: return "订阅"
        case .local: return "本地"
        }
    }
}

public struct EffectivePackEntryModel: Equatable, Identifiable, Sendable {
    public var id: String { record.id }
    public var record: ActivePackRecordModel
    public var source: EffectivePackSource
    public var isBuiltin: Bool

    public init(record: ActivePackRecordModel, source: EffectivePackSource, isBuiltin: Bool) {
        self.record = record
        self.source = source
        self.isBuiltin = isBuiltin
    }
}

public enum PackVersionComparator {
    /// Mirrors Rust `tact_core::ime::config::compare_pack_versions`.
    public static func compare(_ a: String, _ b: String) -> ComparisonResult {
        func splitSegments(_ raw: String) -> [String] {
            var s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            while s.hasPrefix("v") || s.hasPrefix("V") {
                s.removeFirst()
            }
            return s.split { $0 == "." || $0 == "-" }.map(String.init).filter { !$0.isEmpty }
        }

        let sa = splitSegments(a)
        let sb = splitSegments(b)
        let maxLen = max(sa.count, sb.count)
        for i in 0..<maxLen {
            let pa = i < sa.count ? sa[i] : nil
            let pb = i < sb.count ? sb[i] : nil
            let ord: ComparisonResult
            switch (pa, pb) {
            case (nil, nil):
                ord = .orderedSame
            case let (x?, nil):
                if let nx = UInt64(x) {
                    ord = nx == 0 ? .orderedSame : .orderedDescending
                } else {
                    ord = .orderedDescending
                }
            case let (nil, y?):
                if let ny = UInt64(y) {
                    ord = ny == 0 ? .orderedSame : .orderedAscending
                } else {
                    ord = .orderedAscending
                }
            case let (x?, y?):
                if let nx = UInt64(x), let ny = UInt64(y) {
                    ord = nx < ny ? .orderedAscending : (nx > ny ? .orderedDescending : .orderedSame)
                } else {
                    ord = x.compare(y)
                }
            }
            if ord != .orderedSame {
                return ord
            }
        }
        return .orderedSame
    }
}
