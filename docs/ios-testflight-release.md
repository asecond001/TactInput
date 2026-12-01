# TactInput iOS TestFlight 发布流程

> 当前状态（2026-12-01）：资源已建立、原生编译已通过，但冷启动性能门槛未通过，尚未归档签名、上传 IPA 或完成 TestFlight 分发。以下包含已经实施的配置及待执行的发布步骤；不能作为已发布证明。

GitHub 保存应用源码，Azure DevOps 私有项目执行 macOS 原生测试、双包签名与上传，App Store Connect 处理构建并分发给 Owner Testing。发布完成的判据是目标版本在该内部测试组显示“正在测试”。本流程不包含公开 App Store 上架。

## 应用与流水线

| 项目 | 配置 |
| --- | --- |
| GitHub 源码 | `asecond001/TactInput`，私有仓库，`main` |
| Azure 项目 | [asecond / TactInput](https://dev.azure.com/asecond/TactInput) |
| Azure 发布流水线 | [TactInput #11](https://dev.azure.com/asecond/TactInput/_build?definitionId=11) |
| App Store Connect | [TactInput，Apple ID 6841158736](https://appstoreconnect.apple.com/apps/6841158736/testflight/ios) |
| Apple Team | `PLDKGC2B26` |
| 主应用 | `com.tactinput.ios` |
| 键盘扩展 | `com.tactinput.ios.keyboard` |
| App Group | `group.com.tactinput.shared`，已绑定两个 App ID |
| SKU | `tactinput-ios` |
| 内部测试组 | `Owner Testing`，手动分发，已添加账号持有人 |

Azure 的 HeadlessCore 作业使用 `ubuntu-latest` 执行共享 Rust 测试；NativeLibraries 和 ReleaseIOS 使用 `macOS-26` 与 `/Applications/Xcode_26.3.app/Contents/Developer`。上传或验证时，三个作业按顺序成功后才能发布。本地 `azure-pipelines-ios.yml` 对应 Azure 私有仓库中的 `azure-pipelines.yml`；修改后要同步到私有仓库，不能只推送 GitHub。

NativeLibraries 使用 Azure Cache 缓存 Rust 构建目录，并按 Rust 源码、锁文件、构建脚本、词库生成脚本及受 Git 跟踪的资源和工具链指纹缓存生成结果。只有这些输入完全匹配时才复用生成结果。作业发布只含原生库、生成的绑定和词库的 `ios-native-prepared` 产物；ReleaseIOS 核对当前源码 SHA 及原生输入指纹。缓存不替代任何测试或签名验证。

## 签名资源

在 Azure 的 Pipelines → Library → Secure files 中保存以下文件。每份资源的 Pipeline permissions 仅授权 TactInput 流水线，不开启所有 YAML 流水线访问。

| Secure File 名称 | 用途 |
| --- | --- |
| `tokenvane_distribution.p12` | 已授权复用的 Apple Distribution 证书和私钥 |
| `tokenvane_p12_password.txt` | p12 密码 |
| `tokenvane_appstore.p8` | 已授权复用的 App Store Connect API 私钥 |
| `apple-api-identifiers.json` | 与 p8 对应的 API 标识 |
| `TactInput_App_Store.mobileprovision` | 主应用 App Store 分发描述文件 |
| `TactInput_Keyboard_App_Store.mobileprovision` | 键盘扩展 App Store 分发描述文件 |

两份描述文件有效期截至 2027-11-16，分别使用 UUID `82f8f6ce-14d8-4792-8fd9-4affab5fd6a0` 和 `645cce50-9fc7-4c2f-95a2-109f32628cd7`。已核验 CMS 签名、App ID、Team、App Group、禁用调试标志与分发证书 SHA-256。证书预期指纹保存在 `ci/testflight-candidate.json` 中。

凭据不进入 Git、源码 bundle 或发布产物。签名脚本使用构建机临时钥匙串，结束后清理；API 私钥的上传临时副本也会清理。

## 固定发布源码

1. 检查并提交本次 iOS 改动。共享工作区只暂存明确文件，保留其他任务的修改。
2. 核对 `apps/ios/project.yml`、`Shared/AppGroupConstants.swift` 与 `ci/testflight-candidate.json` 的版本；为新的 IPA 选择尚未上传的版本和构建号组合。
3. 推送 `main`，记录完整 40 位源码 SHA。GitHub 仓库是私有的，Azure 不使用匿名 GitHub 拉取。
4. 生成 Git bundle，并把它和同步后的 YAML 上传到 Azure 私有仓库根目录，提交到该仓库的 `main`。

```powershell
git push origin main
git rev-parse HEAD
git bundle create tmp/tactinput-source.bundle main
git bundle verify tmp/tactinput-source.bundle
Copy-Item azure-pipelines-ios.yml tmp/azure-pipelines.yml
```

通过 Azure Repos → Files → More actions → Upload file(s) 上传 `tactinput-source.bundle`、`azure-pipelines.yml`。若提示分支已被其他客户端更新，关闭上传框、刷新仓库后重新上传。浏览器里的旧仓库页可能停留在修改 YAML 之前的提交。

流水线从私有 bundle 克隆源码，切换到参数 `sourceCommit`，并比较实际 HEAD。`sourceCommit` 必须填写应用源码 SHA，不能填 Azure 私有仓库的提交 SHA。记录两种 SHA，分别用于追溯应用代码与流水线配置。

## 测试和上传

在流水线 #11 点击 Run pipeline，选择 `main`，填写 `sourceCommit`。`action=validate` 只验证模拟器；`action=upload` 在验证通过后继续真机归档、验签和上传。上传流程不提供跳过原生测试的选项。

验证步骤包括：

- 生成完整中英文离线词库，避免依赖开发机已有的未跟踪 `.tactdict` 文件；词库同时打包到主应用和键盘扩展。
- 在 Linux HeadlessCore 作业以 release 优化配置串行运行 Rust 测试，保留准确率、全模糊 P99 5 ms 延迟及轨迹回放阈值；执行零警告 Clippy。不同硬件的耗时不可直接等同；#133 在 Azure Intel macOS 上测得 6.469 ms，未通过该阈值。
- 从 Rust 元数据生成真实 UniFFI Swift 绑定，分别构建离线核心和同步库的 XCFramework。UniFFI 0.28 生成代码使用 Swift 5 语言模式，应用代码使用 Swift 6。
- 主应用只链接包含两套 FFI 的 `TactSyncNative` Rust 归档，键盘只链接 `TactCoreNative`；Swift 包装库只引用 C 头文件，避免重复引入 Rust 运行库。
- 在 macOS 运行 Release 配置的原生 XCTest，确认真实 Rust FFI、加密存储、轨迹、键盘会话和 UIKit 行为，并执行原生启动及按键延迟断言；检查键盘 `RequestsOpenAccess=false`、禁止网络依赖和编译后二进制导入。
- 校验描述文件和 p12 指纹，在临时钥匙串中归档、导出 IPA，再核验 archive 与 IPA 内主应用、键盘扩展的签名、标识、版本和 App Group。

只有双包签名报告与 IPA SHA-256 匹配时，上传脚本才调用 `xcrun altool`。成功后保存 Azure 运行链接、应用源码 SHA、私有 YAML 提交 SHA、版本、构建号、IPA SHA-256 和 Apple delivery UUID。`ios-release` 产物包含原生测试结果、日志、签名报告及发布包，不包含 Secure Files。

## Apple 处理和内部测试分发

1. 上传后用同一源码 SHA 运行 `action=inspect`，核对目标版本与构建号，等待 Apple `processingState=VALID`。若上传响应中断，先检查 Apple 是否已收到构建，不直接重复上传同一构建号。
2. 在 App Store Connect 完成该构建实际需要的出口合规信息。TactInput 包含 Rust 加密实现，不能把它声明为“不使用加密”或“只使用 Apple 操作系统加密”。按 [Apple 加密文档说明](https://developer.apple.com/help/app-store-connect/reference/app-information/export-compliance-documentation-for-encryption) 核对算法和分发范围；公开分发范围变化时重新核对。
3. 用同一源码 SHA 运行 `action=deliver`。脚本只向当前应用的内部组 Owner Testing 添加构建，并读取组关系及 `internalBuildState` 验证结果。
4. 打开 [Owner Testing](https://appstoreconnect.apple.com/teams/facc6a26-b39b-4fad-a194-f0bad21030c3/apps/6841158736/testflight/groups/6efb4814-f97b-4739-99af-d861bc282841)，核对版本、构建号和“正在测试”。若 API 分发失败，先检查组内是否已有构建，再按页面实际状态恢复。

原生测试在模拟器中执行。现有 `XCTMemoryMetric` 测量包含 XCTest 宿主，不能据此声称已验证真实键盘扩展进程的 35 MB 峰值；真机 Jetsam、首次启用键盘和局域网权限仍需设备验证。

`Shared/PrivacyInfo.xcprivacy` 随两个包构建，声明本地文件元数据、耗时测量及自定义键盘启用状态查询的用途。理由必须与实际代码一致；新增受限 API 时按 [Apple required reason API 文档](https://developer.apple.com/documentation/bundleresources/app-privacy-configuration/nsprivacyaccessedapitypes/nsprivacyaccessedapitype) 更新，不能仅为消除上传提示随意选择理由。

## 常见故障与恢复

| 现象 | 处理 |
| --- | --- |
| GitHub 拉取要求用户名，终端提示禁用交互 | 使用 Azure 私有 Git bundle；保留完整 SHA 校验。 |
| 审计把注释里的 `import SwiftUI` 判为真实导入 | 匹配实际导入语句，继续保留网络符号和二进制审计。 |
| 本地准确率通过、干净构建机失败 | 云端先生成完整词库，再运行同一套测试。 |
| 未优化构建的延迟超阈值 | 使用 release 优化构建并串行运行性能测试，不能放宽发布阈值。 |
| UniFFI 元数据扫描尝试解析无关平台依赖 | 当前类型都在工作区，使用 `--metadata-no-deps`。 |
| Xcode 报 `include/module.modulemap` 重复产出 | 静态 XCFramework 的头文件会汇总到公共目录；每个包内使用自己的模块子目录。 |
| Clang 报 `TactCoreNative` / `TactSyncNative` 模块重复定义 | 只保留源码 `Frameworks/Headers` 下的模块声明；XCFramework 内只打包命名空间隔离后的头文件，不再复制第二份 module map。 |
| Intel 模拟器提示缺少 arm64 | 原生测试使用 `ONLY_ACTIVE_ARCH=YES`；真机归档仍使用单独的 arm64 iOS 库。 |
| 生成项目后 `RequestsOpenAccess` 或 App Group 丢失 | 不用只有 `path`、没有 `properties` 的 XcodeGen `info` / `entitlements` 生成配置；通过 `INFOPLIST_FILE`、`CODE_SIGN_ENTITLEMENTS` 使用仓库中完整的文件。 |
| 原生编译或测试失败 | 查看首次失败步骤及 `native-tests.log`，提交修复、重新上传 bundle，所有后续动作改填新 SHA。 |
| 键盘首次布局加载隐藏历史表格，冷启动超标 | 历史面板延迟到首次打开时创建。#137 测得约 12.5 秒，#138 优化后约 554 ms，仍未达到 150 ms 门槛；日志记录初始化、加载及布局耗时，不能把改善等同于达标。 |

## 发布记录

### 当前恢复点

- 候选版本：`0.2.1 (1)`，尚未上传 Apple。
- 应用源码：`da80a6664650a93c2a7cec21ff727468d3fe5914`，已推送 GitHub `main`。
- Azure 私有 bundle/YAML 提交：`d7827752ec779d3884ca6ae39e301dfa6c1fcd3d`。
- 最新验证：[Azure #140](https://dev.azure.com/asecond/TactInput/_build/results?buildId=140&view=results)。共享核心测试及 Clippy 已通过；原生编译通过，冷启动约 `579.165 ms`，超过 `150 ms` 断言，上传步骤因此不能执行。
- 初始化分段：会话 `74.471 ms`、玻璃底板 `8.423 ms`、工具栏 `196.547 ms`、键盘网格 `56.631 ms`、系统控制器 `56.222 ms`；加载视图 `154.770 ms`，布局 `32.048 ms`。这是 Azure Intel 模拟器结果，不是真机结论。
- 已完成两项优化：隐藏历史面板延迟创建；每个键盘会话只解析一次 App Group 容器。保留性能诊断输出，未放宽断言。
- #137–#140 的原生测试均为 15 项中仅冷启动一项失败。#140 的 15 项测试在约 29.8 秒内执行完毕；签名上传步骤已跳过。#139 在测试结束后 Xcode 收尾迟迟未退出，已主动取消，以便验证新的修复。
- 正在等待用户决定：继续满足全部性能门槛后发布，或仅对此内部测试版接受性能待办并把相关性能检查改为报告。未收到明确决定前，继续保持原门槛；不能以本文件代替授权。

完成上传后，再补充成功运行编号、最终源码和 YAML SHA、IPA SHA-256、Apple delivery UUID、Apple build ID、处理状态及 Owner Testing 可用状态。没有这些记录时，本次发布仍未完成。
