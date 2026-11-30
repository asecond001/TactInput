# TactInput 中文输入引擎 V2 重构与快更词库 — 阶段性开发文档 (`ime-v2.md`)

> **文档定位**：本文档作为 [`e2ee.md`](e2ee.md) 与 [`AGENTS.md`](AGENTS.md) 的专项补充与演进蓝图，聚焦于彻底重做 TactInput 的中文输入核心（**路线 A：纯 Rust 整句拼音引擎 + 分层只读 `mmap` 词库 + 客户端单向静态订阅更新**），解决当前原型词库极小、无整句解码、无模糊音与中英混输缺失的问题。

---

## 1. 文档定位与核心设计目标

### 1.1 当前痛点与重构范围

当前 [`core-rust/tact-core/src/ime.rs`](core-rust/tact-core/src/ime.rs) 中的 `PinyinEngine` 仅是用于打通 TSF、Direct2D 候选框与 E2EE 剪贴板联调的最小原型：
- 生产环境（[`apps/windows-tsf/src/session.rs`](apps/windows-tsf/src/session.rs) 与 [`core-rust/tact-core/src/uniffi_api.rs`](core-rust/tact-core/src/uniffi_api.rs)）固定调用 `PinyinEngine::new_builtin()`，仅加载 `BUILTIN_ENTRIES` 中约 225 条硬编码词条；
- 缺少大量常规音节（如 `liangge` 无法匹配“两个”甚至“两”），无全路径音节切分与整句语言模型，缺少中文标点映射、模糊音与中英混输能力；
- `user_freq` 仅驻留进程内存且跨宿主进程无法共享，也不会自动造词。

本次 V2 重构旨在**在不引入 C++ `librime` 交叉编译复杂度**的前提下，在纯 Rust 共享核心中建成达到日常主力可用水准的中文整句拼音引擎，并构建安全可控的快更词库生态。

### 1.2 四项不可动摇的工程支柱

1. **物理零上传（IME 本体 100% 离线，“只下不上”）**：
   - `core-rust/tact-core`、`apps/windows-tsf`（`tactinput_tsf.dll`）以及未来移动端键盘扩展（iOS Keyboard Extension / Android IME）**严禁引入任何网络依赖**。
   - Windows 发布构建继续死守 CI 门禁：`cargo tree` 无网络 crate、`dumpbin /imports tactinput_tsf.dll` **零 `WS2_32.dll` / `WINHTTP.dll` / `WININET.dll`** 导入。
   - 词库更新采用“单向匿名只读下载”模型，严格隔离在独立用户客户端进程 [`apps/windows-app`](apps/windows-app)（`TactInput.exe`，复用 [`apps/windows-app/src/updater.rs`](apps/windows-app/src/updater.rs) 的 WinHTTP + 流式 SHA-256 校验，未来移动端由 Host/Companion App 承担）。请求仅发起匿名静态 `GET`，**绝不携带设备 ID、账号 Token、遥测信息，绝不上传任何击键或个人词频**。
2. **三大核心输入偏好第一等公民支持**：
   - **细粒度可配置模糊音**（声母/韵母独立开关 + 受控惩罚分，不污染精确拼写排序）；
   - **可自定义每页候选数（`1..=9`）**（核心引擎、Direct2D 自适应布局与设置页实时热生效）；
   - **一流中英混输体验**（高频/专有名词英文词库、非拼音串英文自动提权、中英混合词、大写字母临时英文态、智能标点与数字上下文、`Shift`/`Enter` 无缝流转）。
3. **快更词库生态（面向游戏角色名 / 二次元 / 网络热词）**：
   - 采用**分层只读 `mmap` 词包**（基础词库 + 英文词库 + 社区周更/自定义专题包 + 本地用户层）；
   - 纯 Rust 内置 `.scel`（搜狗细胞词库）、RIME `.dict.yaml`、`.txt` 本地毫秒级编译器；
   - 客户端单向静态订阅（如 `moegirl` 萌娘百科、`zhwiki` 中文维基、游戏 Wiki 自动构建源）；
   - 本地**上下文自动造词**兜底（新角色名手选一次即记住），并可在后期通过现有 E2EE 通道同步个人词库。
4. **硬性能与内存红线**：
   - 单键解码延迟 `< 16ms`（目标 **P99 `< 5ms`**，开启全量模糊音仍需达标）；
   - Direct2D 候选框渲染 **P99 `< 8ms`**；
   - 词库 `mmap` 常驻脏内存 **`< 5MB`**，持续护航未来 iOS 键盘扩展 **`< 35MB`** 峰值物理内存红线；
   - 全工作区保持 `cargo clippy --all-targets -- -D warnings` **零警告**。

---

## 2. 总体架构与模块拆分

### 2.1 进程边界与数据流向

```mermaid
flowchart LR
    Sources["外部与本地词源 (rime-ice / moegirl / zhwiki / .scel / .dict.yaml)"] -->|"CI 预编译或本地编译"| TactDict["只读分层词包 (*.tactdict v2)"]
    TactDict -->|"存放于 %LOCALAPPDATA%/TactInput/data/dicts/"| App["TactInput.exe (WinHTTP 单向匿名 GET + SHA-256 + 设置页)"]
    App -->|"写入 ime_config.json 与 dicts_active.json"| ActiveMeta["配置与激活指针清单"]
    TSF["tactinput_tsf.dll (100% 物理断网 / 零网络导入)"] -->|"只读 mmap 映射与热重载"| TactDict
    TSF -->|"热读取配置"| ActiveMeta
    TSF <-->|"Named Pipe (TactInputDaemon)"| Daemon["tactinput-daemon.exe (单写者共享服务)"]
    Daemon <-->|"读写持久化个人词库"| UserDB["user_dict.db (本地自学习与自动造词)"]
    Daemon -.->|"Phase F 可选: 个人词库密文同步"| Relay["零知识 E2EE 中继 / 局域网同步"]
```

**关键隔离原则**：
- `tactinput_tsf.dll` 直接以只读 `mmap` 映射 `*.tactdict` 并直接读取 `ime_config.json` / `dicts_active.json`，**不经网络**，也不强依赖守护进程存活即可完成高质量离线打字。
- `tactinput-daemon.exe` 作为系统唯一写者维护 `user_dict.db`，使记事本、Chrome、VS Code 等多宿主进程共享同一份自学习词频与自动造词；若 Daemon 离线，TSF 退化为只读快照 + 进程内临时缓存，待 Daemon 恢复后再同步。

### 2.2 `core-rust/tact-core` 引擎模块化重构

将现有单体 [`core-rust/tact-core/src/ime.rs`](core-rust/tact-core/src/ime.rs) 拆分为目录模块 `core-rust/tact-core/src/ime/`，保持对 [`InputEngine`](core-rust/tact-core/src/ime.rs#L125) trait 的向后兼容：

| 子模块 | 核心职责 | 关键类型 / 接口 |
| :--- | :--- | :--- |
| `ime/mod.rs` | 对外统一导出与 trait 兼容桥接 | `InputEngine`, `InputMode`, `KeyEvent`, `InputContext`, `Candidate`, `ProcessResult`, `PinyinEngine`（别名或包装 `PinyinEngineV2`） |
| `ime/config.rs` | 输入法运行时配置结构与序列化 | `ImeConfig`, `FuzzyPinyinConfig`, `MixedEnConfig`, `PunctuationConfig` |
| `ime/syllable.rs` | 标准汉语拼音音节表与**全路径音节图（Syllable Lattice）**构建 | `SyllableId`, `SyllableLattice`, `LatticeEdge`（支持全拼、声母简拼、混合简拼 `liang'g`、`v`/`u:`、单引号分隔） |
| `ime/fuzzy.rs` | 细粒度模糊音扩展与对数概率惩罚计算 | `FuzzyRuleSet`, `expand_fuzzy_syllables(...)` |
| `ime/dict_v2.rs` | `TACTDICT v2` 只读 `mmap` 解析器与多词包分层检索 | `MmapDictV2`, `LayeredDictionary`, `DictLayer`, `BigramScore` |
| `ime/compiler.rs` | 纯 Rust 离线词典解析与 `TACTDICT v2` 编译输出 | `parse_rime_dict_yaml`, `parse_sogou_scel`, `parse_plain_txt`, `BinaryDictV2Builder` |
| `ime/decoder.rs` | 词格图（DAG Word Lattice）+ **Viterbi / N-Best Beam Search** 整句解码 | `SentenceDecoder`, `WordNode`, `DecodeHypothesis` |
| `ime/mixed_en.rs` | 英文词库查询、非拼音串提权、中英混输词与大写临时英文态 | `MixedEnResolver`, `InlineEnglishState` |
| `ime/punctuation.rs` | 中文全角标点、配对引号状态机、数字后半角小数点/冒号 | `PunctuationMapper`, `QuotePairState` |
| `ime/user_dict.rs` | 时间衰减自学习权重、上下文自动造词与增量 Delta | `UserDictStore`, `UserWordEntry`, `UserDictDelta` |
| `ime/engine.rs` | `PinyinEngineV2` 状态机（预编辑片段锁定、Backspace 撤销已选段、翻页与热配置切换） | `PinyinEngineV2`, `CommittedSegment` |

### 2.3 离线构建工具 `tools/tact-dict-builder`

在工作区新增离线 CLI crate `tools/tact-dict-builder`（依赖 `tact-core` 的 `compiler` 模块，保持零网络依赖进入 `tact-core`），用于：
1. 在开发机或 CI 中将开源基础词库、Bigram 统计语料、英文词库编译为安装包内置的 `base_zh.tactdict` 与 `base_en.tactdict`；
2. 将社区 `.dict.yaml` / `.scel` / `.txt` 批量构建为可分发的专题词包（`*.tactdict`）与 `dict-manifest.json`。

---

## 3. 三大核心输入偏好专项技术规范

### 3.1 细粒度模糊音（Fuzzy Pinyin）

#### 配置结构（`ImeConfig.fuzzy`）

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuzzyPinyinConfig {
    /// 总开关（关闭时零性能开销，跳过全部扩展）
    pub enabled: bool,
    // 声母模糊音
    pub z_zh: bool,
    pub c_ch: bool,
    pub s_sh: bool,
    pub l_n: bool,
    pub f_h: bool,
    pub r_l: bool,
    pub k_g: bool,
    // 韵母模糊音
    pub an_ang: bool,
    pub en_eng: bool,
    pub in_ing: bool,
    pub ian_iang: bool,
    pub uan_uang: bool,
    /// u / v(ü) 模糊，含 lve/nve 与 jqx+v 容错
    pub u_v: bool,
    /// 每个模糊替换音节的 Q16 量化对数惩罚值（默认相当于 ln 概率 -2.5）
    pub penalty_q16: i32,
}
```

#### 打分与防误触规则
1. **精确拼写绝对优先**：每个被模糊音规则改写的音节边（`LatticeEdge`）叠加负向 `penalty_q16`。当精确拼写本身存在合法高概率词时（如输入 `liangge` 且开启 `l_n`），“两个”保持第 1 候选，不会被“娘家/年哥”抢占。
2. **自然纠错胜出**：当用户输入错误拼写（如 `zongguo` -> “中国”、`niangge` -> “两个”、`sijie` -> “世界”、`fangan` 开启 `an_ang` -> “发干/方案”竞争）时，由于精确路径无对应高频词或 Bigram 概率极低，模糊音路径凭借词频 + Bigram 转移概率自然排到第 1 候选。
3. **算力保护**：对单个音节跨度限制模糊扩展上限（例如声母与韵母组合最多展开 4 个等价音节），配合 Beam Search 宽度限制（`beam_width = 24`），确保**同时开启全部 13 组模糊音时单键 P99 延迟仍 `< 5ms`**。

---

### 3.2 可自定义每页候选数（Configurable Page Size `1..=9`）

1. **核心层约束**：`ImeConfig.page_size: usize` 允许任意 **`1..=9`** 整数配置（默认 `5`，设置页提供常用快捷预设 `5 / 7 / 9` 与 `1..=9` 微调）。
2. **数字键与翻页边界**：
   - 当前页实际展示数量为 `n = current_page_candidates.len()`（`1 <= n <= page_size`）；
   - 按下数字键 `1..=9` 时，仅当 `digit <= n` 才触发选词；若 `digit > n`（例如设 `page_size = 5` 时误按 `6`），在有 Preedit 时应安全忽略或按策略不越界提交；
   - 翻页键支持 `-`/`=`、`PageUp`/`PageDown`（并可按配置扩展 `,`/`.` 翻页）。
3. **Direct2D 渲染自适应（[`apps/windows-tsf/src/ui/model.rs`](apps/windows-tsf/src/ui/model.rs) & [`renderer.rs`](apps/windows-tsf/src/ui/renderer.rs)）**：
   - 横向候选条根据 `page_size` 动态计算文字宽度，支持在接近显示器右侧工作区边界时自动**折行/多行紧凑排布或向左锚定回退**，确保 9 个长词候选在 100%/150%/200% DPI 下均不溢出屏幕且不截断；
   - `LayoutMetrics::assert_clean_layout()` 快照门禁需覆盖 `page_size = 5, 7, 9`。
4. **设置实时热生效**：用户在 `TactInput.exe` 修改每页候选数写入 `ime_config.json` 后，所有已打开的记事本/浏览器/VS Code 窗口在下一次按键或焦点切换时通过文件 `mtime`/版本号检测热更新，**无需重启宿主软件或注销系统**。

---

### 3.3 中英混输体验（Mixed Chinese-English Input）

围绕现代开发与日常对话场景，定义 6 项核心能力与严格交互规则：

1. **内置 2 万–3 万高频英文与真实大小写词库（`base_en.tactdict`）**：
   - 保留真实大小写形式（如 `GitHub`、`Windows`、`iOS`、`macOS`、`Python`、`TypeScript`、`Wi-Fi`、`API`、`VSCode`、`ChatGPT`、`Rust`、`CUDA`）。
   - **双轨排序策略**：
     - 当输入串**是合法中文拼音切分**且英文也命中（如 `man`、`can`、`he`、`pin`、`windows` 并非合法拼音而 `pin` 是）：中文候选居前，匹配的英文词作为第 2–4 位次选出现；
     - 当输入串**无法切分为任何完整合法中文拼音**（如 `github`、`python`、`vscode`、`async`、`rust`、`docker`）：自动触发**英文优先提权**，直接将英文词条提升至第 1 候选，按空格即可上屏正确大小写英文。
2. **中英混合词条原生支持**：
   - 词典索引支持字母+汉字混合词（如 `C语言`、`U盘`、`B站`、`A股`、`5G`、`CPU`、`IP地址`、`VS Code`），输入 `cyuyan`、`upan`、`bzhan`、`ipdizhi` 直接出对应混合词候选。
3. **大写字母触发「临时英文模式」（Inline Capital English）**：
   - 中文模式下，当输入首字母为大写（`Shift + A..Z`，非 CapsLock 锁定状态）或正在输入临时英文时，**不打断输入流**，直接进入“临时英文拼写态”（Preedit 显示 `GitHub` / `TactInput` / `React` 并给出英文词库补全候选）；
   - 按 `Space`、`Enter` 或标点键直接上屏英文原文，并**自动无感恢复中文输入态**。
4. **`Enter` 原文上屏 + `Shift` 无缝中英切换**：
   - 正在组词时按 `Enter`，直接上屏当前 Preedit 原始 ASCII 串（保留大小写）；
   - 单击 `Shift`（抬起时判定无组合键）立即切换中/英文模式；若存在未提交 Preedit，按配置可直接提交原文或保留状态，绝不吞字丢字。
5. **智能标点与数字上下文（`punctuation.rs`）**：
   - 中文模式下完整映射全角中文标点：`,` -> `，`，`.` -> `。`，`?` -> `？`，`!` -> `！`，`;` -> `；`，`:` -> `：`，`(` / `)` -> `（` / `）`，`<` / `>` -> `《` / `》`，`\` -> `、`（或按习惯映射），`^` -> `……`，`_` -> `——`，`'` / `"` -> 配对全角弯引号 `‘’` / `“”`；
   - **数字上下文智能半角**：刚上屏数字 `0..=9` 后紧跟 `.` 或 `:` 时自动输出半角 `.` / `:`（确保 `3.14`、`192.168.1.1`、`12:30`、`10:00` 流畅输入）；
   - **临时英文态标点跟随**：处于临时英文拼写或刚按 `Enter` 上屏英文后按标点键（可选开关）可输出半角标点；支持快捷键（如 `Ctrl+.`）一键切换中/英文标点风格。
6. **可选「中英自动补空格」（`auto_space_between_zh_en`，默认关闭）**：
   - 开启后，当上屏文本在中文字符与 ASCII 英文/数字之间衔接时，自动补入一个半角空格（如“使用 Rust 编写”），可在设置页自由开关。

---

## 4. 二进制词典格式（`TACTDICT v2`）、分层词包与快更机制

### 4.1 `TACTDICT v2` 只读 `mmap` 二进制布局

为在几百万字节级别做到微秒级前缀查询与 `< 5MB` 脏内存，放弃 v1 的纯平坦线性表结构，设计分节对齐的只读格式 `TACTDIC2`（全部采用小端序，4 字节对齐）：

```text
+------------------------------------------------------------------+
| Header (64 bytes)                                                |
|   magic:           [u8; 8] = *b"TACTDIC2"                        |
|   version:         u16 = 2                                       |
|   layer_kind:      u8  (0=BaseZh, 1=BaseEn, 2=TopicPack)         |
|   flags:           u8  (bit0=has_bigram, bit1=has_mixed_en)      |
|   priority_bias:   i16 (词包层默认偏移权重，防止专题包污染常用词) |
|   lexicon_count:   u32 (词条数)                                   |
|   key_count:       u32 (唯一无分隔拼音键 / 英文键数量)            |
|   bigram_count:    u32 (二元语法转移条目数)                       |
|   key_index_off:   u64 (有序键索引区偏移)                         |
|   postings_off:    u64 (倒排候选记录区偏移)                       |
|   bigram_off:      u64 (Bigram 转移表偏移)                        |
|   string_pool_off: u64 (UTF-8 字符串池偏移)                       |
+------------------------------------------------------------------+
| Section 1: Sorted Key Prefix Directory + Bucket Offsets          |
|   - 首字母/双字母 676 槽快速跳转目录 (O(1) 缩小二分范围)          |
|   - 有序 KeyRecord[key_count] (按 code 字典序排列，支持二分与前缀) |
|     每个 KeyRecord 含: code_off/len, posting_start, posting_cnt,  |
|     syllable_mask (是否纯拼音/简拼/英文标识)                      |
+------------------------------------------------------------------+
| Section 2: Posting Records (紧凑 12 bytes/entry)                 |
|   - word_id:       u32 (同时作为 Bigram 节点 ID)                  |
|   - text_off:      u32 (指向 String Pool)                         |
|   - text_len:      u16                                           |
|   - unigram_q16:   i16 (量化对数词频得分，用于 Viterbi)           |
|   - syl_info_off:  u32 / 或与 flags 打包的音节划分校验掩码        |
+------------------------------------------------------------------+
| Section 3: Quantized Bigram LM Table (8 bytes/edge，可选)        |
|   - 按 (prev_word_id, next_word_id) 升序排列，支持二分查找         |
|   - prev_id: u32 | next_id: u32 | cond_prob_q16: i16 | pad: u16  |
+------------------------------------------------------------------+
| Section 4: UTF-8 String Pool (去重共享字符串池)                   |
+------------------------------------------------------------------+
```

**关键设计收益**：
- **676 槽目录 + 二分 / 前缀区间扫描**：单次全拼/简拼/英文前缀查找时间复杂度降至 $O(\log K)$（实测几十万词条下 `< 20µs`）；
- **零堆分配解码**：`MmapDictV2` 直接在操作系统只读页上读取整数偏移量，仅对最终胜出的少数候选解码 UTF-8，确保移动端/Windows 多进程常驻脏内存极低；
- **音节边界防误匹配**：每条词记录关联音节分割校验（区分 `fang'an` 与 `fan'gan`），解决纯拼接编码 `fangan` 导致的切分歧义。

### 4.2 四层分层词典架构（`LayeredDictionary`）

| 层级 | 词包文件 / 存储 | 内容与规模 | 默认权重策略 | 更新频率 |
| :--- | :--- | :--- | :--- | :--- |
| **Layer 0** | `base_zh.tactdict` | 8,105+ 通用规范汉字、25–35 万高频日常词、量化 Bigram 转移表 | 基准层（`bias = 0`） | 随版本发布或低频月更 |
| **Layer 1** | `base_en.tactdict` | 2–3 万高频英文/科技词（含大小写）+ 常用中英混合词 | 英文轨基准层 | 随版本发布 |
| **Layer 2..N** | `packs/*.tactdict` | 可独立启用的专题词包：`moegirl`（萌娘百科/二次元/手游角色）、`zhwiki`（维基新词）、玩家自建/导入游戏词包 | 默认略低于日常高频词（如 `bias = -1500` Q16），防止生僻角色名顶掉常用词；**用户手选 1 次后即由 Layer Top 提权** | **周更 / 版本当日导入** |
| **Layer Top** | `user_dict.db` | 本地用户自学习词频（时间衰减）+ 上下文自动造词 + 跨端同步个人词条 | 最高优先级加成，确保常用游戏角色名稳定居首 | **实时写入** |

### 4.3 静态订阅更新与 Windows `mmap` 热重载安全机制

#### 静态源清单格式（`dict-manifest.json`）

```json
{
  "schema_version": 1,
  "generated_at": "2026-11-30T12:00:00Z",
  "packs": [
    {
      "id": "moegirl-acg",
      "name": "萌娘百科 ACG 与游戏角色词库",
      "category": "gaming_acg",
      "version": "2026.11.30",
      "updated_at": "2026-11-30T04:00:00Z",
      "download_url": "https://example.invalid/dicts/moegirl-acg_2026.11.30.tactdict",
      "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
      "size_bytes": 4194304,
      "entry_count": 128500,
      "license": "CC-BY-NC-SA-3.0"
    }
  ]
}
```

#### Windows `mmap` 文件锁问题的工程解法（必须遵守）
在 Windows 上，只要任意宿主进程（如 Notepad、Chrome）中的 `tactinput_tsf.dll` 正在 `mmap` 某个 `.tactdict` 文件，系统会禁止覆盖或删除该文件。直接覆盖更新必然失败！

**强制采用「内容寻址不可变文件 + 原子指针清单」方案**：
1. 下载或本地编译的新词包写入**不可变版本文件名**：`%LOCALAPPDATA%\TactInput\data\dicts\packs\<pack_id>_<sha256前8位>.tactdict`；
2. 校验完整 SHA-256 通过后，`TactInput.exe` 原子更新指针清单 `%LOCALAPPDATA%\TactInput\data\dicts_active.json`（记录当前激活的词包列表、版本、开关与 `priority_bias`）；
3. `tactinput_tsf.dll` 检测到 `dicts_active.json` 版本号或 `mtime` 变更时，重新 `mmap` 新文件并释放旧的 `Mmap` 句柄；
4. `TactInput.exe` 或 `tactinput-daemon.exe` 启动或后台空闲时，自动清理（GC）不再被 `dicts_active.json` 引用的过期 `.tactdict` 文件（若仍被旧进程占用则安全跳过，下次清理）。

---

## 5. 六阶段详细开发路线图（Phase A – Phase F）

### 总览表

| 阶段 | 核心目标 | 主要交付物 | 核心 CI / 自动化验收标准 |
| :--- | :--- | :--- | :--- |
| **Phase A** | 词库格式 v2、离线编译器与基础词库管线 | `ime/` 模块拆分、`TACTDICT v2`、`tools/tact-dict-builder`、`base_zh` & `base_en` 编译管线 | 30 万词+Bigram 编译 `< 10s`；`MmapDictV2` 脏内存 `< 5MB`；单次查词 `< 50µs`；`cargo tree` 零网络 |
| **Phase B** | 纯 Rust 整句解码引擎 + 三大偏好核心 | 音节图、模糊音、DAG+Viterbi/Beam Search、中英混输、中文标点、可配置 `page_size` | 200+ 句自动化评测集（`liangge`->`两个`、歧义切分、长句整句 Top-1 ≥ 85%、Top-3 ≥ 95%）；全开模糊音 P99 `< 5ms` |
| **Phase C** | 用户自学习、自动造词与 Daemon 共享 | `user_dict.rs`、IPC 协议扩展、Daemon `user_dict.db` 单写者持久化 | 双会话测试：A 选过的新角色名在 B 中立即排第 1；1000 次提交压测零死锁、内存增量 `< 5MB` |
| **Phase D** | Windows TSF 交互、Direct2D 自适应 UI 与设置页 | TSF 标点/热重载、Direct2D `1..=9` 候选自适应布局、`TactInput.exe` 设置页、安装包集成 | `dumpbin /imports` 零网络；100%/150%/200% DPI × 5/7/9 候选无截断；渲染 P99 `< 8ms`；SFX 安装包验证全绿 |
| **Phase E** | 快更词库生态（`.scel` 导入 + 静态订阅更新） | 纯 Rust `.scel`/`.dict.yaml` 解析器、`TactInput.exe` 「词库管理」页、周更词包构建工作流模板 | Mock HTTP 订阅下载 + SHA-256 篡改拦截 + `.scel` 导入后游戏角色名立即可打；TSF 零网络复检通过 |
| **Phase F** | 个人词库 E2EE 多端同步与移动端适配 | `tact-sync` 个人词库密文同步、`UniFFI` 绑定升级（衔接 `e2ee.md` Phase 2/4） | 双端加密同步个人自造词通过；iOS 键盘扩展 `XCTMemoryMetric` 峰值内存仍 `< 35MB` |

---

### Phase A：词库格式 v2、离线编译器与基础词库数据管线

**开发任务**：
1. 将 [`core-rust/tact-core/src/ime.rs`](core-rust/tact-core/src/ime.rs) 拆分为 `core-rust/tact-core/src/ime/` 目录模块，保留所有既有公共 API 与测试通过。
2. 实现 `dict_v2.rs`（`TACTDICT v2` 只读 `MmapDictV2` 与 `LayeredDictionary`）和 `compiler.rs`（支持标准 RIME `.dict.yaml` 多音节权重、UTF-8 `.txt` 词表与 Bigram 统计表编译）。
3. 新增离线 CLI `tools/tact-dict-builder`，编写可复现的数据构建脚本，接入开源基础汉字集（8,105+ 通用规范汉字）、开源拼音高频词库（25–35 万词，如 `rime-ice` 词表提取）、开源中文 Bigram 统计语料，以及 2–3 万高频英文/大小写词与中英混输词表，产出 `base_zh.tactdict` 与 `base_en.tactdict`。
4. 保留极简内置兜底字典仅用于无外部词库时的单元测试兼容，确保生产默认走 `LayeredDictionary`。

**自动化验收标准（CI 门禁）**：
- `tools/tact-dict-builder` 编译 30 万+ 词条与 Bigram 表耗时 `< 10s`。
- `MmapDictV2` 加载完整 `base_zh.tactdict` 校验通过，随机单字/多音节/前缀查询耗时 `< 50µs`，只读映射不产生大块堆复制。
- `cargo tree --manifest-path core-rust/tact-core/Cargo.toml` 验证 **0 网络依赖**；`cargo clippy --all-targets -- -D warnings` 零警告。

---

### Phase B：纯 Rust 整句解码引擎 + 模糊音 + 中英混输 + 标点核心

**开发任务**：
1. **音节图与模糊音（`syllable.rs`, `fuzzy.rs`）**：实现全路径音节 DAG 构建（支持全拼、首字母简拼、混拼 `liang'g`、`v`/`u:`、单引号硬分隔）；实现 `FuzzyPinyinConfig` 全套声/韵母开关与惩罚分注入。
2. **整句解码器（`decoder.rs`）**：基于音节图查 `LayeredDictionary` 构建词格图（DAG Word Lattice），结合 Unigram 词频与量化 Bigram 转移概率（带平滑回退）运行 Viterbi / N-Best Beam Search（`beam_width = 24`），输出流畅整句候选与局部词组候选。
3. **预编辑片段锁定与局部回退（`engine.rs`）**：用户在长句中选择前段词（如 `lianggewanshang` 先选“两个”）时，保留在 Preedit 锁定区（展示 `两个|wan'shang`），全部选完才整体提交给宿主应用；期间按 `Backspace` 可撤销最近锁定的中文词段退回拼音编辑。
4. **中英混输与标点（`mixed_en.rs`, `punctuation.rs`）**：实现英文词库并行检索、非拼音串英文提权、大写字母触发临时英文态、中文全角标点映射、配对引号状态机、数字后半角 `.`/`:` 识别，以及可选中英自动空格。
5. **可自定义每页候选数（`config.rs`, `engine.rs`）**：支持 `page_size: 1..=9` 动态分页与数字键边界保护。

**自动化验收标准（CI 门禁）**：
- 建立无头评测测试集 `tests/ime_benchmark/`（至少 200+ 用例），覆盖：
  - 基础回归与用户反馈场景：`liangge` -> 首选“两个”；`fangan` -> 首选“方案”（同时候选含“反感”）；`changan` -> 首选“长安”；`xi'an` / `xian` -> 准确区分；
  - 整句长句（6–16 音节常见句子、日常对话、开发技术句子）：**Top-1 整句/核心词准确率 ≥ 85%，Top-3 ≥ 95%**；
  - 模糊音专项：开启对应模糊音后 `zongguo` -> “中国”、`niangge` -> “两个”、`sijie` -> “世界”、`lanfang` -> “南方”命中；同时验证精确输入 `zhongguo`、`liangge` 排序**无退化**；
  - 中英混输专项：`github` / `python` / `vscode` 英文居第 1 候选；`cyuyan` -> “C语言”；`GitHub`（大写起头）直接进临时英文并上屏后自动回中文；`3.14` 与 `12:30` 数字后输出半角符号；
  - `page_size = 1, 5, 7, 9` 分页与越界数字键处理全通过；
- **性能压测**：在完整 30 万词库 + **开启全部 13 组模糊音**条件下，连续随机长句单键 `process_key` 延迟 **P99 `< 5ms`**（远低于 `< 16ms` 红线）。

---

### Phase C：用户自学习、自动造词与 Daemon 跨进程共享

**开发任务**：
1. 在 `core-rust/tact-core/src/ime/user_dict.rs` 实现用户词典模型：记录 `(code, text, weight, last_used_ms, hit_count)`，采用带半衰期的时间衰减公式（近期高频词迅速靠前，长期不用自然回落）；实现上下文**自动造词**（用户在 Preedit 中连续手选 2–4 个单字/短词并最终组成整句上屏后，自动合并写入用户新词条）。
2. 扩展 [`core-rust/tact-core/src/ipc.rs`](core-rust/tact-core/src/ipc.rs) 的 `IpcRequest` / `IpcResponse`，新增轻量级本地 IPC 消息（如 `RecordImeCommit`、`QueryUserDictDelta`、`GetUserDictSnapshot`），保持 `tact-core` 零网络实现。
3. 在 [`apps/windows-daemon`](apps/windows-daemon) 中新增单写者持久化存储 `%LOCALAPPDATA%\TactInput\data\user_dict.db`（SQLite/SQLCipher），通过 Named Pipe 向所有 TSF 宿主进程广播或按版本号增量拉取用户词库更新。
4. `apps/windows-tsf` 实现非阻塞/短超时 IPC 同步与异步上报，确保 Daemon 未启动时 TSF 零卡顿、可离线降级。

**自动化验收标准（CI 门禁）**：
- 跨会话集成测试：在模拟 Session A（如 Notepad）中手选拼出词库不存在的新游戏角色名“芙宁娜”（或自定义生僻组合）一次并上屏，验证在 Session B（如 Chrome）中输入其全拼/简拼时直接进入第 1 候选。
- Named Pipe 1,000 次连续 `RecordImeCommit` + `QueryUserDictDelta` 压测：无死锁、零超时阻塞、Daemon 内存增量 `< 5MB`。

---

### Phase D：Windows TSF 交互升级、Direct2D 自适应候选框、设置页与安装包集成

**开发任务**：
1. **TSF 会话与按键路由升级（[`apps/windows-tsf/src/session.rs`](apps/windows-tsf/src/session.rs)）**：
   - 将中文标点键（`, . ? ! ; : ' " ( ) < > \` 等）、大写字母（`Shift + A..Z` 临时英文态）、`Ctrl+.` 中英标点切换纳入 `would_eat_key_down` / `handle_key_down`；
   - 支持 Preedit 内锁定片段的组合显示（已选中文 + 待选拼音分段展示）与 `Backspace` 回退；
   - 基于文件版本/mtime 实现 `ime_config.json` 与 `dicts_active.json` 轻量热加载（含旧 `Mmap` 安全释放）。
2. **Direct2D 自适应候选框（[`apps/windows-tsf/src/ui/model.rs`](apps/windows-tsf/src/ui/model.rs) & [`renderer.rs`](apps/windows-tsf/src/ui/renderer.rs)）**：
   - 支持 `1..=9` 动态候选布局，针对长候选项或 7–9 候选实现自动换行/多行紧凑排布与屏幕工作区边界防溢出贴边；
   - 更新并扩展高 DPI 离屏渲染快照基准测试。
3. **`TactInput.exe` 输入法设置页（[`apps/windows-app`](apps/windows-app)）**：
   - 新增「输入法设置」原生 Win32 面板，持久化到 `%LOCALAPPDATA%\TactInput\data\ime_config.json`：
     - 每页候选数滑块/下拉（`1..=9`，带 `5 / 7 / 9` 快捷按钮）；
     - 模糊音总开关 + 13 组声母/韵母独立勾选框（含“南方常见平翘舌/前后鼻音一键预设”）；
     - 中英混输开关（英文优先提权、大写临时英文、中英自动补空格、智能标点）。
4. **安装包与发布流水线（[`scripts/build_windows_release.ps1`](scripts/build_windows_release.ps1) & [`apps/windows-installer`](apps/windows-installer)）**：
   - 在打包阶段自动编译或校验 `base_zh.tactdict` 与 `base_en.tactdict`，打包进 `TactInputSetup-<ver>-x64.exe` 并安装至 `%LOCALAPPDATA%\TactInput\data\dicts\`（或安装目录只读 `dicts\` 基线目录）。

**自动化验收标准（CI 门禁）**：
- `dumpbin /imports tactinput_tsf.dll` 严格验证 **0 `WS2_32.dll` / `WINHTTP.dll` / `WININET.dll`**。
- Direct2D 离屏快照测试覆盖 `page_size = 5, 7, 9` × `100% / 150% / 200% DPI`，`LayoutMetrics::assert_clean_layout()` 零文本裁剪、零点击区域重叠，帧渲染耗时 **P99 `< 8ms`**。
- `TactInputSetup-<ver>-x64.exe --verify` 校验通过，`e2e_notepad_uia.py` / `tsf_e2e_tests.rs` 端到端输入测试（含 `nihao1`、`liangge1`、标点、中英切换）全绿。

---

### Phase E：快更词库生态（`.scel` / `.dict.yaml` 本地导入 + 客户端单向静态订阅更新）

**开发任务**：
1. **纯 Rust 本地词库编译器扩展（`tact-core/src/ime/compiler.rs`）**：
   - 实现搜狗细胞词库 `.scel` 二进制格式纯 Rust 解析器（读取 UTF-16LE 词条、拼音表映射、自动提取词频生成 `TACTDICT v2` 专题词包）；
   - 完善 `.dict.yaml` 与纯文本 `词\t拼音\t权重`（甚至无拼音纯汉字词表自动按基础字音注音）解析。
2. **`TactInput.exe` 「词库管理」页面与单向静态订阅引擎（[`apps/windows-app`](apps/windows-app)）**：
   - 复用 [`apps/windows-app/src/updater.rs`](apps/windows-app/src/updater.rs) 的 WinHTTP + `.part` 流式下载 + SHA-256 常量时间校验引擎；
   - 支持内置推荐订阅源与用户自定义 `dict-manifest.json` URL（例如 `moegirl-acg`、`zhwiki`、第三方或自建游戏专题源）；
   - 支持本地拖入/选择 `.scel` / `.dict.yaml` / `.txt` 秒级编译为不可变 `.tactdict` 词包；
   - 提供每个词包的**启用/禁用开关、权重调节（低干扰/标准）、版本更新时间展示与一键检查更新**，更新后写入不可变新文件并原子更新 `dicts_active.json`，触发 TSF 热重载与旧词包 GC。
3. **社区周更词库构建流水线模板（`.github/workflows/build-dict-packs.yml` 或独立数据仓模板）**：
   - 提供可一键运行的 GitHub Actions 定时任务模板（每周或手动触发），自动拉取公开 `moegirl` / `zhwiki` / 指定游戏 Wiki 词源，调用 `tact-dict-builder` 生成 `*.tactdict` 与 `dict-manifest.json` 发布到 GitHub Releases。

**自动化验收标准（CI 门禁）**：
- 本地 Mock HTTP Server 集成测试：模拟 `dict-manifest.json` 下发与 `.tactdict` 下载，验证 SHA-256 校验失败自动拒绝并删除 `.part`；校验通过后写入版本化文件并原子切换 `dicts_active.json`。
- `.scel` 解析单测与集成测试：导入测试 `.scel` 细胞词库后，验证其中的游戏角色名可立即在 `PinyinEngineV2` 命中，关闭该词包开关后不再干扰日常候选。
- 复检 `apps/windows-tsf` 零网络静态门禁依然 100% 通过。

---

### Phase F：多端个人词库 E2EE 加密同步与移动端适配（衔接主路线图 Phase 2 / 4）

**开发任务**：
1. **个人自造词与常用词频 E2EE 同步**：将 `UserDictDelta` 接入现有 `core-rust/tact-sync` 加密同步通道（X25519 + HKDF-SHA256 + XChaCha20-Poly1305 / AES-256-GCM），让用户在 Windows 上学会的游戏新词自动加密同步到 iOS / Android / macOS，中继服务器全程零知识。
2. **`UniFFI` 接口升级（[`core-rust/tact-core/src/tact_core.udl`](core-rust/tact-core/src/tact_core.udl)）**：导出 `ImeConfig`（含 `FuzzyPinyinConfig`、`page_size`、`MixedEnConfig`）、分层 `mmap` 词包加载接口与 `UserDictDelta` 导入导出接口，供 Swift / Kotlin 强类型调用。
3. **移动端内存严格适配**：在 iOS Keyboard Extension 中验证多词包 `mmap` 加载总脏内存 `< 5MB`，整扩展峰值物理内存严格满足 `XCTMemoryMetric < 35MB`。

**自动化验收标准（CI 门禁）**：
- 双节点 `tact-sync` 环回集成测试：设备 A 上通过自动造词新增的游戏角色名经 E2EE 中继同步至设备 B 后，设备 B 输入该拼音立即排入第 1 候选；中继服务器日志与抓包不含任何明文词条。
- `cargo clippy --manifest-path core-rust/tact-core/Cargo.toml --features uniffi --all-targets -- -D warnings` 零警告。

---

## 6. 关键风险、开源许可合规与防坑清单

1. **词库开源许可证隔离（GPL-3.0 vs MIT/Apache）**：
   - 部分社区词库或语料（如基于某些 GPL 工具提取的产物）可能带有强传染性协议，而 `rime-ice` 等使用 GPL-3.0，部分公开词表使用 CC-BY / MIT / Apache-2.0。
   - **规避规范**：项目核心代码（`tact-core`、`windows-tsf` 等）与二进制格式设计保持自研清洁；在选用基础词库与专题订阅源时逐一核对上游 LICENSE（优先选用 CC-BY-4.0 / Apache-2.0 / MIT 语料用于随包内置，或将特定社区包作为独立外置可下载数据包在 `dict-manifest.json` 中明确标注协议，不与核心源码混合静态编译）。
2. **Windows `mmap` 文件锁定与句柄泄漏**：
   - **绝对禁止**原地覆盖已激活的 `.tactdict`。必须严格执行「`<id>_<hash8>.tactdict` 不可变文件 + `dicts_active.json` 原子切换 + 延迟 GC」。
   - TSF 端热重载时需先构造并验证新 `LayeredDictionary`，再原子替换 `Arc<LayeredDictionary>`，避免在按键路径出现空词库闪烁。
3. **模糊音导致的候选污染与性能抖动**：
   - 必须通过单元测试锁定“精确拼音词永远优先于同音模糊词”这一不变量（例如开启全部模糊音时，输入 `nihao` 首选仍必须是 `你好`、`zhongguo` 仍必须是 `中国`）。
   - Beam Search 宽度与单跨度最大模糊音展开数必须设置硬上限，防止超长未分隔串（如 24 个连续字母）触发组合爆炸超时。
4. **中英混输与系统快捷键冲突防护**：
   - 在 `apps/windows-tsf/src/session.rs` 中，任何带有 `Ctrl` 或 `Alt` 修饰键的事件（除预设 `Ctrl+Shift+V` 剪贴板面板、`Ctrl+.` 标点切换等显式热键外）必须无条件放行；
   - `CapsLock` 开启时按系统大写习惯直接输出大写字母或遵循英文模式约定，不误触发中文“临时英文态”造成状态混乱。
5. **向后兼容保障**：
   - 所有改造阶段必须保证现有测试（`nihao1` -> `你好`、`zhongwen1` -> `中文`、`shurufa1` -> `输入法`、`ceshi1` -> `测试`、`shijie1` -> `世界`、独立 `Shift` 中英切换、`Ctrl+Shift+V` 剪贴板浮窗）持续 100% 通过。
