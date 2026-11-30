# 全平台端到端加密剪贴板同步干净输入法 — 项目规划与执行蓝图

> **文档用途**：本规划文档面向 AI 辅助开发工作流（AI-First / Antigravity），旨在通过“Rust 共享核心 + 原生 UI 壳 + 强自动化门禁”，在最大限度减少人工验收的前提下，构建一款全平台、近乎原生体验、具备端到端加密（E2EE）剪贴板同步的干净输入法。

---

## 1. 项目愿景与核心原则

### 1.1 产品定位
* **绝对干净（物理可验证）**：无广告、无击键收集、无闭源云词库。输入法本体在架构上保持**纯离线（无网络权限）**，所有网络通信严格隔离在独立的同步伴侣进程/应用中。
* **端到端加密剪贴板同步（E2EE）**：支持 Windows、macOS、iOS、Android 全平台无缝同步文本与剪贴板历史；支持局域网直连优先 + 零知识（Zero-Knowledge）自托管中继。
* **近乎原生的输入体验**：拒绝跨平台重型 UI 框架（不使用 Flutter / React Native / Electron），四端均采用原生系统框架渲染，死守首帧延迟（$< 16\text{ms}$）与移动端内存红线。
* **高可定制的基础输入能力**：
  * 移动端支持在设置中自由切换/组合**滑动三功能**：滑动输入（Glide Typing）、滑动移动光标、上滑输入符号。
  * 后期支持轻量级纯本地**离线联机手写识别**。

### 1.2 核心架构选型：Rust 共享核心 + 四端原生 UI 壳
所有与界面无关的复杂逻辑下沉至 Rust 核心库，通过 `UniFFI` 生成强类型的跨语言绑定（Swift / C++ / Kotlin），确保修改接口时由编译器直接拦截跨端类型错误。

| 层次 | 技术栈 | 核心职责 |
| :--- | :--- | :--- |
| **共享核心 (`core-rust`)** | Rust + `librime` + `UniFFI` + `SQLCipher` | RIME 词库与拼写调度、手势状态机（滑动三功能）、E2EE 加密协议（X25519 + AES-256-GCM / XChaCha20-Poly1305）、防回环引擎、局域网 mDNS 与 WebSocket 同步引擎。 |
| **Windows 端** | Rust（Daemon）+ C++/Rust（TSF DLL + Direct2D） | 独立后台托盘进程负责剪贴板同步；纯离线 TSF 输入法通过 Named Pipe 与守护进程通信。 |
| **iOS 端** | Swift + UIKit（Keyboard Extension & Host App） | 主 App 负责 E2EE 同步；键盘扩展纯原生 UIKit 构建，通过 App Groups 共享加密容器与 Darwin Notification 通信。 |
| **Android 端** | Kotlin + 自定义 Canvas View | 双 APK + 同签名证书 + AIDL 双向绑定；主输入法无 `INTERNET` 权限，伴侣 App 负责加密联网。 |
| **macOS 端** | Swift + AppKit + InputMethodKit (IMK) | 纯离线 IMK 输入法 + 独立 LaunchAgent 守护进程，通过 XPC / Unix Socket 通信。 |

---

## 2. AI-First 工程基建与开发红线

为最大化 AI 编程助手的自主开发与自纠错效率，项目强制执行以下 4 条工程规范：

1. **Monorepo 结构与强契约**：
   ```text
   /
   ├── core-rust/          # Rust 共享核心（RIME 封装、手势状态机、E2EE 同步、UniFFI 定义）
   ├── relay-server/       # 极轻量自托管零知识 WebSocket 中继（Rust/Go + Dockerfile）
   ├── apps/
   │   ├── windows-daemon/ # Windows 剪贴板同步守护进程
   │   ├── windows-tsf/    # Windows 纯离线 TSF 输入法外壳
   │   ├── ios/            # iOS 主 App + Keyboard Extension (UIKit)
   │   ├── android-ime/    # Android 无网络权限主输入法
   │   ├── android-sync/   # Android 同步伴侣 App
   │   └── macos/          # macOS IMK + LaunchAgent
   ├── tests/
   │   └── trajectories/   # 自动化手势轨迹 JSON 回放测试集
   └── AGENTS.md           # 给 AI 的构建命令、测试命令与红线约束
   ```
2. **逻辑无头化（Headless Testing）**：手势状态机、剪贴板防回环、敏感内容过滤、E2EE 加解密必须全部可在无 UI 环境下通过 `cargo test` 在秒级完成验证。
3. **二进制静态门禁（自动化“无网”审计）**：CI 流水线直接检查输入法编译产物的符号表/权限清单，确保物理断网不被意外破坏。
4. **严格的性能与安全红线**：
   * 敏感内容保护：自动识别密码管理器标记（Android `EXTRA_IS_SENSITIVE`、Windows `ExcludeClipboardContentFromMonitorProcessing` 等），命中即丢弃，绝不入库或同步。
   * 防回环机制：远端写入本地剪贴板前记录 SHA-256 哈希与时间戳，2 秒内监听到相同哈希直接忽略。
   * iOS 内存红线：键盘扩展峰值物理内存严格控制在 **$< 35\text{MB}$**（系统 Jetsam 上限约 40–60MB）。

---

## 3. 整体分阶段路线图（Master Roadmap）

优先跑通 **Rust 核心 + Windows/iOS 双端闭环**，再扩展 Android/macOS，最后接入离线手写模型。

| 阶段 | 核心目标 | 主要交付物 | 自动化验收标准（CI 门禁） |
| :--- | :--- | :--- | :--- |
| **Phase 0：基建与共享核心** | 搭建 Monorepo、Rust 核心（E2EE + RIME + 手势状态机）、自托管中继服务。 | `core-rust`、Docker 中继镜像、CI 流水线、`AGENTS.md`。 | `cargo test` 覆盖率 $> 85\%$；双节点回环加密同步压测通过；`cargo clippy` 零警告。 |
| **Phase 1：Windows 同步守护进程** | 独立后台剪贴板同步工具（先不碰输入法，让 PC 端先跑起来）。 | Windows Tray Daemon（局域网 mDNS + 中继 + Named Pipe）。 | 自动化脚本验证双实例 E2EE 往返延迟 $< 100\text{ms}$、防回环生效、敏感标记自动跳过。 |
| **Phase 2：iOS 端完整落地** | iOS 主 App（同步）+ 纯 UIKit 键盘扩展（基础输入 + 滑动三功能）。 | TestFlight 可安装 iOS App。 | `xcodebuild test` 全绿；`XCTMemoryMetric` 峰值内存 $< 35\text{MB}$；轨迹回放测试 100% 通过。 |
| **Phase 3：Windows 原生输入法** | 纯离线 TSF 输入法外壳，接入 Rust 核心与 Phase 1 同步守护进程。 | Windows 安装包（TSF DLL + Daemon）。 | `dumpbin` 静态检查无网络 DLL 依赖；自动化脚本在记事本中打字校验输出。 |
| **Phase 4：Android & macOS 扩展** | 复用 80% Rust 核心，补齐双端原生 UI 壳。 | Android 双 APK、macOS IMK 安装包。 | 复用 Phase 0 轨迹回放与同步协议测试套件；Android Manifest 无 `INTERNET` 权限检查通过。 |
| **Phase 5：高阶输入特性** | 接入轻量级离线联机手写识别模型（基于坐标序列，非 OCR）；优化中文滑行算法。 | 3–8MB ONNX/CoreML 手写模型包。 | CASIA 测试集 Top-5 准确率 $> 92\%$，单次推理延迟 $< 15\text{ms}$，iOS 内存不超红线。 |

---

## 4. Windows 端细致开发计划

Windows 端拆分为 **同步守护进程（Daemon）** 与 **原生输入法（TSF DLL）** 两个独立进程，通过 Named Pipe 通信。

### 里程碑 W1：独立同步守护进程（Rust）
* **开发任务**：
  - [ ] 使用 Win32 API `AddClipboardFormatListener` 实现系统剪贴板监听。
  - [ ] 过滤 Windows 敏感剪贴板格式（`ExcludeClipboardContentFromMonitorProcessing`、`CanIncludeInClipboardHistory`）。
  - [ ] 接入 `core-rust` 的 E2EE 同步引擎（mDNS 局域网发现 + WebSocket 中继回退）与 SQLCipher 本地加密历史库。
  - [ ] 实现 Named Pipe 服务端，向本地输入法提供剪贴板历史查询与状态推送接口。
* **自动化验收指标（零人工）**：
  1. **双实例回环测试**：测试脚本在同一主机启动两个 Daemon（绑定不同端口），通过 Win32 API 写入文本，断言另一实例在 $200\text{ms}$ 内解密并收到一致明文。
  2. **防回环验证**：模拟远端写入本地剪贴板，断言不会触发二次推送（出站包计数为 0）。
  3. **Named Pipe 压测**：客户端脚本连续发送 1000 次读写请求，断言无死锁、内存增量 $< 5\text{MB}$。

### 里程碑 W2：TSF 纯离线输入法外壳（C++ / Rust）
* **开发任务**：
  - [ ] 实现标准 Windows COM 组件（`ITfTextInputProcessorEx`、`ITfKeyEventSink`）。
  - [ ] 拦截按键事件转发给 `core-rust`（RIME 引擎），并将上屏文本通过 TSF `ITfInsertAtSelection` 提交给宿主窗口。
  - [ ] 保持零网络代码依赖，仅通过 Named Pipe 与 W1 通信。
* **自动化验收指标（零人工）**：
  1. **无网物理审计**：CI 运行 `dumpbin /imports your_ime.dll`，正则断言导入表中**绝对不含** `WS2_32.dll`、`WINHTTP.dll`、`WININET.dll`。
  2. **端到端打字测试**：使用 Python（`pywinauto` / `uiautomation`）拉起记事本，激活输入法并模拟发送按键序列 `n i h a o 1`，读取编辑框内容断言严格等于 `"你好"`。
  3. **多宿主稳定性测试**：脚本在 Notepad、Chrome、VS Code 中循环切换焦点并输入 500 次，断言宿主进程无崩溃（Exit Code = 0）。

### 里程碑 W3：Direct2D 候选框与剪贴板浮窗
* **开发任务**：
  - [ ] 使用 Direct2D 渲染高 DPI 自适应、无焦点抢占（`WS_EX_NOACTIVATE`）的候选词窗口。
  - [ ] 实现快捷键呼出的加密剪贴板历史浮窗（从 W1 拉取数据并一键上屏）。
* **自动化验收指标**：
  1. **离屏渲染快照测试**：将候选框渲染至 Direct2D 离屏位图，在 100%、150%、200% DPI 缩放下与基准图比对，防止文字截断或错位。
  2. **帧耗时压测**：模拟每秒 30 次快速按键更新候选词，断言单帧渲染耗时 $P_{99} < 8\text{ms}$。
  * *唯一人工验收点*：真机使用 10 分钟，确认多显示器切换与光标跟随手感。

---

## 5. iOS 端细致开发计划

iOS 端的核心挑战是**严格的内存上限（40–60MB）**与**沙盒剪贴板限制**，所有里程碑均需绑定自动化内存监控。

### 里程碑 I1：Rust 核心绑定与 App Groups 隔离通道
* **开发任务**：
  - [ ] 通过 `UniFFI` 将 `core-rust` 打包为 `XCFramework` 供 Swift 调用。
  - [ ] 配置 Host App 与 Keyboard Extension 共享的 App Groups 容器（存放 SQLCipher 加密库与只读词库）。
  - [ ] 实现基于 Darwin Notification 的跨进程数据变更通知。
* **自动化验收指标（零人工）**：
  1. **跨进程容器测试**：在 XCTest 中模拟 App Groups 目录，主 App 写入密文、键盘扩展读取并解密，断言数据一致性与密钥校验通过。
  2. **词库内存映射校验**：验证 RIME 词库以 `mmap` 只读方式加载，断言常驻脏内存（Dirty Memory）增量 $< 5\text{MB}$。

### 里程碑 I2：纯原生 UIKit 键盘与“滑动三功能”状态机
* **开发任务**：
  - [ ] 使用纯 UIKit 构建极简键盘 UI（避免 SwiftUI 在键盘扩展中产生额外内存抖动与布局延迟）。
  - [ ] 接入 `core-rust` 手势状态机，并在设置页提供开关与组合配置：
    * **滑动移动光标**（空格键或全键盘左右滑动）。
    * **上滑输入符号**（单键短距离上滑，垂直夹角 $< 30^\circ$）。
    * **滑动输入（Glide Typing）**（跨越 2 个以上按键时自动进入轨迹解码模式，解决与上滑符号的手势冲突）。
* **自动化验收指标（零人工）**：
  1. **触摸轨迹回放测试（核心提效手段）**：编写 JSON 坐标轨迹测试集（正常点击、快速连击、单键上滑、跨 4 键滑行、误触抖动），直接喂给 Rust 状态机跑 `cargo test`，断言输出事件流 100% 匹配预期。
  2. **XCUITest 基础交互**：在 iOS 模拟器中启动测试宿主 App，验证键盘正常弹出、点击字母及候选词上屏无卡顿。

### 里程碑 I3：剪贴板同步与半自动交互
* **开发任务**：
  - [ ] 主 App 实现 E2EE 同步（局域网发现 + 中继服务器 + APNs 静默推送唤醒）。
  - [ ] 键盘扩展工具栏提供“一键拉取/推送”按钮与加密历史面板，规避 iOS 16+ 频繁读剪贴板弹出的系统授权横幅。
* **自动化验收指标（零人工）**：
  1. **Mock 中继端到端测试**：XCTest 启动本地 Mock WebSocket Server，验证主 App 收到密文写入 App Groups 后，键盘扩展无需联网即可读取并上屏。
  2. **无网权限校验**：脚本检查 Keyboard Extension 的 `Info.plist`，确认 `RequestsOpenAccess` 为 `NO` 时基础输入功能完全不受影响。

### 里程碑 I4：iOS 内存红线与性能门禁
* **开发任务**：
  - [ ] 优化键盘视图复用、图片缓存与 RIME 会话生命周期，确保绝不触发 Jetsam OOM。
* **自动化验收指标（CI 强阻断）**：
  1. **内存指标门禁**：使用 `XCTMemoryMetric` 模拟连续输入 2000 字 + 切换 50 次中英文/符号/剪贴板面板，断言**峰值物理内存严格 $< 35\text{MB}$**。
  2. **响应延迟门禁**：使用 `XCTClockMetric` 断言键盘冷启动加载时间 $< 150\text{ms}$，单次按键响应 $< 16\text{ms}$。
  * *唯一人工验收点*：真机验证 Haptic 触觉反馈手感与系统粘贴弹窗交互时机。

---

## 6. 附录：后续平台与高阶特性技术备忘

### 6.1 Android 端“无网 IME + 伴侣 App”IPC 架构（Phase 4 预留）
* **签名级隔离**：主输入法（无 `INTERNET` 权限）与伴侣 App（有 `INTERNET` 权限）使用同一私钥签名，通过 `android:protectionLevel="signature"` 自定义权限绑定 AIDL 服务，并在 `onBind()` 中二次校验调用方 UID 的证书 SHA-256 指纹。
* **大体积剪贴板传输**：超过 100KB 的长文本或图片通过 `ParcelFileDescriptor` 跨进程流式传输，规避 Binder 1MB 缓冲区上限。

### 6.2 离线手写识别选型（Phase 5 预留）
* **禁止使用图像 OCR 模型**（内存与体积过大，会在 iOS 键盘扩展中直接 OOM）。
* **采用联机手写识别（Online Handwriting Recognition）**：输入为笔迹坐标序列 `[(dx, dy, pen_state), ...]`，采用轻量级 1D-CNN + GRU 或微缩 Transformer，基于 **CASIA-OLHWDB** 数据集训练并量化为 **3–8MB** 的 ONNX / CoreML 模型，推理延迟控制在 $10\text{ms}$ 内。