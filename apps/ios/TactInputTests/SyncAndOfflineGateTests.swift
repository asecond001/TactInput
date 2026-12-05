import XCTest
import UIKit

@MainActor final class SyncAndOfflineGateTests: XCTestCase {
    func testReleaseUsesRealRustCore() {
        XCTAssertTrue(TactCoreBridge.isUsingRustFFI)
    }
    func testSensitivePasteboardTypesAreRejected() {
        let concealed = TactCoreBridge.checkClipboardSensitivity(pasteboardTypes: ["org.nspasteboard.ConcealedType"])
        XCTAssertTrue(concealed.isSensitive)

        let transient = TactCoreBridge.checkClipboardSensitivity(pasteboardTypes: ["org.nspasteboard.TransientType"])
        XCTAssertTrue(transient.isSensitive)

        let onePass = TactCoreBridge.checkClipboardSensitivity(markers: ["com.agilebits.onepassword.secret"])
        XCTAssertTrue(onePass.isSensitive)

        let plain = TactCoreBridge.checkClipboardSensitivity(pasteboardTypes: ["public.utf8-plain-text"])
        XCTAssertFalse(plain.isSensitive)
    }

    func testAntiLoopbackSuppressesRemoteWriteEchoWithinTwoSeconds() {
        let filter = TactAntiLoopFilter(windowMs: 2000)
        _ = filter.recordRemoteWrite("synced-from-windows-pc")
        XCTAssertTrue(filter.shouldIgnore("synced-from-windows-pc"))
        XCTAssertFalse(filter.shouldIgnore("fresh-local-copy"))
    }

    func testDaemonFileConfigMatchesPCJsonSchema() throws {
        let pcJson = """
        {
          "device_id": "win-desktop",
          "pipe": "\\\\\\\\.\\\\pipe\\\\TactInputDaemon",
          "relay": "wss://relay.example.com/ws",
          "relay_hmac_secret": "hmac-key-1",
          "room": "home",
          "secret": "passphrase-abc",
          "lan_port": 41778,
          "lan_peers": ["192.168.1.20:41778"],
          "no_lan_discovery": false,
          "routing": "lan-first",
          "max_history_entries": 500,
          "mirror_to_relay_when_connected": true
        }
        """
        let decoded = try JSONDecoder().decode(DaemonFileConfig.self, from: Data(pcJson.utf8))
        XCTAssertEqual(decoded.device_id, "win-desktop")
        XCTAssertEqual(decoded.routing, .lanFirst)
        XCTAssertEqual(decoded.relayAuthView.mode, .hmacSha256)
        XCTAssertEqual(decoded.relayAuthView.secret, "hmac-key-1")
        XCTAssertEqual(decoded.lan_port, 41778)
        XCTAssertEqual(decoded.mirror_to_relay_when_connected, true)

        let reencoded = try JSONEncoder().encode(decoded)
        let roundtrip = try JSONDecoder().decode(DaemonFileConfig.self, from: reencoded)
        XCTAssertEqual(roundtrip, decoded)
    }

    func testKeyboardSessionWorksCompletelyOfflineWithoutFullAccess() {
        @MainActor final class MockProxy: KeyboardHostProxy {
            var inserted: [String] = []
            var cursorMoves: [Int] = []
            var hasFullAccess: Bool { false }
            var needsInputModeSwitchKey: Bool { true }
            func insertText(_ text: String) { inserted.append(text) }
            func deleteBackward() { _ = inserted.popLast() }
            func adjustTextPosition(byCharacterOffset offset: Int) { cursorMoves.append(offset) }
            func advanceToNextInputMode() {}
        }

        let proxy = MockProxy()
        let session = KeyboardSessionController(hostProxy: proxy)
        XCTAssertFalse(proxy.hasFullAccess)

        for ch in ["n", "i", "h", "a", "o"] {
            session.handleCharacterInput(ch)
        }
        XCTAssertEqual(session.currentContext.preedit, "nihao")
        XCTAssertFalse(session.currentContext.candidates.isEmpty)

        session.selectCandidate(at: 0)
        XCTAssertEqual(proxy.inserted.joined(), "你好")
    }

    func testImeV2ConfigMatchesPCJsonSchemaAndLiveReloadsKeyboardSession() throws {
        // Verify partial PC `ime_config.json` decodes with serde-default parity and clamps page_size.
        let partialPcJson = """
        {
          "page_size": 7,
          "fuzzy": {
            "enabled": true,
            "z_zh": true,
            "an_ang": true
          },
          "mixed_en": {
            "auto_space_between_zh_en": true
          },
          "punctuation": {
            "comma_period_paging": true
          }
        }
        """
        let decoded = try JSONDecoder().decode(ImeV2Config.self, from: Data(partialPcJson.utf8)).normalized()
        XCTAssertEqual(decoded.schema_version, 1)
        XCTAssertEqual(decoded.page_size, 7)
        XCTAssertTrue(decoded.fuzzy.enabled)
        XCTAssertTrue(decoded.fuzzy.z_zh)
        XCTAssertTrue(decoded.fuzzy.u_v) // default true
        XCTAssertFalse(decoded.fuzzy.f_h) // default false
        XCTAssertTrue(decoded.mixed_en.enabled)
        XCTAssertTrue(decoded.mixed_en.auto_space_between_zh_en)
        XCTAssertTrue(decoded.punctuation.comma_period_paging)

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputImeV2Test-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        var modified = ImeV2Config()
        modified.page_size = 15 // clamps to 9
        modified.fuzzy = .southernPreset
        try modified.save(to: TactAppGroup.imeConfigURL(in: tmpRoot))

        let session = KeyboardSessionController(containerURL: tmpRoot)
        XCTAssertEqual(session.imeConfig.page_size, 9)
        XCTAssertTrue(session.imeConfig.fuzzy.enabled)
        XCTAssertTrue(session.imeConfig.fuzzy.f_h)

        var updated = session.imeConfig
        updated.page_size = 4
        try updated.save(to: TactAppGroup.imeConfigURL(in: tmpRoot))
        session.reloadSettingsFromAppGroup()
        XCTAssertEqual(session.imeConfig.page_size, 4)
        XCTAssertTrue(updated.contextual_prediction)
        XCTAssertEqual(FuzzyPinyinSettings().penalty_q16, -3840)
    }

    func testAutoPairPunctuationRewindsCaretOnKeyboardSession() throws {
        @MainActor final class PairProxy: KeyboardHostProxy {
            var inserted: [String] = []
            var cursorMoves: [Int] = []
            var hasFullAccess: Bool { false }
            var needsInputModeSwitchKey: Bool { true }
            func insertText(_ text: String) { inserted.append(text) }
            func deleteBackward() {}
            func adjustTextPosition(byCharacterOffset offset: Int) { cursorMoves.append(offset) }
            func advanceToNextInputMode() {}
        }

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputAutoPairTest-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        var cfg = ImeV2Config()
        cfg.punctuation.auto_pair_quotes_and_brackets = true
        try cfg.save(to: TactAppGroup.imeConfigURL(in: tmpRoot))

        let proxy = PairProxy()
        let session = KeyboardSessionController(containerURL: tmpRoot, hostProxy: proxy)
        session.switchLayer(to: .numbers)
        session.handleCharacterInput("(")

        XCTAssertEqual(proxy.inserted, ["（）"])
        XCTAssertEqual(proxy.cursorMoves, [-1])
    }

    func testContextualPredictionReadsDocumentContextBeforeInput() throws {
        @MainActor final class ContextProxy: KeyboardHostProxy {
            var inserted: [String] = []
            var beforeText: String? = "他跑"
            var hasFullAccess: Bool { false }
            var needsInputModeSwitchKey: Bool { true }
            var documentContextBeforeInput: String? { beforeText }
            func insertText(_ text: String) { inserted.append(text) }
            func deleteBackward() {}
            func adjustTextPosition(byCharacterOffset offset: Int) {}
            func advanceToNextInputMode() {}
        }

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputContextTest-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        let proxy = ContextProxy()
        let session = KeyboardSessionController(containerURL: tmpRoot, hostProxy: proxy)

        session.handleCharacterInput("d")
        session.handleCharacterInput("e")
        XCTAssertEqual(session.currentContext.candidates.first, "得")
        session.resetComposition()

        proxy.beforeText = "明天"
        session.handleCharacterInput("z")
        session.handleCharacterInput("a")
        session.handleCharacterInput("i")
        XCTAssertEqual(session.currentContext.candidates.first, "再")
    }

    func testBundledTopicPacksLoadAndDecodeDomainTerms() throws {
        let resourcePath = try XCTUnwrap(Bundle.main.resourcePath)
        let manifestURL = URL(fileURLWithPath: resourcePath, isDirectory: true)
            .appendingPathComponent("packs", isDirectory: true)
            .appendingPathComponent("builtin_manifest.json", isDirectory: false)
        XCTAssertTrue(FileManager.default.fileExists(atPath: manifestURL.path), "builtin_manifest.json must be bundled in TactInputApp resources")

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputBuiltinPacksTest-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        let packs = DictPackManagerService.listEffectivePacks(containerURL: tmpRoot, bundleResourcePath: resourcePath)
        let ids = Set(packs.map(\.id))
        XCTAssertTrue(ids.contains("builtin-games"))
        XCTAssertTrue(ids.contains("builtin-tech-digital"))
        XCTAssertTrue(ids.contains("builtin-ai-llm"))

        let session = KeyboardSessionController(containerURL: tmpRoot)
        for ch in ["f", "u", "n", "i", "n", "g", "n", "a"] {
            session.handleCharacterInput(ch)
        }
        XCTAssertEqual(session.currentContext.candidates.first, "芙宁娜")
    }

    func testUserDictFilePersistenceRoundtrip() throws {
        let tmpDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputUserDictTest-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }
        let userDictURL = TactAppGroup.userDictURL(in: tmpDir)

        let engine = TactImeEngine(
            dataDictsDir: TactAppGroup.dictsDirectory(in: tmpDir).path,
            installDictsDir: Bundle.main.resourcePath,
            manifestJson: "{}",
            config: ImeV2Config()
        )
        for ch in ["n", "i", "h", "a", "o"] {
            _ = engine.processChar(ch)
        }
        XCTAssertNotNil(engine.commitCandidate(at: 0))
        XCTAssertTrue(engine.saveUserDictFile(at: userDictURL.path))
        XCTAssertTrue(FileManager.default.fileExists(atPath: userDictURL.path))

        let reloaded = TactImeEngine(
            dataDictsDir: TactAppGroup.dictsDirectory(in: tmpDir).path,
            installDictsDir: Bundle.main.resourcePath,
            manifestJson: "{}",
            config: ImeV2Config()
        )
        let merged = reloaded.loadUserDictFile(at: userDictURL.path)
        XCTAssertGreaterThanOrEqual(merged, 1)
    }

    func testDictPackManagerListingToggleAndReset() throws {
        let tmpContainer = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputDictMgrContainer-\(UUID().uuidString)", isDirectory: true)
        let tmpBundle = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputDictMgrBundle-\(UUID().uuidString)", isDirectory: true)
        defer {
            try? FileManager.default.removeItem(at: tmpContainer)
            try? FileManager.default.removeItem(at: tmpBundle)
        }

        let packsDir = tmpBundle.appendingPathComponent("packs", isDirectory: true)
        try FileManager.default.createDirectory(at: packsDir, withIntermediateDirectories: true)
        let builtinJson = """
        {
          "schema_version": 1,
          "packs": [
            {
              "id": "builtin-games",
              "name": "游戏与角色词库（内置）",
              "category": "游戏",
              "version": "0.6.1",
              "updated_at": "2026-12-02T00:00:00Z",
              "filename": "builtin-games.tactdict",
              "sha256": "\(String(repeating: "a", count: 64))",
              "entry_count": 700,
              "enabled": true,
              "priority_bias": -1000,
              "license": "MIT OR Apache-2.0"
            }
          ]
        }
        """
        try Data(builtinJson.utf8).write(to: packsDir.appendingPathComponent("builtin_manifest.json"))

        let initial = DictPackManagerService.listEffectivePacks(containerURL: tmpContainer, bundleResourcePath: tmpBundle.path)
        XCTAssertEqual(initial.count, 1)
        XCTAssertEqual(initial[0].source, .builtin)
        XCTAssertTrue(initial[0].record.enabled)

        try DictPackManagerService.setPackEnabled(packId: "builtin-games", enabled: false, containerURL: tmpContainer, bundleResourcePath: tmpBundle.path)
        let disabled = DictPackManagerService.listEffectivePacks(containerURL: tmpContainer, bundleResourcePath: tmpBundle.path)
        XCTAssertEqual(disabled.count, 1)
        XCTAssertFalse(disabled[0].record.enabled)

        try DictPackManagerService.resetPackToBuiltin(packId: "builtin-games", containerURL: tmpContainer, bundleResourcePath: tmpBundle.path)
        let reset = DictPackManagerService.listEffectivePacks(containerURL: tmpContainer, bundleResourcePath: tmpBundle.path)
        XCTAssertEqual(reset.count, 1)
        XCTAssertTrue(reset[0].record.enabled)
    }

    func testGestureSettingsFeedbackAndToolbarCustomizationRoundtrip() throws {
        // Legacy JSON without new 0.3.1/0.4.0 fields decodes cleanly with sensible defaults.
        let legacyJson = """
        {
          "glideTypingEnabled": true,
          "cursorMoveEnabled": true,
          "cursorFullKeyboard": false,
          "swipeUpSymbolEnabled": true,
          "hapticFeedbackEnabled": true,
          "hapticStrength": "light",
          "glassStyle": "clear"
        }
        """
        let legacyDecoded = try JSONDecoder().decode(GestureSettings.self, from: Data(legacyJson.utf8))
        XCTAssertTrue(legacyDecoded.swipeUpSymbolEnabled)
        XCTAssertFalse(legacyDecoded.glideTypingEnabled, "Legacy configs with both gestures enabled must normalize to mutually exclusive swipe-up mode")
        XCTAssertEqual(legacyDecoded.gestureInputMode, .swipeUpSymbol)
        XCTAssertEqual(legacyDecoded.hapticStrength, .light)
        XCTAssertTrue(legacyDecoded.soundFeedbackEnabled)
        XCTAssertEqual(legacyDecoded.pinyinDisplayMode, .aboveCandidates)
        XCTAssertEqual(legacyDecoded.toolbarActions, KeyboardToolbarAction.defaultActions)
        XCTAssertEqual(legacyDecoded.glassStyle, .clear)

        // Verify mutually exclusive swipe gesture toggles & mode transitions.
        var exclusive = legacyDecoded
        exclusive.setGlideTypingEnabled(true)
        XCTAssertTrue(exclusive.glideTypingEnabled)
        XCTAssertFalse(exclusive.swipeUpSymbolEnabled)
        XCTAssertEqual(exclusive.gestureInputMode, .glideTyping)
        exclusive.setSwipeUpSymbolEnabled(true)
        XCTAssertTrue(exclusive.swipeUpSymbolEnabled)
        XCTAssertFalse(exclusive.glideTypingEnabled)
        XCTAssertEqual(exclusive.gestureInputMode, .swipeUpSymbol)
        exclusive.gestureInputMode = .off
        XCTAssertFalse(exclusive.swipeUpSymbolEnabled)
        XCTAssertFalse(exclusive.glideTypingEnabled)

        // Verify all 5 haptic strength levels and wrap-around cycling.
        XCTAssertEqual(KeyboardHapticStrength.allCases, [.subtle, .light, .medium, .firm, .strong])
        XCTAssertEqual(KeyboardHapticStrength.subtle.nextLevel, .light)
        XCTAssertEqual(KeyboardHapticStrength.light.nextLevel, .medium)
        XCTAssertEqual(KeyboardHapticStrength.medium.nextLevel, .firm)
        XCTAssertEqual(KeyboardHapticStrength.firm.nextLevel, .strong)
        XCTAssertEqual(KeyboardHapticStrength.strong.nextLevel, .subtle)

        // Normalization deduplicates preserving order and caps at 5 actions.
        let capped = KeyboardToolbarAction.normalized([
            .settings, .settings, .clipboard, .languageToggle, .pullClipboard, .pushClipboard, .hapticToggle,
        ])
        XCTAssertEqual(capped, [.settings, .clipboard, .languageToggle, .pullClipboard, .pushClipboard])

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputGestureFeedbackTest-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        let custom = GestureSettings(
            hapticFeedbackEnabled: false,
            hapticStrength: .firm,
            soundFeedbackEnabled: false,
            pinyinDisplayMode: .inlineInInputBox,
            toolbarActions: [.settings, .hapticToggle, .soundToggle, .clipboard],
            glassStyle: .clear
        )
        try custom.save(to: TactAppGroup.gestureSettingsURL(in: tmpRoot))

        let session = KeyboardSessionController(containerURL: tmpRoot)
        XCTAssertEqual(session.settings, custom)

        _ = session.cycleHapticStrength()
        XCTAssertTrue(session.settings.hapticFeedbackEnabled)
        XCTAssertEqual(session.settings.hapticStrength, .firm)
        _ = session.cycleHapticStrength()
        XCTAssertEqual(session.settings.hapticStrength, .strong)
        session.setPinyinDisplayMode(.aboveCandidates)
        XCTAssertEqual(session.settings.pinyinDisplayMode, .aboveCandidates)

        var updated = session.settings
        updated.hapticFeedbackEnabled = true
        updated.soundFeedbackEnabled = true
        try updated.save(to: TactAppGroup.gestureSettingsURL(in: tmpRoot))
        session.reloadSettingsFromAppGroup()
        XCTAssertTrue(session.settings.hapticFeedbackEnabled)
        XCTAssertTrue(session.settings.soundFeedbackEnabled)
        XCTAssertEqual(session.settings.hapticStrength, .strong)
        XCTAssertEqual(session.settings.pinyinDisplayMode, .aboveCandidates)
    }

    func testKeyboardToolbarCustomizationAndQuickMenuPanel() {
        let vc = KeyboardViewController()
        vc.loadViewIfNeeded()
        vc.view.frame = CGRect(x: 0, y: 0, width: 393, height: 280)
        vc.view.layoutIfNeeded()

        let customActions: [KeyboardToolbarAction] = [.settings, .hapticToggle, .soundToggle, .clipboard]
        vc.toolbarView.updateToolbarActions(customActions)
        XCTAssertEqual(vc.toolbarView.visibleActionTypes, customActions)

        XCTAssertFalse(vc.isQuickMenuVisible)
        vc.toolbarDidTapMenu()
        XCTAssertTrue(vc.isQuickMenuVisible)
        XCTAssertTrue(vc.gridView.isHidden)

        vc.quickMenuDidTapCycleHapticStrength()
        vc.quickMenuDidTapTogglePinyinDisplayMode()
        vc.quickMenuDidTapClose()
        XCTAssertFalse(vc.isQuickMenuVisible)
        XCTAssertFalse(vc.gridView.isHidden)

        let initialHaptic = vc.sessionController.settings.hapticFeedbackEnabled
        vc.toolbarDidTapToggleHaptic()
        XCTAssertEqual(vc.sessionController.settings.hapticFeedbackEnabled, !initialHaptic)

        let initialSound = vc.sessionController.settings.soundFeedbackEnabled
        vc.toolbarDidTapToggleSound()
        XCTAssertEqual(vc.sessionController.settings.soundFeedbackEnabled, !initialSound)

        vc.toolbarDidTapToggleHistory()
        XCTAssertTrue(vc.isHistoryVisible)
        vc.historyPanelDidTapClose()
        XCTAssertFalse(vc.isHistoryVisible)
    }

    func testInlinePinyinMarkedTextLifecycle() throws {
        @MainActor final class MarkedTextProxy: KeyboardHostProxy {
            var inserted: [String] = []
            var markedHistory: [String] = []
            var currentMarked: String?
            var unmarkCalls = 0
            var hasFullAccess: Bool { false }
            var needsInputModeSwitchKey: Bool { true }
            func insertText(_ text: String) {
                currentMarked = nil
                inserted.append(text)
            }
            func deleteBackward() { _ = inserted.popLast() }
            func adjustTextPosition(byCharacterOffset offset: Int) {}
            func setMarkedText(_ markedText: String, selectedRange: NSRange) {
                markedHistory.append(markedText)
                currentMarked = markedText.isEmpty ? nil : markedText
            }
            func unmarkText() {
                unmarkCalls += 1
                currentMarked = nil
            }
            func advanceToNextInputMode() {}
        }

        let tmpRoot = FileManager.default.temporaryDirectory
            .appendingPathComponent("TactInputInlineMarkedTest-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: tmpRoot) }

        var cfg = GestureSettings()
        cfg.pinyinDisplayMode = .inlineInInputBox
        try cfg.save(to: TactAppGroup.gestureSettingsURL(in: tmpRoot))

        let proxy = MarkedTextProxy()
        let session = KeyboardSessionController(containerURL: tmpRoot, hostProxy: proxy)

        for ch in ["n", "i", "h", "a", "o"] {
            session.handleCharacterInput(ch)
        }
        XCTAssertNotNil(proxy.currentMarked)
        XCTAssertFalse(proxy.markedHistory.isEmpty)

        for _ in 0..<5 {
            session.handleBackspace()
        }
        XCTAssertEqual(proxy.markedHistory.last, "")
        XCTAssertGreaterThanOrEqual(proxy.unmarkCalls, 1)
        XCTAssertNil(proxy.currentMarked)

        for ch in ["n", "i", "h", "a", "o"] {
            session.handleCharacterInput(ch)
        }
        XCTAssertNotNil(proxy.currentMarked)
        session.selectCandidate(at: 0)
        XCTAssertEqual(proxy.inserted.joined(), "你好")
        XCTAssertNil(proxy.currentMarked)

        session.handleCharacterInput("n")
        session.handleCharacterInput("i")
        XCTAssertNotNil(proxy.currentMarked)
        let prevUnmark = proxy.unmarkCalls
        session.resetComposition()
        XCTAssertNil(proxy.currentMarked)
        XCTAssertGreaterThan(proxy.unmarkCalls, prevUnmark)
    }

    func testPinyinDisplayModeLayoutInCandidateToolbar() {
        let vc = KeyboardViewController()
        vc.loadViewIfNeeded()
        vc.view.frame = CGRect(x: 0, y: 0, width: 393, height: 280)
        vc.view.layoutIfNeeded()

        let ctx = TactImeContext(
            isChinese: true,
            preedit: "nihao",
            segmentedPreedit: "ni'hao",
            candidates: ["你好", "拟好"]
        )
        vc.toolbarView.updatePinyinDisplayMode(.aboveCandidates)
        vc.toolbarView.updateContext(ctx)
        vc.view.layoutIfNeeded()
        XCTAssertTrue(vc.toolbarView.isComposingPreeditStripVisible)

        vc.toolbarView.updatePinyinDisplayMode(.inlineInInputBox)
        vc.view.layoutIfNeeded()
        XCTAssertFalse(vc.toolbarView.isComposingPreeditStripVisible)
    }

    func testExtensionURLOpenerSafelySkipsNonApplicationResponders() {
        final class MockSceneResponder: UIResponder {
            var invoked = false
            @objc(openURL:options:completionHandler:)
            func openURL(_ url: NSURL, options: Any?, completionHandler: ((Bool) -> Void)?) {
                _ = url
                _ = options
                invoked = true
                completionHandler?(false)
            }
        }

        let plainResponder = UIResponder()
        XCTAssertFalse(TactOpenURLFromResponder(plainResponder, TactAppGroup.settingsDeepLinkURL, nil))

        // Pass 1 targets UIApplication only; UIScene fallback passes `nil` (never an NSDictionary).
        let sceneLike = MockSceneResponder()
        XCTAssertFalse(TactOpenURLFromResponder(sceneLike, TactAppGroup.settingsDeepLinkURL, nil))
        XCTAssertFalse(sceneLike.invoked)
    }

    func testUserWordDemoteAndRemoveViaFfi() {
        let engine = TactImeEngine(
            dataDictsDir: nil,
            installDictsDir: Bundle.main.resourcePath,
            manifestJson: "{}",
            config: ImeV2Config()
        )
        for ch in ["n", "i", "h", "a", "o"] {
            _ = engine.processChar(ch)
        }
        let committed = engine.commitCandidate(at: 0)
        XCTAssertEqual(committed, "你好")
        _ = engine.demoteUserWord(code: "nihao", text: "你好")
        _ = engine.removeUserWord(code: "nihao", text: "你好")
        XCTAssertFalse(engine.removeUserWord(code: "nonexistentword", text: "不存在词"))
    }

    func testCandidateBarIsBorderlessAndDropdownTogglesAndCommits() {
        @MainActor final class DropdownProxy: KeyboardHostProxy {
            var inserted: [String] = []
            var hasFullAccess: Bool { false }
            var needsInputModeSwitchKey: Bool { true }
            func insertText(_ text: String) { inserted.append(text) }
            func deleteBackward() { _ = inserted.popLast() }
            func adjustTextPosition(byCharacterOffset offset: Int) {}
            func advanceToNextInputMode() {}
        }

        let vc = KeyboardViewController()
        vc.loadViewIfNeeded()
        vc.view.frame = CGRect(x: 0, y: 0, width: 393, height: 280)
        vc.view.layoutIfNeeded()

        XCTAssertTrue(vc.toolbarView.candidateButtonsHaveNoBordersForTesting)

        let proxy = DropdownProxy()
        vc.sessionController.hostProxy = proxy
        for ch in ["s", "h", "i"] {
            vc.sessionController.handleCharacterInput(ch)
        }
        let all = vc.sessionController.allCandidates(limit: 60)
        XCTAssertGreaterThan(all.count, 4)

        XCTAssertFalse(vc.isCandidateDropdownVisible)
        vc.toolbarDidTapToggleCandidateDropdown()
        XCTAssertTrue(vc.isCandidateDropdownVisible)
        XCTAssertTrue(vc.toolbarView.isCandidateDropdownExpanded)
        XCTAssertTrue(vc.gridView.isHidden)

        vc.candidateDropdownDidSelectCandidate(at: 4)
        XCTAssertEqual(proxy.inserted.joined(), all[4])
        XCTAssertFalse(vc.isCandidateDropdownVisible)
        XCTAssertFalse(vc.gridView.isHidden)
    }

    func testGlideTrailRendersAboveKeycaps() {
        let vc = KeyboardViewController()
        vc.loadViewIfNeeded()
        vc.view.frame = CGRect(x: 0, y: 0, width: 393, height: 280)
        vc.view.layoutIfNeeded()

        XCTAssertTrue(vc.gridView.isGlideTrailAboveKeycaps)
    }

    func testSwipeUpSymbolVariantCatalogAndWYSIWYGCommit() {
        let qVariants = SwipeUpSymbolCatalog.variants(for: "q", isChinese: true)
        XCTAssertEqual(qVariants.first, "1")
        XCTAssertGreaterThanOrEqual(qVariants.count, 5)

        let dVariants = SwipeUpSymbolCatalog.variants(for: "d", isChinese: true)
        XCTAssertTrue(dVariants.contains("¥"))

        let vZh = SwipeUpSymbolCatalog.variants(for: "v", isChinese: true)
        XCTAssertEqual(vZh.first, "。")
        XCTAssertTrue(vZh.contains("……"))

        let vEn = SwipeUpSymbolCatalog.variants(for: "v", isChinese: false)
        XCTAssertEqual(vEn.first, ".")

        @MainActor final class VariantProxy: KeyboardHostProxy {
            var inserted: [String] = []
            var hasFullAccess: Bool { false }
            var needsInputModeSwitchKey: Bool { true }
            func insertText(_ text: String) { inserted.append(text) }
            func deleteBackward() {}
            func adjustTextPosition(byCharacterOffset offset: Int) {}
            func advanceToNextInputMode() {}
        }

        let proxy = VariantProxy()
        let session = KeyboardSessionController(hostProxy: proxy)
        session.handleSwipeVariantSymbol("¥")
        session.handleSwipeVariantSymbol("……")
        XCTAssertEqual(proxy.inserted, ["¥", "……"])
    }

    func testImeIntegratedGlideDecodeChineseAndEnglish() {
        let engine = TactImeEngine(
            dataDictsDir: nil,
            installDictsDir: Bundle.main.resourcePath,
            manifestJson: "{}",
            config: ImeV2Config()
        )
        let keyCenters: [String: CGPoint] = [
            "n": CGPoint(x: 252, y: 135),
            "i": CGPoint(x: 270, y: 27),
            "h": CGPoint(x: 216, y: 81),
            "a": CGPoint(x: 36, y: 81),
            "o": CGPoint(x: 306, y: 27),
            "w": CGPoint(x: 54, y: 27),
            "m": CGPoint(x: 288, y: 135),
            "e": CGPoint(x: 90, y: 27),
            "l": CGPoint(x: 324, y: 81),
        ]
        func stroke(_ keys: [String]) -> [CGPoint] {
            var pts: [CGPoint] = []
            for idx in 0..<(keys.count - 1) {
                let a = keyCenters[keys[idx]]!
                let b = keyCenters[keys[idx + 1]]!
                for step in 0..<5 {
                    let t = CGFloat(step) / 5.0
                    pts.append(CGPoint(x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t))
                }
            }
            if let last = keys.last.flatMap({ keyCenters[$0] }) {
                pts.append(last)
            }
            return pts
        }

        let resNihao = engine.decodeGlidePoints(stroke(["n", "i", "h", "a", "o"]))
        XCTAssertEqual(resNihao.bestCode, "nihao")
        XCTAssertEqual(resNihao.context.candidates.first, "你好")

        engine.reset()
        let resWomen = engine.decodeGlidePoints(stroke(["w", "o", "m", "e", "n"]))
        XCTAssertEqual(resWomen.bestCode, "women")

        _ = engine.setChineseMode(false)
        let resHello = engine.decodeGlidePoints(stroke(["h", "e", "l", "l", "o"]))
        XCTAssertEqual(resHello.bestCode, "hello")
    }

    func testDarkModeKeycapsResolveUniformlyBeforeAnyTouch() {
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 393, height: 268))
        window.overrideUserInterfaceStyle = .dark

        let host = UIView(frame: window.bounds)
        host.overrideUserInterfaceStyle = .dark
        window.addSubview(host)

        let grid = KeyboardGridView(symbols: .empty, glassStyle: .regular)
        // Simulate cold-start order: keys built before attaching to dark-mode host/window.
        grid.configure(layer: .letters, shift: .off, isChinese: true, needsGlobeKey: false)
        host.addSubview(grid)
        NSLayoutConstraint.activate([
            grid.topAnchor.constraint(equalTo: host.topAnchor),
            grid.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            grid.trailingAnchor.constraint(equalTo: host.trailingAnchor),
            grid.bottomAnchor.constraint(equalTo: host.bottomAnchor),
        ])
        window.updateTraitsIfNeeded()
        host.updateTraitsIfNeeded()
        grid.updateTraitsIfNeeded()
        window.layoutIfNeeded()

        XCTAssertEqual(grid.traitCollection.userInterfaceStyle, .dark)
        XCTAssertTrue(grid.allKeycapsHaveZeroBorderForTesting, "Keycaps must have zero border width")
        let alphas = grid.resolvedLetterKeycapAlphas()
        XCTAssertEqual(alphas.count, 26)
        for alpha in alphas {
            XCTAssertLessThanOrEqual(alpha, 0.35, "Dark-mode untouched keycap alpha \(alpha) leaked light-mode white fill")
        }
        let layerAlphas = grid.resolvedLetterKeycapLayerAlphas()
        XCTAssertEqual(layerAlphas.count, 26)
        for layerAlpha in layerAlphas {
            XCTAssertLessThanOrEqual(layerAlpha, 0.35, "Dark-mode CALayer.backgroundColor alpha \(layerAlpha) leaked light-mode white fill")
        }
        let luminances = grid.resolvedLetterKeycapLuminances()
        XCTAssertEqual(luminances.count, 26)
        if let firstLum = luminances.first {
            for lum in luminances {
                XCTAssertEqual(lum, firstLum, accuracy: 0.01, "All 26 dark-mode letter keycaps must have uniform color")
            }
        }
    }

    func testLongCandidatesStaySingleLineWithoutWrapping() {
        let toolbar = CandidateToolbarView(symbols: .empty, pinyinDisplayMode: .aboveCandidates)
        toolbar.frame = CGRect(x: 0, y: 0, width: 393, height: 44)
        let ctx = TactImeContext(
            isChinese: true,
            preedit: "nihaoshijieshurufa",
            segmentedPreedit: "ni'hao'shi'jie'shu'ru'fa",
            candidates: ["你好世界输入法", "端到端加密同步", "测试候选词"]
        )
        toolbar.updateContext(ctx, allCandidates: ctx.candidates)
        toolbar.layoutIfNeeded()

        let check = toolbar.visibleCandidateSingleLineCheckForTesting
        XCTAssertTrue(check.allSingleLine)
        XCTAssertLessThanOrEqual(check.maxButtonHeight, 36.0)
    }

    func testPairingURIRoundtripViaTactCoreBridge() throws {
        let secret = TactCoreBridge.generateRoomSecret()
        let bundle = TactSyncPairingBundle(
            version: 1,
            secret: secret,
            room: "home",
            relayUrl: "wss://tactinput-relay.example.workers.dev/ws",
            relayToken: "tok-123456",
            routing: "lan-first"
        )
        let uri = try TactCoreBridge.encodePairingURI(bundle)
        XCTAssertTrue(uri.hasPrefix("tactinput://pair?"))
        let decoded = try TactCoreBridge.decodePairingURI(uri)
        XCTAssertEqual(decoded.secret, secret)
        XCTAssertEqual(decoded.room, "home")
        XCTAssertEqual(decoded.relayUrl, "wss://tactinput-relay.example.workers.dev/ws")
        XCTAssertEqual(decoded.relayToken, "tok-123456")
        XCTAssertEqual(decoded.routing, "lan-first")

        let legacyJSON = "{\"secret\":\"\(secret)\",\"room\":\"office\",\"relay\":\"wss://r.test/ws\"}"
        let fromJson = try TactCoreBridge.decodePairingURI(legacyJSON)
        XCTAssertEqual(fromJson.secret, secret)
        XCTAssertEqual(fromJson.room, "office")
        XCTAssertEqual(fromJson.relayUrl, "wss://r.test/ws")

        let fromHex = try TactCoreBridge.decodePairingURI(secret.uppercased())
        XCTAssertEqual(fromHex.secret.lowercased(), secret.lowercased())
    }

    func testCompactToolbarButtonSizeLeavesBreathingRoom() {
        XCTAssertLessThanOrEqual(CandidateToolbarView.toolbarButtonDiameterForTesting, 30.0)
    }

    func testLettersRowIncludesSymmetricCommaAndPeriodAndCommitsTopCandidate() {
        let grid = KeyboardGridView(symbols: .empty, glassStyle: .regular)
        grid.configure(layer: .letters, shift: .off, isChinese: true, needsGlobeKey: false)
        XCTAssertEqual(grid.bottomRowTitlesForTesting, ["123", "中/英", "，", "space", "。", "换行"])

        grid.configure(layer: .letters, shift: .off, isChinese: true, needsGlobeKey: true)
        XCTAssertEqual(grid.bottomRowTitlesForTesting, ["123", "globe", "中/英", "，", "space", "。", "换行"])

        grid.configure(layer: .letters, shift: .off, isChinese: false, needsGlobeKey: false)
        XCTAssertEqual(grid.bottomRowTitlesForTesting, ["123", "英/中", ",", "space", ".", "return"])

        @MainActor final class PunctProxy: KeyboardHostProxy {
            var inserted: [String] = []
            var hasFullAccess: Bool { false }
            var needsInputModeSwitchKey: Bool { false }
            func insertText(_ text: String) { inserted.append(text) }
            func deleteBackward() {}
            func adjustTextPosition(byCharacterOffset offset: Int) {}
            func advanceToNextInputMode() {}
        }

        let proxy = PunctProxy()
        let session = KeyboardSessionController(hostProxy: proxy)
        for ch in ["n", "i", "h", "a", "o"] {
            session.handleCharacterInput(ch)
        }
        session.handleCharacterInput("，")
        XCTAssertEqual(proxy.inserted.joined(), "你好，")

        proxy.inserted.removeAll()
        for ch in ["n", "i", "h", "a", "o"] {
            session.handleCharacterInput(ch)
        }
        session.handleCharacterInput("。")
        XCTAssertEqual(proxy.inserted.joined(), "你好。")
    }

    func testCandidateBarUpdatesWithoutFlickerOrRedundantWork() {
        let toolbar = CandidateToolbarView(symbols: .empty, pinyinDisplayMode: .aboveCandidates)
        toolbar.frame = CGRect(x: 0, y: 0, width: 393, height: 44)
        let ctx = TactImeContext(
            isChinese: true,
            preedit: "nihao",
            segmentedPreedit: "ni'hao",
            candidates: ["你好", "拟好"]
        )
        toolbar.updateContext(ctx, allCandidates: ctx.candidates)
        XCTAssertEqual(toolbar.candidateRenderCountForTesting, 1)
        XCTAssertTrue(toolbar.candidateButtonsHaveNoBordersForTesting)

        toolbar.updateContext(ctx, allCandidates: ctx.candidates)
        XCTAssertEqual(toolbar.candidateRenderCountForTesting, 1, "Identical candidate updates should not redraw toolbar")
    }

    func testTouchSensitivityZeroDeadZonesAndAlignedCoordinates() {
        let grid = KeyboardGridView(symbols: .empty, glassStyle: .regular)
        grid.frame = CGRect(x: 0, y: 0, width: 393, height: 220)
        grid.configure(layer: .letters, shift: .off, isChinese: true, needsGlobeKey: false)
        grid.layoutIfNeeded()

        guard let qFrame = grid.slotFrameForTesting(at: 0),
              let wFrame = grid.slotFrameForTesting(at: 1) else {
            XCTFail("Missing q/w key frames")
            return
        }
        // Inter-key gap midpoint between 'q' and 'w' must still resolve cleanly (no dead zone).
        let gapMid = CGPoint(x: (qFrame.maxX + wFrame.minX) * 0.5, y: qFrame.midY)
        let hitIdx = grid.slotIndexForTesting(at: gapMid)
        XCTAssertNotNil(hitIdx, "Gap between keys should snap to nearest key instead of returning nil")

        // Touching the very top edge of 'q' still aligns inside canonical key rect for tact-core.
        let topEdgeQ = CGPoint(x: qFrame.minX + 0.5, y: 1.0)
        let normQ = grid.normalizedPointForTesting(at: topEdgeQ, slotIndex: 0)
        XCTAssertGreaterThanOrEqual(normQ.x, 1.5)
        XCTAssertLessThan(normQ.x, 36.0)
        XCTAssertGreaterThanOrEqual(normQ.y, 1.5)
        XCTAssertLessThan(normQ.y, 54.0)
        _ = wFrame
    }

    func testReturnKeyUpdatesTitleAndProminenceForReturnKeyTypes() {
        let grid = KeyboardGridView(symbols: .empty, glassStyle: .regular)
        let cases: [(type: UIReturnKeyType, zh: String, en: String, prominent: Bool)] = [
            (.default, "换行", "return", false),
            (.send, "发送", "send", true),
            (.search, "搜索", "search", true),
            (.go, "前往", "go", true),
            (.done, "完成", "done", true),
            (.next, "下一项", "next", false),
            (.continue, "继续", "continue", true),
            (.join, "加入", "join", true),
        ]

        for item in cases {
            let zhPres = KeyboardGridView.returnKeyPresentation(for: item.type, isChinese: true)
            XCTAssertEqual(zhPres.title, item.zh)
            XCTAssertEqual(zhPres.prominent, item.prominent)

            let enPres = KeyboardGridView.returnKeyPresentation(for: item.type, isChinese: false)
            XCTAssertEqual(enPres.title, item.en)
            XCTAssertEqual(enPres.prominent, item.prominent)

            grid.configure(layer: .letters, shift: .off, isChinese: true, needsGlobeKey: false, returnKeyType: item.type)
            XCTAssertEqual(grid.bottomRowTitlesForTesting.last, item.zh)

            grid.configure(layer: .letters, shift: .off, isChinese: false, needsGlobeKey: false, returnKeyType: item.type)
            XCTAssertEqual(grid.bottomRowTitlesForTesting.last, item.en)
        }
    }

    func testV081CommercialNounLexiconRanksTop1OnIOS() {
        let engine = TactImeEngine(
            dataDictsDir: nil,
            installDictsDir: Bundle.main.resourcePath,
            manifestJson: "{}",
            config: ImeV2Config()
        )
        for (input, expected) in [
            ("weixin", "微信"),
            ("douyin", "抖音"),
            ("xiaohongshu", "小红书"),
            ("zhifubao", "支付宝"),
            ("ruixing", "瑞幸"),
            ("yingweida", "英伟达"),
        ] {
            engine.reset()
            for ch in input {
                _ = engine.processChar(String(ch))
            }
            let top1 = engine.context().candidates.first
            XCTAssertEqual(top1, expected, "v0.8.1 noun '\(input)' should rank '\(expected)' #1, got '\(top1 ?? "nil")'")
        }
    }

    func testDoubaoAlignedKeyboardHasCleanNonGlassPanelsAndToolbar() {
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 393, height: 280))
        window.overrideUserInterfaceStyle = .dark

        let quickMenu = QuickMenuPanelView()
        let clipboardPanel = ClipboardHistoryPanelView()
        let dropdownPanel = CandidateDropdownPanelView()

        XCTAssertFalse(quickMenu.hasLiquidGlassContainerForTesting, "Keyboard quick menu should use matte Doubao surface instead of Liquid Glass")
        XCTAssertEqual(quickMenu.tileCountForTesting, 8)
        XCTAssertFalse(clipboardPanel.hasLiquidGlassContainerForTesting, "Keyboard clipboard panel should use matte Doubao surface instead of Liquid Glass")
        XCTAssertFalse(dropdownPanel.hasLiquidGlassContainerForTesting, "Keyboard candidate dropdown should use matte Doubao surface instead of Liquid Glass")

        window.addSubview(quickMenu)
        let widthConstraint = quickMenu.widthAnchor.constraint(equalToConstant: 393)
        NSLayoutConstraint.activate([
            quickMenu.topAnchor.constraint(equalTo: window.topAnchor),
            quickMenu.leadingAnchor.constraint(equalTo: window.leadingAnchor),
            widthConstraint,
            quickMenu.heightAnchor.constraint(equalToConstant: 218),
        ])
        window.updateTraitsIfNeeded()
        window.layoutIfNeeded()

        quickMenu.updateState(
            settings: GestureSettings(),
            imeConfig: ImeV2Config(),
            isChinese: true,
            badge: "E2EE 局域网+中继 · 12设备"
        )
        window.layoutIfNeeded()
        XCTAssertTrue(quickMenu.tilesFitWithinBoundsForTesting, "QuickMenu tiles must fit inside 393x218 panel height without vertical overflow")

        widthConstraint.constant = 320
        window.layoutIfNeeded()
        XCTAssertTrue(quickMenu.tilesFitWithinBoundsForTesting, "QuickMenu tiles must fit inside 320x218 panel height without vertical overflow")

        // Verify Doubao 26-key bottom row fits comfortably even on compact 320pt width with Globe key.
        let compactGrid = KeyboardGridView(symbols: .empty, glassStyle: .regular)
        compactGrid.frame = CGRect(x: 0, y: 0, width: 320, height: 232)
        compactGrid.configure(layer: .letters, shift: .off, isChinese: true, needsGlobeKey: true)
        compactGrid.layoutIfNeeded()
        let bottomStartIdx = 10 + 9 + 9
        let bottomTitleCount = compactGrid.bottomRowTitlesForTesting.count
        XCTAssertEqual(bottomTitleCount, 7)
        for offset in 0..<bottomTitleCount {
            let f = compactGrid.slotFrameForTesting(at: bottomStartIdx + offset)
            XCTAssertNotNil(f)
            XCTAssertGreaterThan(f?.width ?? 0, 20.0)
        }
        // Space key sits at index 4 in bottom row [123, globe, 中/英, comma, space, period, return]
        XCTAssertGreaterThanOrEqual(compactGrid.slotFrameForTesting(at: bottomStartIdx + 4)?.width ?? 0, 95.0)

        // Verify compact 320pt toolbar fits menu + max 5 actions + dismiss without overflow.
        let fiveActions: [KeyboardToolbarAction] = [
            .clipboard, .scriptToggle, .hapticToggle, .soundToggle, .settings,
        ]
        let compactToolbar = CandidateToolbarView(symbols: .empty, actions: fiveActions)
        window.addSubview(compactToolbar)
        NSLayoutConstraint.activate([
            compactToolbar.topAnchor.constraint(equalTo: quickMenu.bottomAnchor),
            compactToolbar.leadingAnchor.constraint(equalTo: window.leadingAnchor, constant: 4),
            compactToolbar.widthAnchor.constraint(equalToConstant: 312),
            compactToolbar.heightAnchor.constraint(equalToConstant: 44),
        ])
        window.layoutIfNeeded()
        XCTAssertEqual(compactToolbar.visibleActionTypes.count, 5)
        XCTAssertEqual(compactToolbar.frame.width, 312.0, accuracy: 0.5)
    }

    func testV082SimplifiedTraditionalScriptIsolationViaFfiAndConfig() throws {
        // Legacy JSON missing `chinese_script` defaults to Simplified.
        let legacyDecoded = try JSONDecoder().decode(ImeV2Config.self, from: Data("{}".utf8))
        XCTAssertEqual(legacyDecoded.chinese_script, .simplified)

        var tradConfig = ImeV2Config()
        tradConfig.chinese_script = .traditional
        let encoded = try JSONEncoder().encode(tradConfig)
        let roundtrip = try JSONDecoder().decode(ImeV2Config.self, from: encoded)
        XCTAssertEqual(roundtrip.chinese_script, .traditional)

        let engine = TactImeEngine(
            dataDictsDir: nil,
            installDictsDir: Bundle.main.resourcePath,
            manifestJson: "{}",
            config: tradConfig
        )
        _ = engine.setPreedit("zhongguo")
        XCTAssertEqual(engine.context().candidates.first, "中國")
        _ = engine.setPreedit("diannao")
        XCTAssertEqual(engine.context().candidates.first, "電腦")

        var simpConfig = tradConfig
        simpConfig.chinese_script = .simplified
        engine.updateConfig(simpConfig)
        _ = engine.setPreedit("zhongguo")
        XCTAssertEqual(engine.context().candidates.first, "中国")
    }

    func testAppThemeModeMatchesPCV090Schema() throws {
        let legacyDecoded = try JSONDecoder().decode(AppSettings.self, from: Data("{}".utf8))
        XCTAssertEqual(legacyDecoded.app_theme, .system)

        let darkJson = "{\"app_theme\":\"dark\"}"
        let darkDecoded = try JSONDecoder().decode(AppSettings.self, from: Data(darkJson.utf8))
        XCTAssertEqual(darkDecoded.app_theme, .dark)

        let lightJson = "{\"app_theme\":\"light\"}"
        let lightDecoded = try JSONDecoder().decode(AppSettings.self, from: Data(lightJson.utf8))
        XCTAssertEqual(lightDecoded.app_theme, .light)
    }

    func testKeycapOpticalAlignmentAndCleanSpaceLabel() {
        let grid = KeyboardGridView(symbols: .empty, glassStyle: .regular)
        grid.frame = CGRect(x: 0, y: 0, width: 393, height: 232)
        grid.configure(layer: .letters, shift: .off, isChinese: true, needsGlobeKey: false)
        XCTAssertEqual(grid.spaceKeyTitleForTesting, "空格")
        XCTAssertFalse(grid.isShiftActiveStyleForTesting)

        grid.configure(layer: .letters, shift: .shifted, isChinese: false, needsGlobeKey: false)
        XCTAssertEqual(grid.spaceKeyTitleForTesting, "space")
        XCTAssertTrue(grid.isShiftActiveStyleForTesting)
    }
}
