# Windows 资源

- `rookieclip.ico` 与 `rookieclip.png` 由 Lucide Clipboard Check 图形和 RookieClip 配色组合而成。
- `tray-*.ico` 使用透明背景。浅色和深色版本对应 Windows 任务栏外观，隐身状态使用 Lucide Eye Off 图形。
- `desktop.manifest` 启用 Windows Common Controls v6 和每显示器 DPI 支持。

在 Windows 上用 STA PowerShell 运行 `scripts/render-windows-brand.ps1` 可从仓库中的矢量源重新生成图标。构建使用随仓库提交的 ICO。
