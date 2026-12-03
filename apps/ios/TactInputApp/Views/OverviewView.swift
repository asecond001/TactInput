import SwiftUI

struct OverviewView: View {
    @EnvironmentObject private var appState: AppState
    @State private var sandboxText: String = ""

    private let primaryBlue = Color(red: 0.145, green: 0.388, blue: 0.922)
    private let successGreen = Color(red: 0.02, green: 0.59, blue: 0.41)

    var body: some View {
        NavigationStack {
            ScrollView {
                TactGlassContainer(spacing: 16) {
                    VStack(alignment: .leading, spacing: 16) {
                        brandHeader
                        keyboardStatusCard
                        quickStartSandboxCard
                        syncServiceCard
                    }
                    .padding(.horizontal, 16)
                    .padding(.vertical, 12)
                }
            }
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("概览")
            .navigationBarTitleDisplayMode(.large)
        }
    }

    private var brandHeader: some View {
        HStack(spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(primaryBlue)
                    .frame(width: 42, height: 42)
                Text("T")
                    .font(.system(size: 20, weight: .bold, design: .rounded))
                    .foregroundStyle(.white)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text("TactInput")
                    .font(.title3.weight(.bold))
                Text("v\(TactAppGroup.appVersion)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            HStack(spacing: 5) {
                Image(systemName: "checkmark.shield.fill")
                    .font(.caption)
                Text("纯离线内核")
                    .font(.caption2.weight(.semibold))
            }
            .foregroundStyle(successGreen)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .tactLiquidGlassPill(tint: successGreen, interactive: false)
        }
        .padding(14)
        .tactLiquidGlassCard(cornerRadius: 20)
    }

    private var keyboardStatusCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Circle()
                    .fill(appState.keyboardInstalled ? Color.green : Color.orange)
                    .frame(width: 9, height: 9)
                Text("系统键盘")
                    .font(.headline)
                Spacer()
                Text(appState.keyboardInstalled ? "已启用" : "待添加")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(appState.keyboardInstalled ? successGreen : .orange)
            }

            if !appState.keyboardInstalled {
                Text("设置 → 通用 → 键盘 → 添加新键盘")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }

            HStack(spacing: 10) {
                Button {
                    appState.openSystemKeyboardSettings()
                } label: {
                    Label(appState.keyboardInstalled ? "键盘权限设置" : "前往添加键盘", systemImage: "keyboard")
                }
                .tactGlassButton(prominent: !appState.keyboardInstalled)

                Button {
                    appState.refreshKeyboardStatus()
                } label: {
                    Label("刷新", systemImage: "arrow.clockwise")
                }
                .tactGlassButton()
            }
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }

    private var quickStartSandboxCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("输入测试")
                .font(.headline)

            TextField("在此测试输入...", text: $sandboxText, axis: .vertical)
                .lineLimit(2...4)
                .padding(12)
                .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }

    private var syncServiceCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Circle()
                    .fill(appState.syncStatus.serviceRunning ? Color.green : Color.gray)
                    .frame(width: 9, height: 9)
                Text("剪贴板同步")
                    .font(.headline)
                Spacer()
                Text(appState.syncStatus.serviceRunning ? "运行中" : "已停止")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(appState.syncStatus.serviceRunning ? successGreen : .secondary)
            }

            Text("历史 \(appState.syncStatus.historyCount) 条  ·  收 \(appState.syncStatus.inboundPackets) / 发 \(appState.syncStatus.outboundPackets)")
                .font(.caption)
                .foregroundStyle(.secondary)

            HStack(spacing: 10) {
                Button {
                    appState.toggleSyncService()
                } label: {
                    Label(
                        appState.syncStatus.serviceRunning ? "停止服务" : "启动服务",
                        systemImage: appState.syncStatus.serviceRunning ? "stop.circle" : "play.circle.fill"
                    )
                }
                .tactGlassButton(prominent: !appState.syncStatus.serviceRunning)

                Button {
                    appState.drainKeyboardOutbox()
                    appState.reloadHistoryFromDisk()
                    appState.refreshKeyboardStatus()
                } label: {
                    Label("刷新", systemImage: "arrow.clockwise")
                }
                .tactGlassButton()
            }

            Toggle("启动应用时自动同步", isOn: $appState.appSettings.auto_start_sync)
                .font(.subheadline)
                .onChange(of: appState.appSettings.auto_start_sync) { _, _ in
                    appState.saveAppSettings()
                }
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }
}
