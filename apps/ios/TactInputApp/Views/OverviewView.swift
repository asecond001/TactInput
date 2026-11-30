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
            .navigationTitle("开始使用")
            .navigationBarTitleDisplayMode(.large)
        }
    }

    private var brandHeader: some View {
        HStack(spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(primaryBlue)
                    .frame(width: 44, height: 44)
                Text("T")
                    .font(.system(size: 22, weight: .bold, design: .rounded))
                    .foregroundStyle(.white)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text("TactInput")
                    .font(.title3.weight(.bold))
                Text("v\(TactAppGroup.appVersion) · 离线安全")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            HStack(spacing: 5) {
                Image(systemName: "checkmark.shield.fill")
                    .font(.caption)
                Text("纯离线内核 · 零联网权限")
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
                Text("输入法状态")
                    .font(.headline)
                Spacer()
                Text(appState.keyboardInstalled ? "已启用" : "待添加")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(appState.keyboardInstalled ? successGreen : .orange)
            }

            Text(appState.keyboardInstalled
                 ? "TactInput 拼音键盘已在系统输入法中激活，可离线使用完整拼音、滑动三功能与本地词库。"
                 : "请前往「设置 → 通用 → 键盘 → 键盘 → 添加新键盘」启用 TactInput 拼音（无需开启「允许完全访问」即可离线打字）。")
                .font(.subheadline)
                .foregroundStyle(.secondary)

            HStack(spacing: 10) {
                Button {
                    appState.openSystemKeyboardSettings()
                } label: {
                    Label("前往系统设置添加键盘", systemImage: "keyboard.badge.ellipsis")
                }
                .tactGlassButton(prominent: !appState.keyboardInstalled)

                Button {
                    appState.refreshKeyboardStatus()
                    appState.statusMessage = "已刷新系统输入法启用状态"
                } label: {
                    Label("刷新状态", systemImage: "arrow.clockwise")
                }
                .tactGlassButton()
            }
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }

    private var quickStartSandboxCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("快速上手 & 体验区")
                .font(.headline)

            VStack(alignment: .leading, spacing: 6) {
                Label("长按地球键切换至「TactInput 拼音」", systemImage: "globe")
                Label("单键上滑输入数字/标点（垂直夹角 < 30°）", systemImage: "arrow.up.circle")
                Label("跨 3 键滑行自动进入 Glide Typing 滑动输入", systemImage: "scribble.variable")
                Label("空格键左右滑动精确移动光标，工具栏一键同步剪贴板", systemImage: "cursorarrow.motionlines")
            }
            .font(.subheadline)
            .foregroundStyle(.secondary)

            TextField("切换到 TactInput 后，可在此直接打字体验（例如输入 nihao）...", text: $sandboxText, axis: .vertical)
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
                Text("后台剪贴板同步服务")
                    .font(.headline)
            }

            Text(appState.syncStatus.overviewStatusText)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(appState.syncStatus.serviceRunning ? successGreen : .primary)

            Text("设备：\(appState.daemonConfig.device_id ?? "ios")  |  历史条数：\(appState.syncStatus.historyCount)  |  收发包：\(appState.syncStatus.inboundPackets) / \(appState.syncStatus.outboundPackets)")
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
                    appState.statusMessage = "已刷新同步状态与本地历史"
                } label: {
                    Label("刷新状态", systemImage: "arrow.clockwise")
                }
                .tactGlassButton()
            }

            Toggle("启动应用时自动连接同步服务", isOn: $appState.appSettings.auto_start_sync)
                .font(.subheadline)
                .onChange(of: appState.appSettings.auto_start_sync) { _, _ in
                    appState.saveAppSettings()
                }

            Text(appState.statusMessage)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        .padding(16)
        .tactLiquidGlassCard(cornerRadius: 20)
    }
}
