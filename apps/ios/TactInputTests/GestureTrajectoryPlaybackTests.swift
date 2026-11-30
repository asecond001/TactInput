import XCTest
@testable import TactInput

final class GestureTrajectoryPlaybackTests: XCTestCase {
    private struct ExpectedFixture: Decodable {
        struct ExpectedEvent: Decodable {
            let type: String
            let key_id: String?
            let label: String?
            let symbol: String?
            let delta: Int32?
            let keys_traversed: [String]?
            let best_word: String?
        }
        let name: String
        let expected_events: [ExpectedEvent]
    }

    func testAllRepositoryTrajectoriesReplayIdenticallyOnIOS() throws {
        let bundle = Bundle(for: Self.self)
        let urls = (bundle.urls(forResourcesWithExtension: "json", subdirectory: "trajectories") ?? [])
            + (bundle.urls(forResourcesWithExtension: "json", subdirectory: nil)?.filter { $0.lastPathComponent.hasPrefix("0") } ?? [])

        let uniqueURLs = Dictionary(grouping: urls, by: \.lastPathComponent).compactMapValues(\.first).values.sorted { $0.lastPathComponent < $1.lastPathComponent }
        XCTAssertGreaterThanOrEqual(uniqueURLs.count, 8, "Expected all 8 trajectory fixtures in test bundle")

        let engine = TactGestureEngine()
        for url in uniqueURLs {
            let json = try String(contentsOf: url, encoding: .utf8)
            let parsed = try JSONDecoder().decode(ExpectedFixture.self, from: Data(json.utf8))
            let actual = try engine.replayTrajectoryJSON(json)

            XCTAssertEqual(actual.count, parsed.expected_events.count, "Event count mismatch in \(url.lastPathComponent)")
            for (act, exp) in zip(actual, parsed.expected_events) {
                switch (act, exp.type) {
                case let (.tap(k, l), "tap"):
                    XCTAssertEqual(k, exp.key_id)
                    XCTAssertEqual(l, exp.label)
                case let (.swipeUpSymbol(k, sym), "swipe_up_symbol"):
                    XCTAssertEqual(k, exp.key_id)
                    XCTAssertEqual(sym, exp.symbol)
                case let (.cursorMove(d), "cursor_move"):
                    XCTAssertEqual(d, exp.delta)
                case (.cursorMoveEnd, "cursor_move_end"):
                    break
                case let (.glideUpdate(keys), "glide_update"):
                    XCTAssertEqual(keys, exp.keys_traversed ?? [])
                case let (.glideCommit(word, _), "glide_commit"):
                    XCTAssertEqual(word, exp.best_word)
                case (.ignored, "ignored"):
                    break
                default:
                    XCTFail("Event mismatch in \(url.lastPathComponent): got \(act) expected \(exp.type)")
                }
            }
        }
    }
}
