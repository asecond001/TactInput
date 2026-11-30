import SwiftUI

struct RootTabView: View {
    @EnvironmentObject private var appState: AppState

    var body: some View {
        TabView {
            OverviewView()
                .tabItem {
                    Label("开始使用", systemImage: "house.fill")
                }

            HistoryView()
                .tabItem {
                    Label("剪贴板历史", systemImage: "doc.on.clipboard")
                }

            SyncSettingsView()
                .tabItem {
                    Label("多设备同步", systemImage: "arrow.triangle.2.circlepath.circle")
                }

            KeyboardAndUpdatesView()
                .tabItem {
                    Label("设置与更新", systemImage: "slider.horizontal.3")
                }
        }
    }
}
