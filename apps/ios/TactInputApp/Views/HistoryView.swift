import SwiftUI

struct HistoryView: View {
    @EnvironmentObject private var appState: AppState
    @State private var selectedEntry: ClipboardHistoryItem?
    @State private var manualText: String = ""
    @State private var showManualSheet = false
    @State private var confirmClear = false

    var body: some View {
        NavigationStack {
            VStack(spacing: 12) {
                topActionCard
                historyListCard
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("剪贴板历史")
            .navigationBarTitleDisplayMode(.large)
            .searchable(text: $appState.historySearchQuery, prompt: "输入关键词或来源设备筛选记录...")
            .toolbar {
                ToolbarItemGroup(placement: .topBarTrailing) {
                    Button {
                        appState.drainKeyboardOutbox()
                        appState.reloadHistoryFromDisk()
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    Button(role: .destructive) {
                        confirmClear = true
                    } label: {
                        Image(systemName: "trash")
                    }
                    .disabled(appState.historyItems.isEmpty)
                }
            }
            .confirmationDialog("确定要清空全部本地加密剪贴板历史记录吗？", isPresented: $confirmClear, titleVisibility: .visible) {
                Button("清空全部", role: .destructive) {
                    appState.clearAllHistory()
                }
                Button("取消", role: .cancel) {}
            }
            .sheet(item: $selectedEntry) { item in
                HistoryDetailSheet(item: item)
            }
            .sheet(isPresented: $showManualSheet) {
                ManualPushSheet(text: $manualText) { text in
                    appState.pushManualText(text)
                    manualText = ""
                    showManualSheet = false
                }
            }
        }
    }

    private var topActionCard: some View {
        TactGlassContainer(spacing: 10) {
            HStack(spacing: 10) {
                Button {
                    appState.pushSystemPasteboardNow()
                } label: {
                    Label("从剪贴板加密同步", systemImage: "doc.on.clipboard.fill")
                        .frame(maxWidth: .infinity)
                }
                .tactGlassButton(prominent: true)

                Button {
                    showManualSheet = true
                } label: {
                    Label("发送文本", systemImage: "paperplane")
                }
                .tactGlassButton()
            }
            .padding(12)
            .tactLiquidGlassCard(cornerRadius: 18)
        }
    }

    private var historyListCard: some View {
        Group {
            if appState.filteredHistory.isEmpty {
                VStack(spacing: 10) {
                    Image(systemName: "lock.doc")
                        .font(.largeTitle)
                        .foregroundStyle(.secondary)
                    Text(appState.historyItems.isEmpty ? "暂无本地加密剪贴板记录" : "没有匹配的搜索结果")
                        .font(.headline)
                    Text("所有历史记录均通过 XChaCha20-Poly1305 按行加密保存在 App Group 共享容器，仅当前设备在内存中解密。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(24)
                .tactLiquidGlassCard(cornerRadius: 20)
            } else {
                List {
                    ForEach(appState.filteredHistory) { item in
                        Button {
                            selectedEntry = item
                        } label: {
                            VStack(alignment: .leading, spacing: 6) {
                                Text(item.singleLinePreview)
                                    .font(.body.weight(.medium))
                                    .foregroundStyle(.primary)
                                    .lineLimit(2)
                                HStack {
                                    Text(item.sourceLabel)
                                        .font(.caption2.weight(.semibold))
                                        .padding(.horizontal, 8)
                                        .padding(.vertical, 3)
                                        .background(Color.accentColor.opacity(0.14), in: Capsule())
                                    Spacer()
                                    Text(formatTimestamp(item.createdAtMs))
                                        .font(.caption2)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .padding(.vertical, 4)
                        }
                        .swipeActions(edge: .trailing) {
                            Button(role: .destructive) {
                                appState.deleteHistoryEntry(item)
                            } label: {
                                Label("删除", systemImage: "trash")
                            }
                        }
                        .swipeActions(edge: .leading) {
                            Button {
                                appState.copyEntryToSystemPasteboard(item)
                            } label: {
                                Label("复制", systemImage: "doc.on.doc")
                            }
                            .tint(.blue)
                        }
                    }
                }
                .scrollContentBackground(.hidden)
                .tactLiquidGlassCard(cornerRadius: 20)
            }
        }
    }

    private func formatTimestamp(_ ms: UInt64) -> String {
        let date = Date(timeIntervalSince1970: TimeInterval(ms) / 1000.0)
        let fmt = DateFormatter()
        fmt.dateFormat = "MM-dd HH:mm:ss"
        return fmt.string(from: date)
    }
}

private struct HistoryDetailSheet: View {
    @EnvironmentObject private var appState: AppState
    @Environment(\.dismiss) private var dismiss
    let item: ClipboardHistoryItem

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    HStack {
                        Label(item.sourceLabel, systemImage: item.isLocal ? "iphone" : "laptopcomputer")
                            .font(.subheadline.weight(.semibold))
                        Spacer()
                        Text(item.contentHash.prefix(16) + "…")
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                    }
                    Text(item.text)
                        .font(.body)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(14)
                        .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 14, style: .continuous))

                    HStack(spacing: 12) {
                        Button {
                            appState.copyEntryToSystemPasteboard(item)
                            dismiss()
                        } label: {
                            Label("复制选中内容", systemImage: "doc.on.doc.fill")
                                .frame(maxWidth: .infinity)
                        }
                        .tactGlassButton(prominent: true)

                        Button(role: .destructive) {
                            appState.deleteHistoryEntry(item)
                            dismiss()
                        } label: {
                            Label("删除选中", systemImage: "trash")
                        }
                        .tactGlassButton()
                    }
                }
                .padding(18)
            }
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("记录详情")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button("完成") { dismiss() }
                }
            }
        }
    }
}

private struct ManualPushSheet: View {
    @Environment(\.dismiss) private var dismiss
    @Binding var text: String
    let onSend: (String) -> Void

    var body: some View {
        NavigationStack {
            VStack(spacing: 14) {
                TextEditor(text: $text)
                    .padding(10)
                    .frame(minHeight: 160)
                    .tactLiquidGlassCard(cornerRadius: 16)

                Button {
                    onSend(text)
                } label: {
                    Label("端到端加密发送", systemImage: "lock.fill")
                        .frame(maxWidth: .infinity)
                }
                .tactGlassButton(prominent: true)
                .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

                Spacer()
            }
            .padding(18)
            .background(LiquidGlassCanvasBackground())
            .navigationTitle("发送文本到已配对设备")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("取消") { dismiss() }
                }
            }
        }
    }
}
