# Windows 安装和更新

Windows 安装包由 Velopack 生成。软件文件放在 `%LOCALAPPDATA%\RookieClip.Program`，历史、设置、配对和缓存继续使用原来的 `%LOCALAPPDATA%\RookieClip`。从便携版迁移时，先退出便携版，再用同一 Windows 用户运行安装器。首次启动安装版时，已启用的登录启动会指向新安装位置。

安装版在启动后检查 GitHub Releases 的 `win-preview` 频道，之后每六小时检查一次。可以用本地缓存和差分包时优先下载增量，缺少可用差分或应用差分失败时下载完整包。下载完成后，从托盘选择「退出」便会安装更新，下次打开时使用新版。便携 ZIP 继续支持独立运行和手动替换。

## 构建发行物

先按 README 构建和校验便携 ZIP，再使用 Velopack CLI 1.2.161 打包。已有 `win-preview` 发行版时，加 `-FetchPrevious` 从公开发布页取回上一份完整包作为增量基线。

```powershell
dotnet tool install --global vpk --version 1.2.161
./scripts/package-update-windows.ps1 -PortableArchive <便携ZIP> -OutputDirectory target/updates
```

首版安装频道生成安装器和完整包。后续版本还会生成增量包。发布到同一个 GitHub Release 时保留对应的 `releases.win-preview.json`，以及它引用的完整包和增量包。打包脚本只生成本地产物。

如需指定发行频道，打包时传入 `-Channel`。上一版增量基线默认从 Cargo 包声明的仓库下载，`-FetchPrevious` 可搭配 `-RepositoryUrl` 指定其他基线仓库。
