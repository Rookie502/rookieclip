# RookieClip 架构设计

> 初版为 M0 设计，桌面实现已按 alpha.7 更新。当前构建及 GUI 开发入口见 [Slint 开发流程](slint-ui.md)。
> 读者：实现者、评审者

---

## 1. 目标与非目标

### 1.1 目标

| 编号 | 目标 | 验收方式 |
|---|---|---|
| G1 | 多设备文本 / HTML / 图片双向同步 | 双机复制后对端 300ms 内可粘贴 |
| G2 | 真·文件剪贴板：A 复制文件，B 直接 Ctrl+V | 100MB 文件校验一致且可粘贴 |
| G3 | 只走 Tailscale 私网，无需账号与云端 | 抓包确认无第三方出站连接 |
| G4 | 开机自启、常驻托盘、静默运行 | 登录后无窗口弹出 |
| G5 | 全局热键唤出悬浮面板快速取用历史 | 唤出到可交互 < 100ms |
| G6 | 暂停 / 恢复不阻塞界面 | 暂停响应 < 50ms 且界面可操作 |
| G7 | 72 小时长跑零崩溃 | soak test |

### 1.2 非目标（v1 明确不做）

- 不做 Windows 服务（剪贴板在 Session 0 不可用，见 ADR-0001）
- 不做账号体系、云中转、订阅
- 不做移动端
- 不做 LAN 自动发现（mDNS），见 ADR-0002
- 不做逆向或复用任何闭源 / 非商业许可项目的代码，见 ADR-0003
- 不做跨平台 v1 发布，但核心层必须保持可移植

---

## 2. 术语

| 术语 | 含义 |
|---|---|
| **Clip** | 一次剪贴板捕获的内容单元（文本 / HTML / 图片 / 文件列表） |
| **DeviceId** | 设备身份，公钥指纹的 32 字节摘要。**与 IP 无关** |
| **Route** | 到达某设备的某条网络路径（Tailscale 或手动 LAN） |
| **Peer** | 已配对的远端设备，持有 DeviceId 与一组 Route |
| **Actor** | 拥有独立执行体、只通过有界队列通信的组件 |
| **回环抑制** | 防止 A→B→A→B 无限同步的机制 |

---

## 3. 系统总览

```
                    ┌─────────────────────────────────────────┐
                    │            RookieClip 进程               │
                    │                                         │
  系统剪贴板 ◄──────►│  clipboard 监听线程 (message-only 窗口)  │
                    │        │ try_send(dirty)                │
                    │        ▼                                │
                    │  clipboard 读取 worker (唯一持锁者)      │
                    │        │ Clip                           │
                    │        ▼                                │
                    │  pipeline actor (单消费者, 保序)         │
                    │    ├──► storage worker ──► SQLite        │
                    │    └──► transport ──► tokio runtime      │
                    │                          │              │
                    │  UI 主线程 ◄── events ◄──┘              │
                    │  (Slint + Win32 系统接口)               │
                    └───────────────┬─────────────────────────┘
                                    │ TCP (TLS 1.3, pinned)
                                    ▼
                          Tailscale 100.x / 手动 LAN IP
```

依赖方向严格单向：`app → core`，`core` 内部 `transport → storage`、`pipeline → {storage, transport}`，**不存在反向依赖**。

---

## 4. 进程与线程模型

### 4.1 进程形态

`rookieclip-daemon.exe` 在同一进程中运行 Windows 桌面宿主与业务线程。`rookieclip-core` 独立于 GUI。便携启动器 `RookieClip.exe` 启动宿主后退出，历史库锁负责单实例。

代价与收益的权衡见 [ADR-0001](adr/0001-architecture.md)。

### 4.2 执行体划分

| 执行体 | 职责 | 只允许做 | 绝对禁止 |
|---|---|---|---|
| **UI 主线程** | 窗口消息、托盘、命令分发 | 转发、`try_send`、立即返回 | 任何阻塞调用、Win32 剪贴板 API、SQL |
| **clipboard 监听线程** | message-only 窗口 + `AddClipboardFormatListener` | 记时间戳、去抖、`try_send(dirty)` | **读取剪贴板内容** |
| **clipboard 读取 worker** | 全程序唯一允许 `OleGetClipboard` / `OpenClipboard` 的地方 | 带超时重试的读取 | 阻塞 UI、等待网络 |
| **pipeline actor** | 归一化 → 哈希 → 去重 → 回环抑制 → 分发 | 严格单消费者、保序 | 并发处理 |
| **storage worker** | rusqlite（同步库）+ 有界队列 | 顺序执行 SQL | 被 async 直接调用 |
| **transport** | 每个 Peer 一个 task；每次传输一个 task | 所有 socket 带超时 | 直接访问 DB |
| **hotkey 线程** | `RegisterHotKey` / `WH_KEYBOARD_LL` | 回调内只 `try_send` 后立即返回 | 回调内做 IO / 弹窗 / 查库 |

### 4.3 五条硬规则

实现与评审时逐条核对，违反即为阻塞性缺陷：

1. **UI 线程零阻塞**：所有 command 必须 `async` 且立即返回，结果通过事件推回前端。
2. **剪贴板只有一个入口**：除 `core::clipboard::reader` 外，任何模块不得 `use windows::Win32::System::DataExchange`。
3. **所有通道有界 + `try_send`**：队列满时丢弃并置 dirty 标志。对剪贴板而言，**合并事件永远优于阻塞**。
4. **所有外部调用必须有超时**：剪贴板锁、TCP 连接、DNS、文件 IO。
5. **暂停 = 原子状态位**，不是销毁线程、不是 `join`、不是注销监听器。暂停时监听线程照常收事件，由 pipeline 丢弃。

> 规则 5 直接来自对现有工具"点暂停就卡死"的故障复盘：UI 线程同步等待后台线程退出，而后台线程正阻塞在剪贴板锁上，形成死锁。

### 4.4 状态机

```
        ┌──────────┐  user pause   ┌──────────┐
        │ Running  │──────────────►│  Paused  │
        └────┬─────┘◄──────────────└──────────┘
             │        user resume
             │ session lock / network lost
             ▼
        ┌──────────┐
        │ Degraded │  (本地照常记录，不广播)
        └──────────┘
```

M1 的暂停和恢复由一个原子状态字控制。状态字还记录采集代次和恢复时的 Windows 剪贴板序号，用来丢弃暂停前尚未处理的采集结果，并从恢复后的下一次复制继续采集。

---

## 5. 模块划分

```
crates/core/src/
├─ model/        Clip, DeviceId, ClipKind, Peer, Route
├─ config/       Settings 与默认值
├─ clipboard/    监听、读取、写入、回环抑制
├─ pipeline/     归一化、去重、分发
├─ discovery/    tailscale status 解析、手动路由表
├─ transport/    连接管理、帧编解码、TLS、配对
├─ storage/      SQLite schema、迁移、历史、清理
└─ error.rs      统一错误类型
```

`crates/daemon/` 目前是一个最小宿主，用于在没有 UI 的情况下跑通诊断链路（打印配置与发现的 Peer）。

---

## 6. 剪贴板子系统

### 6.1 监听

- 专用线程创建 **message-only 窗口**（`HWND_MESSAGE`），调用 `AddClipboardFormatListener`
- 收 `WM_CLIPBOARDUPDATE` 后**只做一件事**：`try_send(ClipboardDirty)`
- **去抖 150–300ms**：一次复制可能触发多次 `WM_CLIPBOARDUPDATE`（应用逐个设置格式），必须等剪贴板稳定后再读

不使用 500ms 轮询：耗电、延迟高、且会漏掉快速连续的复制。

### 6.2 读取

- 优先 `OleGetClipboard`（`IDataObject`），它内部自带重试，比裸 `OpenClipboard` 稳健
- 必须用 `OpenClipboard` 时，失败后指数退避重试，总预算 1.5s
- 支持的格式：`CF_UNICODETEXT`、`HTML Format`、`CF_DIB`/`PNG`、`CF_HDROP`

### 6.3 回环抑制（三层）

1. **自定义剪贴板格式** `RookieClip.Source`：写入时附带 `(DeviceId, ContentHash, Seq)`，读到自己的标记直接跳过
2. **近期已应用集合**：内存中保留最近 5 秒的 `(hash, source)`，命中即忽略
3. **协议层 origin 字段**：任何内容都不回传给来源设备

补充：部分编辑器粘贴时会规范化内容并重设剪贴板，产生新哈希。通过内容归一化（去尾部空白、统一换行符）降低误判。

### 6.4 写入策略

远端内容到达时：

- 默认**立即写入本机剪贴板**（最接近"一块剪贴板"的体验）
- **例外**：若本机在过去 3 秒内刚有新复制，则排队不覆盖，改为托盘通知
- 设置项可改为"只入历史，手动取用"

---

## 7. 传输子系统

详细决策见 [ADR-0002](adr/0002-transport.md)。

### 7.1 身份与路由分离

```rust
struct Peer {
    device_id: DeviceId,      // 公钥指纹，永不变
    routes: Vec<Route>,       // 可增删，可失效
    active: Option<Route>,
}

enum Route {
    Tailscale { ip: Ipv4Addr },        // 100.x
    Manual { ip: Ipv4Addr, port: u16 },
}
```

**DeviceId 决定"是谁"，Route 决定"怎么走"。** 换网、换 IP、换隧道都不影响配对关系。

### 7.2 路由选择

| 场景 | 行为 |
|---|---|
| 双方 Tailscale 在线 | 只走 Tailscale。最短路径、NAT 穿透、DERP 兜底全部交给 Tailscale |
| 一方无 Tailscale | 降级到 Manual 路由（用户手填固定 IP） |
| 都无 Tailscale | 纯手动模式 |

不做 mDNS、不做多候选竞速、不做网卡枚举。理由：Tailscale 已解决"最短路径"，我们重复实现只会引入它踩过的坑。

### 7.3 传输协议

- 传输层：TCP，默认端口 **47820**，只绑定 `100.x` 地址（Manual 模式绑定指定地址）
- 加密：**TLS 1.3 + 证书 pinning**。每设备自签证书，配对时 pin 指纹
- 分帧：长度前缀（u32 BE）+ 序列化负载
- 控制面用 JSON（便于调试），数据面用紧凑二进制

> Tailscale 的 WireGuard 只保护链路，**不保护"tailnet 内的其他设备"**。应用层加密不可省略。

### 7.4 配对

1. 每台设备生成 Ed25519 自签证书，私钥通过用户级 DPAPI 加密落盘。TLS 1.3 用 X25519 做会话密钥交换。
2. A 为指定在线节点生成一次性六位码。B 输入配对码，双方用与 TLS 会话绑定的 SPAKE2 验证，并分别显示短校验串。
3. 两端确认一致后，各自固定对方的公钥指纹，并用 Tailscale 稳定节点 ID 查找后续路由。运行同步时，双方在接收负载前校验固定的公钥。

### 7.5 文件传输

见 §8。

---

## 8. 文件子系统

### 8.1 真·文件剪贴板流程

```
A: Ctrl+C 文件
   → 读 CF_HDROP 得到路径列表
   → 发送清单（名字 / 大小 / mtime / 目录树 / 总大小）
B: 接受（自动或提示）
   → 分块拉取（1–4MB/块，每块 SHA-256）
   → 落盘 %LOCALAPPDATA%\RookieClip\cache\<transfer-id>\
   → 全量校验通过 → 原子 rename 到最终目录
   → 写入剪贴板：CF_HDROP + Preferred DropEffect = DROPEFFECT_COPY
   → Ctrl+V 可粘贴
```

### 8.2 关键约束

| 约束 | 原因 |
|---|---|
| **文件必须完整落盘后才能写入剪贴板** | Explorer 在粘贴那一刻才去读路径；文件没就绪会粘贴出 0 字节文件 |
| 必须写 `Preferred DropEffect = DROPEFFECT_COPY` | 否则部分程序按"移动"语义处理 |
| 缓存目录与历史清理解耦 | 被剪贴板引用的文件不能被历史清理删掉（引用计数） |
| v1 不做虚拟文件 / 按需下载 | 需要实现 `IStream` 延迟渲染，复杂度极高 |

M4 首版将完成的批次保存在数据库旁的 `.files` 目录，通过程序来源标记和缓存路径过滤抑制回传。首版保留缓存供后续粘贴，达到 4 GiB 或 128 批时暂停接收新批次。

### 8.3 传输健壮性

- 分块校验 + 整文件 SHA-256
- 断点续传：`transfers` 表记录已完成块位图
- 重名处理：`name (2).ext`
- 上限：单文件 2GB（v1），超限明确报错

---

## 9. 存储子系统

### 9.1 Schema 草案

```sql
clips(id, kind, created_at, source_device, hash, text,
      blob_path, thumb_path, size, pinned, deleted_at)
files(clip_id, rel_path, size, sha256, state)
peers(device_id, name, pubkey, last_seen, online)
transfers(id, direction, peer, total_bytes, done_bytes, state)
settings(key, value)
```

### 9.2 要点

- **WAL 模式**，`synchronous = NORMAL`
- 图片：原图存文件，**缩略图 256px 单独存**，列表只加载缩略图
- 大文件：内容在缓存目录，DB 只存元数据与传输状态
- 搜索：FTS5 使用 **`tokenizer='trigram'`**，这是中文子串搜索的关键；查询 <3 字符时退化为 `LIKE`

### 9.3 清理策略

| 维度 | 默认值 |
|---|---|
| 最大条数 | 200 |
| 最大容量 | 512 MB |
| 保留期限 | 30 天 |
| 单图上限 | 20 MB |

`pinned` 条目不受任何维度淘汰。清理在独立事务中执行，失败不影响主流程。

---

## 10. UI 子系统

### 10.1 组成

- Win32 托盘：打开或收起快捷面板，右键进入设置、切换自动启动和退出
- Slint 主窗口：历史、同步、常规、储存、隐私和关于
- **悬浮面板**：全局热键（默认 `Alt+V`）唤出，右下角，方向键选，回车直接粘贴

Slint 驱动主线程事件循环，隐藏的 Win32 窗口接收托盘和全局热键。两个 Slint 窗口使用同一套历史数据模型和设计组件。数据库搜索、配对、容量查询、图像生成和剪贴板写回在工作线程处理。无窗口命令行入口继续独立运行。

### 10.2 悬浮面板的焦点问题

方案取舍见 [ADR-0004](adr/0004-quick-panel.md)。v1 采用「有焦点面板 + 焦点恢复」：

1. 唤出前记录 `GetForegroundWindow()`
2. 面板获取焦点，用户选择
3. 用 `SetForegroundWindow(target)` 交还焦点后立即隐藏面板。核对前台窗口、原控件焦点和剪贴板版本，再用 `SendInput` 发出 `Ctrl+V`。

已知限制：
- **UIPI**：目标窗口若以管理员权限运行，非提权进程无法注入输入 → 降级为"已复制，请手动粘贴"
- 焦点恢复可能被前台锁拒绝 → `AttachThreadInput` 兜底 + 最多 3 次重试

### 10.3 性能

面板必须在 100ms 内打开。内存中常驻最近 50 条的摘要缓存（文本前 200 字 / 缩略图路径 / 文件图标），打开时不查 DB、不读原图。

---

## 11. 可靠性设计

### 11.1 监督树

- 每个 worker 周期性写心跳时间戳（`AtomicU64`）
- watchdog 线程每 5s 检查，超时则**单独重启该 worker**，不杀整个进程
- worker 内部 `catch_unwind`，panic 不传染
- 进程级 panic hook：写崩溃日志 + minidump，下次启动提示"上次异常退出"

### 11.2 超时预算

| 操作 | 预算 |
|---|---|
| 剪贴板读取 | 1.5s |
| TCP 连接建立 | 5s |
| 单块传输 | 30s |
| DB 单次写 | 2s |

### 11.3 边界场景

| 场景 | 期望行为 |
|---|---|
| 睡眠唤醒 | 5s 内恢复连接 |
| 断网 10 分钟 | 自动重连，指数退避，无需人工 |
| Tailscale 重启 | 重新读取 status，刷新路由表 |
| 剪贴板被长期占用 | 记录告警，跳过该次捕获，不重试到卡死 |
| 对端版本不兼容 | 握手阶段拒绝并提示升级 |

---

## 12. 可观测性

- 结构化日志（`tracing`），按天滚动，保留 7 天
- 每条日志带 `trace_id`，可从"剪贴板捕获"追到"网络发送"再到"落库"
- 日志级别默认 `info`，可在设置中切到 `debug`
- 崩溃转储单独存放，不随日志清理

---

## 13. 安全模型

| 威胁 | 对策 |
|---|---|
| 同 tailnet 的其他设备 | 应用层 TLS + 公钥 pinning（不依赖 Tailscale ACL） |
| 局域网嗅探（Manual 模式） | 同上，全程加密 |
| 中间人配对 | 6 位码 + 双向短校验串确认 |
| 本地凭据泄露 | 身份私钥用 DPAPI 加密 |
| 恶意剪贴板内容 | 不执行、不解析脚本；HTML 仅作为数据同步 |
| 敏感内容外泄 | 规划中：按窗口标题/格式排除密码管理器 |

---

## 14. 里程碑

| 阶段 | 内容 | 状态 |
|---|---|---|
| M0 | 架构文档、ADR、workspace 骨架、CI | ✅ 本次 |
| M1 | 文本与 HTML 监听、读取、去重、SQLite 历史、写回防回环、暂停和恢复 | 完成 |
| M2 | Tailscale 发现、配对、认证传输和双向纯文本同步 | 首版已接入 |
| M3 | PNG / DIB 采集、图片传输、Windows 写回、图片历史 | 双机首版已验收 |
| M4 | 文件剪贴板、分块与整文件校验、缓存发布 | 双机首版已验收 |
| M5 | 历史 UI、中文搜索、悬浮面板与焦点恢复粘贴 | Windows 原生首版已通过桌面联验 |
| M6 | 稳定性专项 + 安装包 + 发布 | 待开始 |

---

## 15. 风险登记

| 风险 | 影响 | 缓解 |
|---|---|---|
| 剪贴板锁竞争导致捕获失败 | 漏同步 | `OleGetClipboard` + 退避重试 + 失败计数告警 |
| 文件剪贴板时序问题 | 粘贴失败 | 落盘完成后才写剪贴板 |
| 前台锁导致粘贴注入失败 | 面板体验差 | 重试 + `AttachThreadInput` + 降级提示 |
| 桌面宿主崩溃 | 同步中断 | core 与 UI 解耦，保留独立命令行入口（ADR-0001） |
| 未签名 exe 被杀软误报 | 用户不敢装 | 代码签名或发布校验和 |
