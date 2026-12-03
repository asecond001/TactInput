#import <UIKit/UIKit.h>

NS_ASSUME_NONNULL_BEGIN

/// Safely opens a URL from a keyboard extension by traversing the responder chain and
/// invoking `openURL:options:completionHandler:` via `objc_msgSend` (arm64e PAC-safe,
/// iOS 18+/26 compliant, `APPLICATION_EXTENSION_API_ONLY = YES` compatible).
/// Targets `UIApplication` (passing `@{}`) before falling back to `UIScene` (passing `nil`)
/// so `UIScene` is never passed an `NSDictionary`.
BOOL TactOpenURLFromResponder(
    UIResponder *startResponder,
    NSURL *url,
    void (^ _Nullable completion)(BOOL success)
);

NS_ASSUME_NONNULL_END
