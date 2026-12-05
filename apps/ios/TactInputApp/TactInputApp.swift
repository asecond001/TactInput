import SwiftUI
import UIKit

final class TactAppDelegate: NSObject, UIApplicationDelegate {
    weak var appState: AppState?

    func application(
        _ application: UIApplication,
        didReceiveRemoteNotification userInfo: [AnyHashable: Any],
        fetchCompletionHandler completionHandler: @escaping (UIBackgroundFetchResult) -> Void
    ) {
        Task { @MainActor in
            guard let appState else {
                completionHandler(.noData)
                return
            }
            if !appState.syncService.isRunning,
               let secret = appState.daemonConfig.secret?.trimmingCharacters(in: .whitespacesAndNewlines),
               !secret.isEmpty {
                appState.startSyncService()
            }
            appState.drainKeyboardOutbox()
            appState.reloadHistoryFromDisk()
            completionHandler(.newData)
        }
    }
}

@main
struct TactInputApp: App {
    @UIApplicationDelegateAdaptor(TactAppDelegate.self) private var appDelegate
    @StateObject private var appState = AppState()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootTabView()
                .environmentObject(appState)
                .preferredColorScheme(appState.appSettings.app_theme.preferredColorScheme)
                .onAppear {
                    appDelegate.appState = appState
                }
                .onOpenURL { url in
                    appState.handleDeepLink(url)
                }
                .onChange(of: scenePhase) { _, newPhase in
                    if newPhase == .active {
                        appState.refreshKeyboardStatus()
                        appState.reloadSharedSettingsFromDisk()
                        appState.drainKeyboardOutbox()
                        appState.reloadHistoryFromDisk()
                    }
                }
        }
    }
}
