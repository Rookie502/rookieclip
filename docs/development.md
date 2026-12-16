# 本地构建与调试

从仓库根目录运行以下命令。发布候选包和更新源的操作见[发布手册](releasing.md)。

## 构建

需要 Rust stable 1.96 或更新版本。Windows x64 推荐 MSVC 工具链及 Windows SDK。

```powershell
cargo build --workspace --locked
cargo test --workspace --locked
cargo run -p rookieclip-daemon --locked -- --popup
```

GitHub CI 运行格式检查、Windows Clippy 和测试，以及 Linux 核心库测试。Windows x64 和 macOS arm64 各生成便携 ZIP 和 SHA-256 校验文件。Mac 构建还会生成 `.dmg` 并执行挂载和安装测试。

```powershell
cargo build --workspace --release --locked --target x86_64-pc-windows-msvc
./scripts/package-windows.ps1 -Executable target/x86_64-pc-windows-msvc/release/rookieclip-daemon.exe -OutputDirectory target/dist
```

Windows 安装包和增量更新的构建步骤见 [Windows 安装和更新](windows-updates.md)。

在 Apple 芯片 Mac 上安装 Xcode Command Line Tools、Rust 和 Python 3.11 或更新版本后，可以本地构建当前架构的便携包和安装包。

```sh
target="$(rustc -vV | sed -n 's/^host: //p')"
cargo build --locked --release --target "$target" -p rookieclip-daemon
python3 scripts/package-macos.py --target "$target" --installer
```

## 本地调试

脚本从 Cargo 读取版本和构建目录，默认把包放在该目录的 `dist` 下。可用 `--executable`、`--output-directory` 和 `--bundle-id` 指定程序、输出目录和应用标识。

Slint Viewer 可直接打开源码、热重载或输出实际渲染的 PNG。预览脚本、MCP 交互验证与 Windows 基准命令见 [Slint 开发说明](slint-ui.md)。

在已登录的 Windows 会话中启动 daemon，复制一段文本后可在另一个终端查看历史。停止并重新启动 daemon 后，同一条历史仍可查询。

```powershell
cargo run -p rookieclip-daemon -- --history
cargo run -p rookieclip-daemon -- --entries
cargo run -p rookieclip-daemon -- --search '关键字'
```

数据库默认位于 `%LOCALAPPDATA%\RookieClip\history.sqlite3`。可在监听和查询时设置相同的 `ROOKIECLIP_DB_PATH` 使用独立测试库。启动采集时会自动升级旧数据库。`--history` 和 `--search` 每行输出一个纯文本字符串，`--entries` 还会列出图片 ID 和尺寸。图片以 PNG 文件存放在数据库旁的 `history.sqlite3.images` 目录。查询结果按最新复制时间排序，默认最多 200 条。

在运行采集的终端输入 `pause` 或 `resume` 可以暂停或恢复采集。恢复后从下一次复制开始记录。用 `--entries` 查询历史 ID，再在采集终端输入 `writeback <id>` 将该条写回系统剪贴板。写回会带上本地来源标记，监听器识别后跳过入库。

去重时统一纯文本的换行并忽略末尾空白，HTML 片段也参与内容比较。同一内容再次复制会更新原条目的时间。搜索按纯文本子串匹配，支持单字、双字和更长的中文关键词。历史在启动时、采集后和空闲时自动清理。默认保留 30 天，默认最多 200 条、512 MiB 剪贴板内容，置顶条目在自动清理时保留。

## 命令行配对与同步

Windows 使用 PowerShell，Mac 使用终端。在可执行文件所在目录操作。

1. 两台设备登录同一 tailnet，在各自的用户会话运行 `./rookieclip-daemon --devices`，确认能看到对方的 Tailscale IPv4 地址。Windows PowerShell 使用 `.\rookieclip-daemon.exe`。
2. 在 A 运行 `./rookieclip-daemon --pair-host <B 的 IPv4>`。在 B 运行 `./rookieclip-daemon --pair-join <A 的 IPv4>`，输入 A 显示的六位配对码。比较两端随后显示的短校验串，一致时在两端输入 `yes`。
3. 两台设备各自运行 `./rookieclip-daemon --sync`。复制文本、图片或文件后，在对端粘贴。两端需要允许对方通过 Tailscale 访问同步端口，默认为 TCP 47820。同步单条文本上限为 1 MiB。

可在启动前设置 `ROOKIECLIP_SYNC_PORT`，参与配对和同步的设备须使用同一个端口。Tailscale CLI 可通过 `ROOKIECLIP_TAILSCALE_CLI` 指定完整路径，适用于 macOS 上通过应用程序安装且 CLI 未加入 `PATH` 的情况。

Windows 可用 `ROOKIECLIP_HOTKEY` 指定测试快捷键。使用 `--popup` 打开快捷面板，`--ui` 打开历史，`--panel` 在后台启动。Mac 安装版的桌面程序位于 `~/Library/Application Support/RookieClip/Desktop/RookieClip.app/Contents/MacOS`。

Windows 正式安装版设置 `ROOKIECLIP_DB_PATH` 后会停用自动更新。验收升级时使用独立系统用户或隔离的安装和数据目录，详见[Windows 更新说明](windows-updates.md)。
