#import "TactExtensionURLOpener.h"
#import <objc/message.h>

typedef void (*TactOpenURLAppFn)(
    id,
    SEL,
    NSURL *,
    NSDictionary *,
    void (^ _Nullable)(BOOL)
);

typedef void (*TactOpenURLSceneFn)(
    id,
    SEL,
    NSURL *,
    id _Nullable,
    void (^ _Nullable)(BOOL)
);

BOOL TactOpenURLFromResponder(
    UIResponder *startResponder,
    NSURL *url,
    void (^ _Nullable completion)(BOOL success)
) {
    SEL openSel = NSSelectorFromString(@"openURL:options:completionHandler:");
    Class uiAppClass = NSClassFromString(@"UIApplication");
    Class uiSceneClass = NSClassFromString(@"UIScene");

    // Pass 1: Locate UIApplication explicitly so we never hand an NSDictionary to UIScene.
    UIResponder *responder = startResponder;
    while (responder != nil) {
        if (uiAppClass != Nil &&
            [responder isKindOfClass:uiAppClass] &&
            [responder respondsToSelector:openSel]) {
            @try {
                TactOpenURLAppFn fn = (TactOpenURLAppFn)objc_msgSend;
                fn(responder, openSel, url, @{}, completion);
                return YES;
            } @catch (NSException *_) {
                if (completion != nil) {
                    completion(NO);
                }
                return NO;
            }
        }
        responder = responder.nextResponder;
    }

    // Pass 2: Fallback to UIScene, passing nil for UISceneOpenExternalURLOptions *.
    responder = startResponder;
    while (responder != nil) {
        if (uiSceneClass != Nil &&
            [responder isKindOfClass:uiSceneClass] &&
            [responder respondsToSelector:openSel]) {
            @try {
                TactOpenURLSceneFn fn = (TactOpenURLSceneFn)objc_msgSend;
                fn(responder, openSel, url, nil, completion);
                return YES;
            } @catch (NSException *_) {
                if (completion != nil) {
                    completion(NO);
                }
                return NO;
            }
        }
        responder = responder.nextResponder;
    }

    return NO;
}
