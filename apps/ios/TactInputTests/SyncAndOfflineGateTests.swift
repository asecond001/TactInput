import XCTest
@testable import TactInput

final class SyncAndOfflineGateTests: XCTestCase {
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
        final class MockProxy: KeyboardHostProxy {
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
}
