# Windows 安装和更新

Windows 安装包由 Velopack 生成。软件文件放在 `%LOCALAPPDATA%\RookieClip.Program`，历史、设置、配对和缓存继续使用原来的 `%LOCALAPPDATA%\RookieClip`。从便携版迁移时，先退出便携版，再用同一 Windows 用户运行安装器。首次启动安装版时，已启用的登录启动会指向新安装位置。

安装版在启动后检查 GitHub Releases 的 `win-preview` 频道，之后每六小时检查一次。可以用本地缓存和差分包时优先下载增量，缺少可用差分或应用差分失败时下载完整包。更新准备好后，RookieClip 会等窗口关闭、剪贴板安静三秒、正在执行的粘贴和同步任务结束，再通过 Velopack 静默安装并回到托盘。用户从托盘选择「退出」时，已准备好的更新会在退出后安装，下次启动再打开程序。便携 ZIP 支持独立运行和手动替换。

自动切换期间，按下 RookieClip 快捷键会短暂显示切换提示。新版完成历史库检查、启动剪贴板监听并与母程序完成握手后，如果前台仍是原窗口，就打开一次快捷面板。自动粘贴继续由用户选择条目触发。新版启动失败或超时会恢复上一版，保留本机历史库，并跳过失败的版本。自动切换要求新旧版能打开相同版本的历史库。

## 常驻母程序

1. 安装版首次启动时将 `RookieClipHost.exe` 建在 Velopack 安装根目录之外。它在当前用户的登录会话持有托盘、全局热键和切换提示。开启开机自启动后，登录入口会指向这个固定程序。Velopack 切换桌面版本时会结束安装根目录内的进程。
2. Slint 界面、历史、剪贴板采集和同步仍由 Velopack 的 `current` 下的子程序运行。母程序把托盘与热键动作转发给当前子程序。切换时暂存一次面板请求，并在交接时核对前台窗口。
3. 子程序判断空闲并准备更新包，母程序执行 Velopack 安装、等待新版就绪，并在启动失败时恢复上一版。托盘「退出」会结束母子两进程。剪贴板监听随子程序重启，连续复制的完整不中断采集依赖后续将监听与缓冲移进母程序。

## 构建发行物

先按 README 构建和校验便携 ZIP，再使用 Velopack CLI 1.2.161 打包。已有 `win-preview` 发行版时，加 `-FetchPrevious` 从公开发布页取回上一份完整包作为增量基线。

```powershell
dotnet tool install --global vpk --version 1.2.161
./scripts/package-update-windows.ps1 -PortableArchive <便携ZIP> -OutputDirectory target/updates
```

首版安装频道生成安装器和完整包。后续版本还会生成增量包。发布到同一个 GitHub Release 时保留对应的 `releases.win-preview.json`，以及它引用的完整包和增量包。打包脚本只生成本地产物。

如需指定发行频道，打包时传入 `-Channel`。上一版增量基线默认从 Cargo 包声明的仓库下载，`-FetchPrevious` 可搭配 `-RepositoryUrl` 指定其他基线仓库。
