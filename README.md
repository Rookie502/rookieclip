# RookieClip

**Your clipboard, everywhere.** Private, local-first, multi-device clipboard sync.

RookieClip 是一个轻量的跨设备剪贴板工具：在 A 电脑复制，到 B 电脑直接粘贴。支持文本、HTML、图片和文件，所有流量都走你自己的 Tailscale 私网，不经过任何第三方服务器，也不需要注册账号。

> 状态：**M0 / 骨架阶段**。仓库目前包含架构文档、ADR 和可编译的 Rust workspace 骨架，业务功能尚未实现。

## 设计原则

1. **Local-first**：没有账号、没有云端、没有遥测。数据只存在于你自己的设备上。
2. **网络是私有的**：默认只走 Tailscale（`100.x`），Tailscale 不可用时才退化为手动指定的局域网地址。
3. **UI 崩溃不能拖垮同步**：剪贴板、网络、存储各有独立的执行体，通过有界队列通信。
4. **任何外部调用都有超时**：剪贴板锁、TCP 连接、文件 IO，一个都不例外。
5. **不复制第三方代码**：本项目为原创实现，详见 [许可证卫生说明](docs/adr/0003-license-hygiene.md)。

## 计划中的能力

| 模块 | 能力 | 状态 |
|---|---|---|
| Clipboard | 文本、HTML、图片双向同步 | 规划中 |
| File Transfer | 真·文件剪贴板：A 复制文件，B 直接 Ctrl+V | 规划中 |
| History | SQLite 持久化、FTS5 搜索、自动清理 | 规划中 |
| Quick Panel | 全局热键唤出悬浮面板，方向键选、回车粘贴 | 规划中 |
| Transport | Tailscale 优先，固定局域网 IP 兜底，端到端加密 | 规划中 |

## 仓库结构

```
rookieclip/
├─ crates/
│  ├─ core/       # 纯库：剪贴板、传输、存储、发现。不依赖任何 GUI
│  └─ daemon/     # 无 GUI 的宿主进程，用于跑通核心链路与诊断
├─ docs/
│  ├─ architecture.md
│  └─ adr/        # 架构决策记录
└─ .github/workflows/
```

`crates/core` **不允许**依赖 GUI 工具包。这条约束保证它未来可以原样搬进 Tauri 应用，或拆成独立守护进程（见 [ADR-0001](docs/adr/0001-architecture.md)）。

## 构建

需要 Rust stable（见 `rust-toolchain.toml`）。

```powershell
cargo build --workspace
cargo test --workspace
cargo run -p rookieclip-daemon
```

CI 在 Windows 上执行 `fmt` / `clippy` / `test` / `release build`，产物为 `target/release/rookieclip-daemon.exe`。

## 文档

- [开发交接文档](docs/HANDOVER.md) ← 新接手请先读这份
- [架构设计](docs/architecture.md)
- [ADR-0001 进程与线程模型](docs/adr/0001-architecture.md)
- [ADR-0002 传输层：Tailscale 优先](docs/adr/0002-transport.md)
- [ADR-0003 许可证卫生](docs/adr/0003-license-hygiene.md)
- [ADR-0004 悬浮剪贴板面板](docs/adr/0004-quick-panel.md)

## 许可证

[MIT](LICENSE)。本仓库不包含任何第三方专有代码；参考资料与边界见 [NOTES.md](NOTES.md)。
