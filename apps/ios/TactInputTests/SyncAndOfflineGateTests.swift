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
    }
}
