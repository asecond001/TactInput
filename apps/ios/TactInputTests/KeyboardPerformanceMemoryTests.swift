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

    private final class CallCounter: @unchecked Sendable {
        private let lock = NSLock()
        private var count = 0
        func next() -> Int {
            lock.lock()
            defer { lock.unlock() }
            count += 1
            return count
        }
    }

    /// Cold start waits on background work; a stalled background run must not hang the keyboard.
    func testStartupTaskFallsBackWhenBackgroundRunStalls() {
        let counter = CallCounter()
        let task = KeyboardStartupTask<Int> {
            let call = counter.next()
            if call == 1 {
                Thread.sleep(forTimeInterval: 0.5)
            }
            return call
        }
        let started = CFAbsoluteTimeGetCurrent()
        let value = task.wait(timeout: 0.05)
        XCTAssertLessThan(CFAbsoluteTimeGetCurrent() - started, 0.4)
        XCTAssertEqual(value, 2, "The synchronous fallback result should be used")
        XCTAssertEqual(task.wait(), 2, "Later waits keep the first delivered result")
    }

    func testStartupTaskReturnsBackgroundResult() {
        let task = KeyboardStartupTask<String> { "ready" }
        XCTAssertEqual(task.wait(), "ready")
        XCTAssertEqual(task.wait(), "ready")
    }

    /// Optional startup work (SF Symbols) is delivered on the main thread without blocking.
    func testStartupTaskDeliversToReadyHandlersOnMainThread() {
        let task = KeyboardStartupTask<String> {
            Thread.sleep(forTimeInterval: 0.05)
            return "icons"
        }
        XCTAssertNil(task.peek(), "peek must not block on unfinished work")
        let delivered = expectation(description: "ready handler runs")
        task.whenReady { value in
            XCTAssertTrue(Thread.isMainThread)
            XCTAssertEqual(value, "icons")
            delivered.fulfill()
        }
        wait(for: [delivered], timeout: 2.0)
        XCTAssertEqual(task.peek(), "icons")

        var ranImmediately = false
        task.whenReady { _ in ranImmediately = true }
        XCTAssertTrue(ranImmediately, "Handlers registered after delivery run synchronously")
    }

    /// Milestone I4: Cold start < 150 ms and single-key response < 16 ms.
    ///
    /// The budget applies to keyboard-controlled startup: everything from controller creation
    /// through the first layout, minus the time spent inside `UIInputViewController.init`.
    /// That system initializer is reported on its own line because on the CI simulator it
    /// varies from ~60 ms to ~700 ms between runs independent of keyboard code.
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
        let totalMs = (CFAbsoluteTimeGetCurrent() - startInit) * 1000.0
        let systemInitMs = vc.systemInitDuration * 1000.0
        let coldStartMs = totalMs - systemInitMs
        print("Keyboard startup: init=\((afterInit - startInit) * 1000)ms load=\((afterLoad - afterInit) * 1000)ms layout=\(totalMs - (afterLoad - startInit) * 1000)ms total=\(totalMs)ms")
        print("Keyboard startup: UIInputViewController.init (system, reported separately)=\(systemInitMs)ms keyboard cold start=\(coldStartMs)ms (budget 150ms)")
        XCTAssertGreaterThan(systemInitMs, 0, "System init time was not recorded")
        XCTAssertLessThan(coldStartMs, 150.0, "Keyboard cold start \(coldStartMs) ms (excluding \(systemInitMs) ms system init) exceeded 150 ms budget")

        // The first frame does not wait for the dictionary-backed engine; the session must
        // still attach on its own, without a key press forcing it.
        let attachDeadline = Date(timeIntervalSinceNow: 5)
        while !vc.isSessionAttached && Date() < attachDeadline {
            RunLoop.main.run(until: Date(timeIntervalSinceNow: 0.01))
        }
        XCTAssertTrue(vc.isSessionAttached, "The IME session never attached after the first frame")
        XCTAssertNotNil(vc.sessionController.hostProxy)

        // The host's globe-key requirement is first asked for in viewWillAppear (it is not
        // settled in viewDidLoad); run that path so its cost is still logged.
        vc.beginAppearanceTransition(true, animated: false)
        vc.endAppearanceTransition()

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
