# RookieClip

**Your clipboard, everywhere.** Private, local-first, multi-device clipboard sync.

RookieClip 是 Windows 上的跨设备剪贴板工具。在一台电脑复制纯文本、图片或文件，可以通过 Tailscale 在另一台电脑粘贴。HTML 会保存到本机历史。设备之间使用加密连接，RookieClip 无需另注册账号。

> **M5 历史界面首版**。Windows 版支持历史窗口、中文搜索和全局快捷面板。Tailscale 可双向同步纯文本、图片和文件。

## 设计原则

1. **Local-first**：历史和缓存保存在设备上。RookieClip 自身无需注册账号，无云端存储和遥测。
2. **网络是私有的**：双机同步只监听本机的 Tailscale IPv4 地址，并验证配对设备的公钥。固定局域网 IP 兜底在规划中。
3. **后台处理**：剪贴板、网络和存储各有工作线程，通过有界队列通信，窗口负责呈现与键盘交互。
4. **传输有超时**：TCP 连接、同步读取和传输分块使用超时预算，剪贴板锁竞争采用限时重试。
5. **不复制第三方代码**：本项目为原创实现，详见 [许可证卫生说明](docs/adr/0003-license-hygiene.md)。

## 功能进度

| 模块 | 能力 | 状态 |
|---|---|---|
| Clipboard | 剪贴板格式 | 纯文本和图片双向同步，HTML 保存在本机历史 |
| File Transfer | 在 A 复制文件或文件夹，在 B 直接粘贴 | 文件剪贴板已接入 |
| History | SQLite 持久化、FTS5 搜索、自动清理 | 文本、HTML 和图片已接入 |
| Quick Panel | 全局热键唤出悬浮面板，方向键选、回车粘贴 | Windows 原生首版已接入 |
| Transport | Tailscale、端到端加密、固定局域网 IP 兜底 | Tailscale 与加密已接入 |

## 仓库结构

```
rookieclip/
├─ crates/
│  ├─ core/       # 纯库：剪贴板、传输、存储、发现。不依赖任何 GUI
│  └─ daemon/     # Windows 采集、同步、历史窗口和快捷面板
├─ docs/
│  ├─ architecture.md
│  └─ adr/        # 架构决策记录
└─ .github/workflows/
```

`crates/core` **不允许**依赖 GUI 工具包。这条约束保证它未来可以原样搬进 Tauri 应用，或拆成独立守护进程（见 [ADR-0001](docs/adr/0001-architecture.md)）。

## 运行 Windows x64 便携版

解压 [GitHub Releases](https://github.com/Rookie502/rookieclip/releases) 的便携 ZIP，在解压目录打开 PowerShell。

```powershell
.\rookieclip-daemon.exe --ui
```

双机同步需要两台设备已登录同一 Tailscale 网络，并完成 RookieClip 配对。具体命令见下文。便携预览版手动启动，本机历史和文件缓存使用用户数据目录。

## 构建

需要 Rust stable 1.89 或更新版本，见 `rust-toolchain.toml`。

```powershell
cargo build --workspace
cargo test --workspace
cargo run -p rookieclip-daemon
```

GitHub CI 运行格式检查、Windows Clippy 和测试，以及 Linux 核心库测试。检查通过后构建 Windows x64 Release，并生成便携 ZIP 及 SHA-256 校验文件。

在已登录的 Windows 会话中启动 daemon，复制一段文本后可在另一个终端查看历史。停止并重新启动 daemon 后，同一条历史仍可查询。

```powershell
cargo run -p rookieclip-daemon -- --history
cargo run -p rookieclip-daemon -- --entries
cargo run -p rookieclip-daemon -- --search '关键字'
```

数据库默认位于 `%LOCALAPPDATA%\RookieClip\history.sqlite3`。可在监听和查询时设置相同的 `ROOKIECLIP_DB_PATH` 使用独立测试库。启动采集时会自动升级旧数据库。`--history` 和 `--search` 每行输出一个纯文本字符串，`--entries` 还会列出图片 ID 和尺寸。图片以 PNG 文件存放在数据库旁的 `history.sqlite3.images` 目录。查询结果按最新复制时间排序，最多 200 条。

在运行采集的终端输入 `pause` 或 `resume` 可以暂停或恢复采集。恢复后从下一次复制开始记录。用 `--entries` 查询历史 ID，再在采集终端输入 `writeback <id>` 将该条写回系统剪贴板。写回会带上本地来源标记，监听器识别后跳过入库。

去重时统一纯文本的换行并忽略末尾空白，HTML 片段也参与内容比较。同一内容再次复制会更新原条目的时间。搜索按纯文本子串匹配，支持单字、双字和更长的中文关键词。历史在启动时、采集后和空闲时自动清理。默认保留 30 天，最多 200 条、512 MiB 剪贴板内容，固定条目始终保留。

## Windows 历史窗口与快捷面板

```powershell
cargo run -p rookieclip-daemon -- --ui
```

`--ui` 启动采集并打开历史窗口。用 `--panel` 可以从隐藏状态启动。两者都可以追加 `--sync` 以启用已配置的 Tailscale 同步。历史窗口可以浏览近期记录、搜索中文并复制选中项。图片在列表里显示尺寸。

默认全局快捷键是 `Alt+V`，在鼠标所在屏幕的右下角唤出面板。如果组合键被占用，可以在启动前设置 `$env:ROOKIECLIP_HOTKEY = 'Alt+Shift+V'`。在面板直接输入搜索词，按方向键选择，`Enter` 恢复原窗口焦点并粘贴。`Ctrl+Enter` 只复制，`Esc` 关闭。Windows 拒绝恢复焦点或注入键盘时，面板会提示手动粘贴。

## Tailscale 双机剪贴板同步

1. 两台 Windows 登录同一 tailnet，在各自的用户会话运行 `rookieclip-daemon.exe --devices`，确认能看到对方的 Tailscale IPv4 地址。
2. 在 A 运行 `rookieclip-daemon.exe --pair-host <B 的 IPv4>`。在 B 运行 `rookieclip-daemon.exe --pair-join <A 的 IPv4>`，输入 A 显示的六位配对码。比较两端随后显示的短校验串，一致时在两端输入 `yes`。
3. 两台机器各自运行 `rookieclip-daemon.exe --sync`。复制文本、图片或文件后，在对端粘贴。两端需要允许对方通过 Tailscale 访问 TCP 47820。同步单条文本上限为 1 MiB。

现有 RookieClip 配对可继续使用。图片同步要求两端都升级到 M3。程序读取 PNG、DIBV5 或 DIB，以无损 PNG 传输，再向 Windows 提供 PNG、DIBV5 和 DIB。PNG 和 DIBV5 保留透明度。单图上限为 20 MiB PNG 和约 1678 万像素。

配对关系和历史一起存放在本机数据库。同步只监听本机 Tailscale IPv4，传输使用 TLS 1.3，并双向验证配对时固定的公钥指纹。收到的文本和图片先写入历史，再写回系统剪贴板。刚采集到本机复制时，远端写回会等待最多约 3 秒。等待期间剪贴板再次变化时，守护进程保留本机剪贴板，收到的内容仍可在历史或文件缓存中找到。写回时会带来源标记，避免被当作本机新复制再次发送。

文件同步要求两端都升级到 M4。可以从资源管理器复制多个普通文件和文件夹。接收端完成分块及整文件 SHA-256 校验后，会把已落盘的路径写入剪贴板。文件写回使用复制语义。单批上限为 2 GiB，包含最多 2048 个文件或目录。接收文件保存在数据库旁的 `.files` 缓存，首版保留已接收批次以供粘贴，缓存上限为 4 GiB 或 128 批。

## 文档

- [开发交接文档](docs/HANDOVER.md) ← 新接手请先读这份
- [架构设计](docs/architecture.md)
- [ADR-0001 进程与线程模型](docs/adr/0001-architecture.md)
- [ADR-0002 传输层：Tailscale 优先](docs/adr/0002-transport.md)
- [ADR-0003 许可证卫生](docs/adr/0003-license-hygiene.md)
- [ADR-0004 悬浮剪贴板面板](docs/adr/0004-quick-panel.md)

## 许可证

[MIT](LICENSE)。本仓库不包含任何第三方专有代码；参考资料与边界见 [NOTES.md](NOTES.md)。
