# RookieClip 的 Slint 开发流程

## 工具版本与职责

Windows 程序固定使用 Slint 1.19.1、Fluent 标准控件和 Winit 软件渲染。Rust 最低版本为 1.95。默认字体为 Windows 的 Microsoft YaHei UI，Slint 通过 Winit 接收系统键盘和 IME 事件。快捷键回调会检查正在进行的 IME 组合。 [Slint 1.19.1](https://github.com/slint-ui/slint/releases/tag/v1.19.1) [桌面后端](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backend_winit/)

`ui/main.slint` 导出快捷面板和主窗口。设计变量、历史条目、设置行、设备列表和储存进度条各由共享组件负责。Rust 用 Slint 属性、数据模型和回调更新视图。历史列表使用 `ListView` 虚拟化，缩略图与来源应用图标由后台线程按需生成并缓存。

Slint 在主线程驱动消息循环。隐藏的 Win32 接收窗口处理全局热键、托盘通知和 Explorer 重建，托盘菜单保留系统原生行为。Slint 窗口显示时取得 HWND，快捷面板通过窗口子类处理边缘缩放。滚轮和触控板输入由 Winit 和 Slint 列表处理。原有剪贴板、历史、配对、同步与自动粘贴流程继续由 Rust 和 Win32 负责。

历史刷新按条目 ID 保留顶部记录及行内滚动偏移。图标或缩略图就绪时只通知受影响的可见行。快捷面板打开时淡入 160 ms，选中项、按钮和开关的过渡为 125 ms。两端通过 `Theme.reduce-motion` 应用系统辅助功能设置，并监听该设置的变化。

## 安装预览工具

从 1.19.1 发布页下载 Windows x64 的 `slint-viewer-x86_64-pc-windows-msvc.zip`，解压至 `target/slint-tools`，也可通过 `-Viewer` 指定其他路径。该发布资产的 SHA-256 为 `3963bb1346c4717c5f77b2b23179691428534f281ccb0eae1446c7fdcd6f44ac`。运行 `slint-viewer.exe --version` 确认版本。编辑器可选装同版 `slint-lsp` 或 Slint 扩展。 [官方发布页](https://github.com/slint-ui/slint/releases/tag/v1.19.1) [Viewer 文档](https://docs.slint.dev/latest/docs/slint/guide/tooling/slint-viewer/)

```powershell
codex plugin marketplace add slint-ui/ai-plugins
codex plugin add slint@slint
```

插件提供文档查询、界面检查及预览说明。Viewer 可单独完成本地渲染和 MCP 自动化。 [官方 Codex 插件](https://docs.slint.dev/latest/docs/slint/guide/tooling/ai-coding-assistants/)

## 无窗口截图和热重载

```powershell
./scripts/preview-ui.ps1 -Page quick -Check
./scripts/preview-ui.ps1 -Page quick -Theme dark -Size 408x552 -Scenario missing
./scripts/preview-ui.ps1 -Page storage -Theme dark -Size 420x600 -Scenario unlimited
./scripts/preview-ui.ps1 -Page history -Size 900x620 -Scenario many
./scripts/preview-ui.ps1 -Page general -Live
./scripts/preview-ui.ps1 -Platform macOS -Page general -Theme dark -Size 420x600
```

`-Page` 接受 `quick`、`history`、`sync`、`general`、`storage`、`privacy`、`about`。场景包括混合记录、空历史、1,200 条记录、缺失文件、离线设备、容量接近上限、无上限和长中文（`long`）。每次截图将 PNG 和输入数据写入 `target/ui-previews/<页面>/<主题>/<尺寸>/<场景>/`。

`tools/ui/preview.slint` 继承正式窗口并注入模拟状态。验证界面时检查中文字体、截断、窗口边缘、滚动区域和确认交互。修改后重拍对应场景。Windows Viewer 的 `--screenshot` 可无窗口渲染，本次下载的 Viewer 使用 Winit 窗口提供 MCP 交互。

`-Platform macOS` 使用与 Mac 构建相同的 Cupertino 样式，输出到 `target/ui-previews/macos/`。基于这组 `data.json` 启动的 MCP 预览会使用同一套样式。

## 自动交互

先生成历史场景，再运行自动启动和关闭 Viewer 的 MCP 验证。

```powershell
./scripts/preview-ui.ps1 -Page history -Scenario many
python scripts/slint-ui-mcp.py --viewer target/slint-tools/slint-viewer.exe --fixture target/ui-previews/history/light/900x620/many/data.json --verify-history target/ui-previews/interactions/history
```

脚本通过本机回环连接，验证主窗口六页导航、搜索和设备备注的输入、历史滚动及取消清理确认。快捷面板用 `--component PreviewQuick --verify-quick <目录>` 验证，传入由 `-Page quick` 生成的 `data.json`。交互前后的 PNG 保存在指定目录。调试其他页面时用 `preview-ui.ps1 -Page <页面> -McpPort 9315` 启动预览，再用 `slint-ui-mcp.py --port 9315 --tree` 或 `--screenshot <文件>` 检查界面。测量和对照方法见 [视觉优化记录](slint-visual-audit.md)。

## Windows 原生回归

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python scripts/measure-windows-ui.py target/release/rookieclip-daemon.exe target/ui-bench/slint.json --repetitions 100 --idle-seconds 30 --search-rows 5000
python scripts/measure-windows-ui.py target/release/rookieclip-daemon.exe target/ui-bench/smoke.json --repetitions 3 --idle-seconds 1 --exercise-slint
```

原生脚本以独立数据库启动程序，向该实例的 Win32 窗口投递消息，测试快捷面板轮换、重复启动、窗口尺寸记忆及设置保存。测试窗口会在运行时显示。热唤出以 `WM_HOTKEY` 投递到 HWND 可见为计时区间。物理热键、实际输入法、前台焦点恢复和跨屏切换分别在 Windows 桌面上验证。

复查细滚轮输入时，给独立测试库放入多屏历史。先向快捷面板的历史区域投递 `WM_MOUSEMOVE`，再逐次发送四次 `WM_MOUSEWHEEL`（每次 `-30`），在每次输入后查看列表是否移动。beta.7 要累积到第四次才移动，beta.8 预期每次都移动。复查动效时，在 Slint 测试环境调用 `QuickWindow.play-entrance()` 检查中间帧，再设置 `Theme.reduce-motion` 检查是否直接完成过渡。系统实际开关和触控板手势需要在原生桌面验证。

WSL 可编辑同一份工作区源码。需要 Windows 工具或原生测试时，从 WSL 用 `pwsh.exe -NoProfile -File "$(wslpath -w "$PWD/scripts/preview-ui.ps1")" -Page quick` 调用 Windows Viewer，或直接在 PowerShell 执行仓库命令。Windows Rust 和链接器负责正式构建。
