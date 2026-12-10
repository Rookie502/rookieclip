# RookieClip 交接文档

> 面向：接手本项目的下一个 AI 助手（或人类开发者）
> 版本：2026-12-10
> 作者：上一任 AI 助手（DSH）
> 仓库：https://github.com/Rookie502/rookieclip

**2026-12-05 进度更新**　M1 本机剪贴板链路和 M2–M4 双机首版已通过 Windows 实测。Tailscale 连接支持配对、双向文本、图片和文件粘贴，以及写回防回环。文件实测覆盖双向各 100 MiB、Unicode 文件名、嵌套目录及空文件。采集、历史查询与配对命令见 [README](../README.md)。下文保留 2026-12-04 的交接快照。

**2026-12-06 进度更新**　M5 Windows 原生首版已通过本机桌面联验。临时使用 `Alt+Shift+V` 唤出面板，中文搜索后用方向键选中第二条，按 Enter 恢复原窗口及输入框焦点，并将选中的文本粘贴到另一进程的原生编辑控件。默认热键仍为 `Alt+V`。

**2026-12-08 进度更新**　alpha.7 的正式界面已迁移至 Slint 1.19.1。Win32 继续处理系统剪贴板、全局热键、托盘、焦点、自动粘贴和窗口定位。旧版源码保存在 `pre-slint-migration`。当前构建、截图及 MCP 入口见 [Slint 开发流程](slint-ui.md)，验证边界见 [迁移验收记录](slint-migration-report.md)。以下章节保留 M0 交接时的设计背景。

---

## 0. 当前交接

| 问题 | 答案 |
|---|---|
| 这是什么 | Windows 和 macOS 上的本机剪贴板历史与 Tailscale 私网同步工具，支持文本、图片和文件 |
| 桌面入口 | 正式界面共用 `crates/daemon/ui`。快捷面板默认是 Windows `Alt+V`、Mac `Option+V`。原生平台代码位于 `crates/daemon/src/desktop` |
| 版本进度 | [beta.7](releases/v0.1.0-beta.7.md) 保留保存设置时的滚动位置。[beta.8](releases/v0.1.0-beta.8.md) 修复细滚轮跳整行，并加入跟随系统无障碍选项的动效 |
| 发布入口 | 对待发布提交手动运行 GitHub Actions 的 CI，启用 `windows_installer`。下载同一次运行的产物，核对 ZIP、DMG 和 Windows 更新源的校验值，再作为 Pre-release 发布 |
| 安装产物 | Windows x64 安装器、ZIP 和 `win-preview` 更新源。macOS Apple 芯片和 Intel 均提供拖拽安装的 DMG、ZIP 和 SHA-256 文件 |
| 绝对不能做 | 逆向闭源二进制；复制 `_research/` 里那份非商业许可的代码；把同步逻辑做成 Windows 服务 |

### 滚动与动效验收

- Windows beta.7 正式程序在独立测试库收到四次 `-30` 细滚轮输入，第 4 次才移动。beta.8 源码的 Fluent 和 Cupertino 预览每次都移动。测试用数据为 100 条模拟历史。
- 两套样式的 Slint 运行时测试均观察到淡入中间帧，淡入期间可输入，开启减少动态效果时立即完成。验证视频保存在本地 `target/ui-previews/motion-scroll/rookieclip-motion-scroll-verification.mp4`。
- macOS 的原生触控板手势、系统减少动态效果开关和窗口观感仍需在实际设备上验证。Mac CI 的安装与启动冒烟测试检查 DMG 拖拽布局、应用签名完整性、菜单栏、热键注册和剪贴板采集。复测步骤见 [Slint 开发流程](slint-ui.md)。

以下章节保留项目早期的设计背景和阶段快照。

---

## 1. 项目是什么

**RookieClip** —— 你的剪贴板，到处都在。

一台电脑复制，另一台直接粘贴。文本、HTML、图片、文件都支持。所有流量走你自己的 Tailscale 私网，不经过任何第三方服务器，不需要注册账号。

定位：**轻量、私有、local-first 的跨设备剪贴板**。

---

## 2. 开发目的（为什么要有这个项目）

### 2.1 真实痛点

用户原本用的是微软商店里的 **ClipSync**（Windows/macOS/Linux，Tauri 2 + Rust + Python）。它的问题：

1. **稳定性差**：点击「暂停监听」后整个程序卡死，只能强杀进程。
2. **不支持 Tailscale**：它只走局域网 mDNS + 互联网中继，而用户的核心诉求恰恰是 Tailscale。
3. **没有账号体系**，但跨网要靠作者的公共中继，隐私上不舒服。
4. **源码身份不明**：用户最初以为它是开源项目，想二次开发。

### 2.2 三条路的评估

| 路线 | 结论 | 理由 |
|---|---|---|
| **逆向 `clipsync.exe`** | ❌ 放弃 | Rust 编译产物经 Ghidra 几乎不可能还原成可维护工程；Tauri 前端可提取但后端是黑盒；且若它并非开源，逆向再分发有法律风险 |
| **fork 现有开源项目** | ❌ 放弃 | 详见 §2.3，两条都不成立 |
| **从零自研** | ✅ **采用** | 技术难点（CF_HDROP 文件剪贴板、回环抑制、Tailscale 路由、悬浮面板焦点恢复）在任何底座上都必须自己写，底座能省的只是托盘/设置页这类样板代码 |

### 2.3 为什么 fork 不成立（关键事实，已核实）

用户在 `_research/` 里克隆了候选项目，逐项核对后确认：

**① `kai3316/clipsync` 极可能就是他商店里那个版本**（技术栈完全吻合：Tauri 2 宿主约 9.7k 行 Rust + Python 3.12 sidecar 约 10.2 万行 / 257 个文件；Windows/macOS/Linux；SQLite 历史；8 位配对码；悬浮粘贴面板）。

**但它的许可证是 `PolyForm Noncommercial License 1.0.0`，不是开源许可**：

- ✅ 个人使用、学习、研究、非商业项目：免费，允许修改
- ❌ 商业使用、组织内部用于业务、分发修改版或衍生版本：需作者单独授权

**② 它主动排除了 Tailscale。** 全仓库 `tailscale` 只出现一次，在 `internal/transport/discovery.py` 的 `_VIRTUAL_MARKERS` 里——那是一张「虚拟网卡黑名单」，`tailscale`、`wireguard`、`zerotier`、`clash`、`wsl`、`docker` 都在里面。它的设计意图是「只走真实 LAN」，与本项目的第一需求方向相反。

**结论**：本项目采用 **MIT**，原创实现，不复制任何非商业许可项目的代码。详见 [ADR-0003](adr/0003-license-hygiene.md)。

> ⚠️ **给接手的 AI**：不要因为「参考一下」就去抄 `_research/` 里的代码。抄一行，整个 RookieClip 就变成衍生作品，MIT 开源资格当场失效。读思路可以，抄代码不行。

### 2.4 产品目标

| 编号 | 目标 | 验收方式 |
|---|---|---|
| G1 | 文本 / HTML / 图片双向同步 | 双机复制后对端 300ms 内可粘贴 |
| G2 | 真·文件剪贴板：A 复制文件，B 直接 Ctrl+V | 100MB 文件校验一致且可粘贴 |
| G3 | 只走 Tailscale 私网，无账号无云端 | 抓包确认无第三方出站连接 |
| G4 | 开机自启、常驻托盘、静默运行 | 登录后无窗口弹出 |
| G5 | 全局热键（默认 Alt+V）唤出右下角悬浮面板 | 唤出到可交互 < 100ms |
| G6 | 暂停/恢复不阻塞界面 | 暂停响应 < 50ms 且界面可操作 |
| G7 | 72 小时长跑零崩溃 | soak test |

### 2.5 非目标（v1 明确不做）

- ❌ Windows 服务（剪贴板在 Session 0 不可用，见 ADR-0001）
- ❌ 账号体系、云中转、订阅
- ❌ 移动端
- ❌ LAN 自动发现（mDNS），见 ADR-0002
- ❌ 跨平台发布（但核心层必须保持可移植）

---

## 3. 开发思路（设计哲学）

这部分比代码重要。理解了这七条，你就能判断新需求该不该做、该怎么做。

### 3.1 从「什么会坏」反推架构，而不是从「什么功能」正向堆

用户那个工具「点暂停就卡死」，本质是 UI 线程同步等待后台线程退出，而后台线程正阻塞在剪贴板锁上——经典死锁。

所以架构的第一性问题是：**「怎么保证任何一个执行体卡住，都不会传染给别人？」** 答案就是 Actor 分层 + 有界队列 + 监督树。功能是后话。

### 3.2 不重复造轮子，尤其不重复造「别人已经踩完坑的轮子」

Tailscale 已经解决了 NAT 穿透、最短路径、DERP 中继兜底。我们再实现一遍「多候选地址竞速」，只会把它踩过的坑重踩一遍。

**判据**：如果一个能力已经被依赖项可靠提供，我们就只做「读取它、信任它、在它不可用时给出清晰错误」，不做「重新实现它」。

### 3.3 用「复杂度预算」做取舍

mDNS 自动发现被砍掉，理由不是「难」，而是它**同时**带来三类故障源：多播被防火墙拦截、网卡枚举误判、多候选竞速抖动。而它的收益（在没有 Tailscale 的场景下自动发现）在本项目里几乎为零。

砍掉它省了约 1.5–2 天工作量，还少了一大类线上问题。**功能不是越多越好，是「单位复杂度的收益」越高越好。**

### 3.4 许可证优先于代码复用

宁可多写两周，也不引入一个会毁掉项目许可证的依赖或代码片段。

### 3.5 可验证性优先：M0 先建 CI，再写功能

第一版提交里没有业务功能，但有完整的 CI（clippy / test / release build / Linux 可移植性）。原因：这个开发环境没有本地 Rust，CI 是唯一能证明「代码真的能编译」的地方。

**先有反馈回路，再写代码。**

### 3.6 失败要隔离，不要「全局优雅降级」

一个 worker panic 不该带走整个进程；一次剪贴板读取超时不该让界面卡住；一个 peer 掉线不该影响其他 peer。每个故障域都要有明确的边界和重启策略。

### 3.7 身份与地址分离

设备身份是公钥指纹（`DeviceId`），网络地址只是「路由」。换 Wi-Fi、换网线、换 IP、换隧道，都不影响配对关系。

这条不只是网络设计，也是**产品设计**：用户永远不需要「重新配对」。

---

## 4. 已锁定的决策（不要再重新讨论）

这些是用户明确拍板过的，除非用户主动推翻，否则不要提议改动。

| 编号 | 决策 | 用户原话/依据 |
|---|---|---|
| D1 | **两种文件同步都做**，真·文件剪贴板为主路径，托盘主动发送为兜底 | 按推荐执行 |
| D2 | **持久化历史**：200 条 / 512MB / 30 天 / 单图 20MB | 按推荐执行 |
| D3 | **Windows 优先**，核心层保持可移植，v1 不发 macOS/Linux | 按推荐执行 |
| D4 | 架构采用**方案 C**：单进程 + 严格 Actor 分层，`core` 无 GUI 依赖 | 已同意 |
| D5 | 传输**只走 Tailscale**，手动固定 IP 兜底，**不做 mDNS** | 用户："可以完全依赖 tailscale，只是保留没有 tailscale 的也可以直接使用固定的局域网 ip" |
| D6 | 悬浮面板 v1 用**方案 2**（有焦点 + 焦点恢复），保留升级到无焦点方案的路 | 已同意 |
| D7 | 全局热键默认 **Alt+V**，可配置，并提示冲突风险 | 已同意 |
| D8 | 项目名 **RookieClip**，MIT 许可证 | 已确定 |

---

## 5. 当前状态（2026-12-04）

### 5.1 Git

| 项 | 值 |
|---|---|
| 远端 | https://github.com/Rookie502/rookieclip |
| 默认分支 | `main` |
| 远端 HEAD | `fd0dc96` |
| 本地 HEAD | `c123154` ⚠️ **领先 1 个提交，尚未 push** |

```
c123154 ci: make rustfmt blocking and make its diff readable   ← 本地，未推送
fd0dc96 chore: bootstrap workspace, architecture docs and CI    ← 远端
```

### 5.2 CI（run #45981536952，对应 fd0dc96）

| Job | 结果 |
|---|---|
| `clippy + test` | ✅ 通过（`clippy -D warnings` 零警告，4 个测试全过） |
| `build (windows x64)` | ✅ 通过，产出 `rookieclip-daemon.exe` artifact |
| `core portability (linux)` | ✅ 通过 |
| `rustfmt` | ❌ 失败（当时是 advisory，不影响整体结论） |

`c123154` 里已经修好了那两处格式问题，并把 rustfmt 改成阻断性。**push 之后预期全绿。**

### 5.3 里程碑

| 阶段 | 内容 | 状态 |
|---|---|---|
| M0 | 架构文档、ADR、workspace、CI | ✅ 完成 |
| M1 | 剪贴板监听 + 读取 + 去重 + SQLite | ⬜ 未开始 |
| M2 | Tailscale 发现 + 传输 + 配对 + 双机文本 | ⬜ 未开始 |
| M3 | 图片同步 | ⬜ 未开始 |
| M4 | 文件剪贴板 | ⬜ 未开始 |
| M5 | 历史 UI + 搜索 + 悬浮面板 | ⬜ 未开始 |
| M6 | 稳定性专项 + 安装包 + 发布 | ⬜ 未开始 |

### 5.4 代码规模

约 450 行 Rust（4 个测试），约 700 行中文文档。**业务功能为 0。**

---

## 6. 代码地图

```
rookieclip/
├─ Cargo.toml                  workspace：members = [core, daemon]
├─ rust-toolchain.toml         stable + rustfmt + clippy
├─ .gitattributes              * text=auto eol=lf
├─ .gitignore                  含 /_research/（第三方代码永不入库）
├─ LICENSE                     MIT
├─ README.md                   项目简介 + 构建方式
├─ NOTES.md                    参考资料与许可证边界（必读）
├─ docs/
│  ├─ architecture.md          ★ 完整架构设计（400 行，15 章）
│  ├─ HANDOVER.md              ← 本文件
│  └─ adr/
│     ├─ 0001-architecture.md  进程与线程模型（为什么不用 Windows 服务）
│     ├─ 0002-transport.md     传输层（为什么砍掉 mDNS）
│     ├─ 0003-license-hygiene.md  许可证红线
│     └─ 0004-quick-panel.md   悬浮面板与焦点恢复
├─ crates/
│  ├─ core/                    ★ 纯库，禁止依赖 GUI
│  │  └─ src/
│  │     ├─ lib.rs             模块声明 + 五条硬规则
│  │     ├─ error.rs           Error 枚举（TailscaleMissing / Failed / Parse / Io）
│  │     ├─ model.rs           DeviceId（公钥指纹）、ClipKind、Clip
│  │     ├─ config.rs          Settings 默认值（200/512MB/30天/20MB/47820/Alt+V）
│  │     └─ discovery/
│  │        ├─ mod.rs          Route 枚举（Tailscale / Manual）
│  │        └─ tailscale.rs    ★ tailscale status --json 解析器 + 3 个测试
│  └─ daemon/                  无 GUI 宿主，当前只打印配置 + 探测 peer
└─ .github/workflows/ci.yml    4 个 job
```

### 6.1 依赖方向（严格单向）

```
app (未来) → core
core: transport → storage
      pipeline  → { storage, transport }
```

**不存在反向依赖。** `core` 不知道 UI 的存在。

### 6.2 已实现的唯一「真功能」

`crates/core/src/discovery/tailscale.rs`：

- 调 `tailscale status --json`（先找 PATH，再找 `C:\Program Files\Tailscale\tailscale.exe`）
- 解析 `Self` / `Peer` / `TailscaleIPs` / `Online`
- 从混合 IPv4/IPv6 列表里挑出 IPv4
- 容错：`Peer` 缺失、`Peer: null` 都能处理
- 3 个单元测试覆盖上述行为

---

## 7. 架构要点（浓缩版）

完整版看 [architecture.md](architecture.md)。这里只列接手时必须知道的。

### 7.1 执行体划分

| 执行体 | 职责 | 绝对禁止 |
|---|---|---|
| UI 主线程 | 窗口消息、托盘、命令分发 | 任何阻塞调用、Win32 剪贴板 API、SQL |
| clipboard 监听线程 | message-only 窗口 + `AddClipboardFormatListener` | **读取剪贴板内容** |
| clipboard 读取 worker | 全程序唯一允许 `OleGetClipboard` 的地方 | 阻塞 UI、等网络 |
| pipeline actor | 归一化→哈希→去重→回环抑制→分发（单消费者） | 并发处理 |
| storage worker | rusqlite + 有界队列 | 被 async 直接调用 |
| transport | 每 peer 一 task、每传输一 task | 直接访问 DB |
| hotkey 线程 | `RegisterHotKey` / `WH_KEYBOARD_LL` | 回调内做 IO / 弹窗 / 查库 |

### 7.2 五条硬规则（评审时逐条对）

1. **UI 线程零阻塞**：所有 command 必须 `async` 且立即返回。
2. **剪贴板只有一个入口**：除 `core::clipboard::reader` 外，任何模块不得 `use windows::Win32::System::DataExchange`。
3. **所有通道有界 + `try_send`**：队列满时丢弃并置 dirty 标志。对剪贴板而言，**合并事件永远优于阻塞**。
4. **所有外部调用必须有超时**：剪贴板锁 1.5s、TCP 连接 5s、单块传输 30s、DB 写 2s。
5. **暂停 = 原子状态位**，不是销毁线程、不是 `join`、不是注销监听器。

### 7.3 回环抑制（三层）

1. 自定义剪贴板格式 `RookieClip.Source`：写入时带 `(DeviceId, ContentHash, Seq)`
2. 内存中最近 5 秒的 `(hash, source)` 集合
3. 协议层 `origin` 字段：内容不回传给来源设备

### 7.4 文件剪贴板的关键时序

**文件必须完整落盘后才能写入剪贴板。** Explorer 是在用户按 Ctrl+V 那一刻才去读路径的；文件没就绪会粘贴出 0 字节文件。

写入时必须同时设置 `Preferred DropEffect = DROPEFFECT_COPY`，否则部分程序按「移动」语义处理。

### 7.5 存储

```sql
clips(id, kind, created_at, source_device, hash, text,
      blob_path, thumb_path, size, pinned, deleted_at)
files(clip_id, rel_path, size, sha256, state)
peers(device_id, name, pubkey, last_seen, online)
transfers(id, direction, peer, total_bytes, done_bytes, state)
settings(key, value)
```

搜索用 FTS5 + **`tokenizer='trigram'`**（中文子串搜索的关键；<3 字符时退化为 `LIKE`）。

---

## 8. 环境与工作流（⚠️ 最容易踩雷的部分）

### 8.1 没有本地 Rust 工具链

当前开发环境（Windows，沙箱）里：

- ❌ `cargo` / `rustc` 不在 PATH，`~/.cargo` 不存在
- ❌ 从沙箱下载 rustup 失败（SSL 连接被拦）
- ✅ 有 `git`、`node` v24、`npm` 11

**所以 AI 无法本地编译、无法本地跑 `cargo fmt`、无法本地跑测试。**

👉 **唯一的验证通道是 GitHub Actions。** 这意味着：

- 写代码要格外保守，优先用最稳定、最少不确定性的 API
- 一次提交别塞太多改动，否则 CI 红了很难定位
- 格式问题（rustfmt）是真实风险，见 §8.4

**建议**：让人类在本地装一次 Rust（`winget install --id Rustlang.Rustup -e`），之后 AI 就能靠人类反馈的 `cargo check` 输出快速迭代。这是提升效率最有效的一步。

### 8.2 AI 推不了代码

沙箱里 `git push` 会失败：

```
fatal: could not read Username for 'https://github.com'
```

原因：没有凭证缓存，且 git 的 MSYS 子进程在沙箱里起不来（`couldn't create signal pipe, Win32 error 5`）。

**工作流**：AI 本地 `git commit` → 人类执行 `git push origin main` → CI 跑 → AI 读结果。

### 8.3 读 CI 日志的正确姿势

| 方式 | 是否可行 |
|---|---|
| `https://api.github.com/repos/.../actions/runs` | ✅ 可读运行状态 |
| `.../actions/runs/{id}/jobs` | ✅ 可读每个 job、每个 step 的状态和耗时 |
| `.../actions/jobs/{id}/logs` | ❌ 403 `Must have admin rights` |
| 浏览器 job 页面 HTML | ❌ 纯 JS 渲染，抓不到内容 |
| `.../check-runs/{id}/annotations` | ✅ **可读**（这是唯一能拿到失败细节的通道） |

因此 `ci.yml` 里的 rustfmt job 特意把 diff 转成了 check annotation：

```powershell
$escaped = $diff -replace '%', '%25' -replace "`r", '%0D' -replace "`n", '%0A'
Write-Host "::error title=rustfmt-diff::$escaped"
```

**如果你要新增任何「失败时需要看细节」的检查，请沿用这个模式。**

### 8.4 rustfmt 的两个隐藏阈值

默认配置里有两个不是 100 的阈值，是格式检查失败的高频原因：

| 配置 | 默认值 | 含义 |
|---|---|---|
| `chain_width` | **60** | 方法链长度上限 |
| `fn_call_width` | **60** | 函数调用参数列表长度上限 |
| `max_width` | 100 | 整行上限 |

写代码时按 60 卡链长和参数列表，能显著减少往返。

### 8.5 其他环境事实

- `web_fetch` 抓 `github.com` 的 HTML 页面会失败或拿到 JS 壳；**用 `api.github.com`**。
- 仓库里 `_research/` 是第三方代码的本地克隆，已被 gitignore，**永远不要提交、不要复制**。
- 提交信息用英文 Conventional Commits；文档和对话用中文。

---

## 9. 下一步：M1 任务清单

目标：**在 daemon 里跑起来，复制一段文字，它能把内容打印出来并写进 SQLite。** 不需要 UI，不需要网络。

### 9.1 依赖

`crates/core/Cargo.toml` 需要加（版本以 crates.io 当时最新为准）：

```toml
[target.'cfg(windows)'.dependencies]
windows = { version = "0.6x", features = [
    "Win32_Foundation",
    "Win32_System_DataExchange",
    "Win32_System_Memory",
    "Win32_System_Ole",
    "Win32_UI_WindowsAndMessaging",
] }

[dependencies]
rusqlite = { version = "0.3x", features = ["bundled"] }
```

> `rusqlite` 的 `bundled` 会从源码编译 SQLite，CI 构建时间会增加 2–3 分钟，但省去系统依赖，值得。
> FTS5 是否可用要用 `PRAGMA compile_options` 验证；不可用时改用 `bundled-full`。

### 9.2 任务分解

| # | 任务 | 交付 | 验收 |
|---|---|---|---|
| 1 | `core::clipboard::listener`：专用线程创建 message-only 窗口（`HWND_MESSAGE`），`AddClipboardFormatListener`，收 `WM_CLIPBOARDUPDATE` 后只 `try_send(ClipboardDirty)` | daemon 能打印「检测到剪贴板变化」 | 连续复制 10 次，打印 10 次（去抖后） |
| 2 | 去抖：150–300ms 窗口，等剪贴板稳定 | 一次复制只产生一次事件 | Excel 里复制（会连发多次）只触发一次 |
| 3 | `core::clipboard::reader`：`OleGetClipboard` + 1.5s 超时重试 + 提取 `CF_UNICODETEXT` / `HTML Format` | daemon 打印内容前 80 字 | 复制中文、英文、多行文本都正确 |
| 4 | 归一化 + SHA-256 哈希 | `Clip { hash, size }` | 同一内容重复复制，哈希一致 |
| 5 | 回环抑制：写入时附加 `RookieClip.Source` 自定义格式；读取时识别并跳过 | 程序自己写回剪贴板不触发同步 | 程序写入后 0 次自触发 |
| 6 | `core::storage`：rusqlite + WAL + schema + 迁移框架 | `clips` 表可写 | 重启后数据还在 |
| 7 | 清理策略：200 条 / 512MB / 30 天，`pinned` 不淘汰 | 超限自动淘汰 | 插入 250 条后只剩 200 |
| 8 | FTS5 trigram 搜索 | `search("关键字")` 可用 | 中文子串能搜到 |
| 9 | 暂停/恢复：`AtomicU8` 状态位 | daemon 支持 `pause` / `resume` 命令 | 暂停期间零捕获，恢复立即生效 |
| 10 | daemon CLI：`--history` 列出历史、`--diagnose` 打印环境 | 可手动验证全链路 | 一条命令看到完整状态 |

### 9.3 建议的实现顺序

先 1→2→3（能看到内容），再 6→7（能存下来），最后 4→5→8→9（细节与安全）。

**每完成 2–3 个任务就提交并让人类 push 一次**，别攒着——CI 是唯一反馈，攒太多红了一片不好定位。

---

## 10. 红线（做了就是错的）

| # | 不要做 | 原因 |
|---|---|---|
| 1 | 逆向、反编译、提取任何闭源二进制的资源或字符串 | 法律风险，且投入产出比极低 |
| 2 | 复制 `_research/` 里任何代码到本仓库 | 会让 MIT 项目变成非商业许可的衍生作品 |
| 3 | 把同步逻辑做成 Windows 服务 | 剪贴板在 Session 0 不可用 |
| 4 | 在 UI 线程上调用剪贴板 API / 做 SQL / 等网络 | 这就是原工具卡死的根因 |
| 5 | 用 500ms 轮询监听剪贴板 | 耗电、延迟、漏事件；用 `AddClipboardFormatListener` |
| 6 | 在 `WM_CLIPBOARDUPDATE` 里直接读剪贴板 | 剪贴板可能被其他程序占用，会阻塞消息泵 |
| 7 | 引入 GPL / AGPL 依赖 | 传染 MIT |
| 8 | 重新实现 Tailscale 已提供的能力（NAT 穿透、路径选择） | 重复造轮子且会重踩坑 |
| 9 | 把文件传输设计成「粘贴时才开始下载」 | Explorer 粘贴时文件必须已就绪 |
| 10 | 不打招呼就大改已锁定的决策（§4） | 用户拍过板，改之前先问 |

---

## 11. 踩坑记录

| 现象 | 原因 | 解法 |
|---|---|---|
| `git clone` 三个 clipsync 全失败 | Git 默认用仓库名做目录名，撞了 | `git clone <url> <自定义目录名>` |
| `cargo fmt --check` 报两处格式 | `chain_width` / `fn_call_width` 都是 60，不是 100 | 链长和参数列表按 60 卡 |
| 拿不到 CI 日志 | 日志 API 要仓库管理员权限 | 把 diff 转成 check annotation，读 annotations API |
| `web_fetch` 抓 github.com 无内容 | 页面是 JS 渲染 | 用 `api.github.com` |
| `git push` 失败 | 沙箱无凭证 + MSYS 管道被拦 | 由人类 push |
| 下载 rustup 失败 | 沙箱 SSL 被拦 | 由人类本地安装 |
| ClipSync 找不到「导出日志」 | 用户实际版本没有这个 UI（代码里有 RPC 接口，但商店版没暴露） | 已放弃这条路，不影响主线 |

---

## 12. 与人类协作的约定

| 项 | 约定 |
|---|---|
| 语言 | 中文 |
| 节奏 | **先讨论方案，得到确认后再动手**；用户说过「先不着急执行」「推进吧」才开工 |
| 交付形式 | 架构类内容在对话里讲清楚，重要结论落成 `docs/` 下的文件 |
| 决策 | 用户拍板过的（§4）不要反复确认，但也不要擅自推翻 |
| 提交 | 英文 Conventional Commits；一个提交做一件事 |
| 推送 | AI 只 commit，人类 push |
| 汇报 | 给结论 + 依据 + 下一步，不要只报「已完成」 |

---

## 13. 接手第一步（10 分钟）

```powershell
# 1. 看状态
cd C:\path\to\rookieclip
git log --oneline -5
git status --short --branch

# 2. 读这三份，按顺序
#    docs/HANDOVER.md（本文）
#    docs/architecture.md
#    NOTES.md

# 3. 确认 CI 状态
#    https://github.com/Rookie502/rookieclip/actions

# 4. 如果本地有 Rust
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# 5. 如果本地没有 Rust
#    先请人类执行：winget install --id Rustlang.Rustup -e
```

确认完这些，就可以从 §9 的 M1 任务 1 开始。

---

## 14. 附：与 ClipSync 的对照（避免重复它的错误）

| 维度 | ClipSync | RookieClip |
|---|---|---|
| 许可证 | PolyForm Noncommercial | MIT |
| 技术栈 | Tauri 2 + Rust 壳 + Python 引擎（11 万行） | Rust 原生（目标 6–8k 行） |
| 网络 | LAN mDNS + 公共中继 | Tailscale 优先 + 手动 IP 兜底 |
| Tailscale | 主动排除（虚拟网卡黑名单） | 一等公民 |
| 暂停 | 会卡死（UI 等后台线程） | 原子状态位，< 50ms |
| 历史 | SQLite | SQLite + FTS5 trigram |
| 崩溃影响 | UI 与引擎同进程，一崩全崩 | Actor 隔离 + 监督树 |

**它证明了产品形态是对的，但它不是我们的地基。**
