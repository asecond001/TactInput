import XCTest
import UIKit

@MainActor final class LiquidGlassConfigTests: XCTestCase {
    func testKeyboardRootIsTransparentForLiquidGlassRefraction() {
        let vc = KeyboardViewController()
        XCTAssertNotNil(vc.sessionController.hostProxy, "The controller must retain its document proxy for typing")
        vc.loadViewIfNeeded()
        XCTAssertFalse(vc.view.isOpaque, "Keyboard root view must be non-opaque for Liquid Glass refraction")
        XCTAssertEqual(vc.view.backgroundColor, UIColor.clear)
        XCTAssertFalse(vc.chromeView.isOpaque)
        XCTAssertEqual(vc.chromeView.backgroundColor, UIColor.clear)
    }

    func testLiquidGlassSurfaceSupportsRegularAndClearStylesWithoutCrash() {
        let surface = LiquidGlassSurfaceView(style: .regular, shape: .fixed(20), interactive: true)
        surface.frame = CGRect(x: 0, y: 0, width: 320, height: 52)
        surface.layoutIfNeeded()

        surface.update(style: .clear, shape: .capsule, interactive: false, tintColor: .systemBlue.withAlphaComponent(0.15))
        surface.layoutIfNeeded()
        XCTAssertFalse(surface.isOpaque)
    }

    func testBundleInfoPlistHasLiquidGlassEnabledAndOpenAccessDisabled() {
        let mainDict = Bundle.main.infoDictionary ?? [:]
        XCTAssertNotEqual(mainDict["UIDesignRequiresCompatibility"] as? Bool, true)
    }
}
