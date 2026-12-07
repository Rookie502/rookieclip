# Windows 资源

- `rookieclip.ico` 与 `rookieclip.png` 由 Lucide Clipboard Check 图形和 RookieClip 配色组合而成。
- `settings-ink.ico` 和 `settings-snow.ico` 使用 Lucide Settings 图形。矢量源固定为 Lucide Static 0.468.0，许可位于 `vendor/lucide/LICENSE`。
- `desktop.manifest` 启用 Windows Common Controls v6 和每显示器 DPI 支持。
- 界面中性色取自 Microsoft [Fluent UI v9 灰色色板](https://github.com/microsoft/fluentui/blob/master/packages/tokens/src/global/colors.ts)，许可位于 `vendor/fluent/LICENSE`。

在 Windows 上用 STA PowerShell 运行 `scripts/render-windows-brand.ps1` 可从仓库中的矢量源重新生成图标。构建使用随仓库提交的 ICO。
