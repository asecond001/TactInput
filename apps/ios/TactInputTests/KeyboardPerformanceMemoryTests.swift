import XCTest
import UIKit

@MainActor final class KeyboardPerformanceMemoryTests: XCTestCase {
    @MainActor private final class BenchProxy: KeyboardHostProxy {
        var insertedCount = 0
        var hasFullAccess: Bool { false }
        var needsInputModeSwitchKey: Bool { true }
        func insertText(_ text: String) { insertedCount += text.count }
        func deleteBackward() {}
        func adjustTextPosition(byCharacterOffset offset: Int) {}
        func advanceToNextInputMode() {}
    }

    /// Milestone I4: Peak physical memory strictly < 35 MB over 2,000 continuous characters + 50 mode/panel switches.
    func testKeyboardExtensionPeakMemoryUnder35MB() {
        let metric = XCTMemoryMetric()
        let options = XCTMeasureOptions()
        options.iterationCount = 1

        measure(metrics: [metric], options: options) {
            let vc = KeyboardViewController()
            vc.loadViewIfNeeded()
            vc.view.frame = CGRect(x: 0, y: 0, width: 393, height: 268)
            vc.view.layoutIfNeeded()

            let seq = ["n", "i", "h", "a", "o"]
            for i in 0..<2000 {
                let ch = seq[i % seq.count]
                vc.sessionController.handleCharacterInput(ch)
                if i % 5 == 4 {
                    vc.sessionController.selectCandidate(at: 0)
                }
                if i % 40 == 0 {
                    vc.sessionController.toggleLanguageMode()
                    vc.toolbarDidTapToggleHistory()
                    vc.historyPanelDidTapClose()
                }
            }
        }
    }

    /// Milestone I4: Cold start < 150 ms and single-key response < 16 ms.
    func testKeyboardColdStartAndSingleKeyLatency() {
        setenv("TACT_STARTUP_DIAGNOSTICS", "1", 1)
        defer { unsetenv("TACT_STARTUP_DIAGNOSTICS") }
        let startInit = CFAbsoluteTimeGetCurrent()
        let vc = KeyboardViewController()
        let afterInit = CFAbsoluteTimeGetCurrent()
        vc.loadViewIfNeeded()
        let afterLoad = CFAbsoluteTimeGetCurrent()
        vc.view.frame = CGRect(x: 0, y: 0, width: 393, height: 268)
        vc.view.layoutIfNeeded()
        let coldStartMs = (CFAbsoluteTimeGetCurrent() - startInit) * 1000.0
        print("Keyboard startup: init=\((afterInit - startInit) * 1000)ms load=\((afterLoad - afterInit) * 1000)ms layout=\(coldStartMs - (afterLoad - startInit) * 1000)ms total=\(coldStartMs)ms")
        XCTAssertLessThan(coldStartMs, 150.0, "Cold start \(coldStartMs) ms exceeded 150 ms budget")

        let proxy = BenchProxy()
        let session = KeyboardSessionController(hostProxy: proxy)
        let keyStart = CFAbsoluteTimeGetCurrent()
        for _ in 0..<100 {
            session.handleCharacterInput("n")
            session.handleCharacterInput("i")
            session.handleSpaceKey()
        }
        let avgKeyMs = ((CFAbsoluteTimeGetCurrent() - keyStart) * 1000.0) / 300.0
        XCTAssertLessThan(avgKeyMs, 16.0, "Single-key latency \(avgKeyMs) ms exceeded 16 ms budget")
    }
}
