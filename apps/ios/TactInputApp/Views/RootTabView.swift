import SwiftUI

struct RootTabView: View {
    @EnvironmentObject private var appState: AppState

    var body: some View {
        TabView(selection: $appState.selectedTab) {
            OverviewView()
                .tabItem {
                    Label("概览", systemImage: "house.fill")
                }
                .tag(0)

            HistoryView()
                .tabItem {
                    Label("剪贴板", systemImage: "doc.on.clipboard")
                }
                .tag(1)

            SyncSettingsView()
                .tabItem {
                    Label("同步", systemImage: "arrow.triangle.2.circlepath.circle")
                }
                .tag(2)

            KeyboardAndUpdatesView()
                .tabItem {
                    Label("设置", systemImage: "slider.horizontal.3")
                }
                .tag(3)
        }
    }
}
