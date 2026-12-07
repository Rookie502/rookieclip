#Requires -Version 7
[CmdletBinding()]
param(
    [ValidateSet('quick','history','sync','general','storage','privacy','about')]
    [string] $Page = 'quick',
    [ValidateSet('light','dark')]
    [string] $Theme = 'light',
    [ValidatePattern('^[0-9]{3,4}x[0-9]{3,4}$')]
    [string] $Size,
    [ValidateSet('mixed','empty','many','missing','offline','near-limit','unlimited')]
    [string] $Scenario = 'mixed',
    [string] $Viewer,
    [switch] $Live,
    [ValidateRange(0,65535)]
    [int] $McpPort = 0,
    [switch] $Check
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (!$Viewer) {
    $installed = Join-Path $repo 'target/slint-tools/slint-viewer.exe'
    $Viewer = if (Test-Path -LiteralPath $installed) { $installed } else { 'slint-viewer' }
}
if (!$Size) { $Size = if ($Page -eq 'quick') { '408x552' } else { '900x620' } }
$sections = @{history=0;sync=1;general=2;storage=3;privacy=4;about=5}
$component = if ($Page -eq 'quick') { 'PreviewQuick' } else { 'PreviewManager' }
$source = Join-Path $repo 'tools/ui/preview.slint'
$base = @('--component', $component, '--style', 'fluent', '--edition', '1.19')
if ($Check) {
    & $Viewer @base --check $source
    if ($LASTEXITCODE) { throw 'Slint Viewer reported a compiler error.' }
    return
}

function Clip($Kind, $Title, $Summary, $Origin, $Time, [bool] $Unavailable = $false) {
    @{
        kind=$Kind;title=$Title;summary=$Summary;origin=$Origin;time=$Time
        detail="$Title`n`n$Summary";pinned=$false;favorite=$false;unavailable=$Unavailable
    }
}
function Field($Label, $Description, $Editor, $Value, $Choices = @(), $Choice = 0) {
    @{
        id=0; section=$sections[$Page]; label=$Label; description=$Description
        editor=$Editor; value=$Value; choices=$Choices; choice=$Choice
    }
}
$clips = @(
    (Clip '文本' '设计评审 · Design Review' '明天确认同步状态、快捷面板与窗口定位，长中文预览需保留可读的来源和时间。' '台式机' '刚刚'),
    (Clip '图片' '屏幕截图' '2560 × 1440 · 1.8 MiB' 'ThinkBook14' '2 分钟前'),
    (Clip '文件' 'workshop-assets.zip' '文件已移动或缓存已清理' 'A6000' '6 分钟前' ($Scenario -eq 'missing')),
    (Clip 'HTML' '项目日程与任务清单' 'HTML · 保留原始格式' 'Microsoft Edge' '8 分钟前'),
    (Clip '链接' '开发文档 · Slint Docs' 'https://docs.slint.dev/' 'Firefox' '12 分钟前')
)
if ($Scenario -ne 'missing') { $clips[2].summary = '4.9 MiB · 1 个文件' }
if ($Scenario -eq 'empty') { $clips = @() }
if ($Scenario -eq 'many') {
    $clips += @(1..1200 | ForEach-Object { Clip '文本' "历史记录 $_ · Clipboard history" '用于检查滚动和截断的混合语言记录。' '台式机' '1 天前' })
}
$data = @{'preview-dark'=($Theme -eq 'dark');clips=$clips}
if ($Page -ne 'quick') {
    $data['preview-page'] = $sections[$Page]
    $data.fields = @(switch ($Page) {
        'general' {
            Field '登录时启动' '随 Windows 登录启动 RookieClip' 0 'true'
            Field '登录启动时仅显示托盘' '从托盘打开主窗口' 0 'false'
            Field '从托盘打开时复制最新记录' '将最新历史复制到本机剪贴板' 0 'false'
            Field '单击条目后复制并收起' '复制成功后收起快捷面板' 0 'true'
            Field '快捷面板热键' '使用 Alt、Ctrl、Shift 或 Win 与按键组合' 1 'Alt+V'
            Field '界面缩放' '应用于快捷面板、历史和设置' 2 '90%' @('80%','90%','100%','110%','125%') 1
            Field '主题' '设置应用的明暗' 2 '浅色' @('浅色','深色') ([int]($Theme -eq 'dark'))
        }
        'storage' {
            $limitCount = if ($Scenario -eq 'unlimited') { '' } else { '200' }
            $limitSpace = if ($Scenario -eq 'unlimited') { '' } else { '256' }
            Field '最大保留天数' '超期的未置顶记录会自动清理' 1 '30'
            Field '最大保留条数' '范围 1–50000 条' 1 $limitCount
            Field '历史空间上限（MiB）' '按内容占用清理' 1 $limitSpace
            Field '保存图片' '将复制的图片加入历史' 0 'true'
            Field '保存文件路径' '将文件和文件夹加入历史' 0 'true'
        }
        'privacy' {
            Field '隐身模式' '暂停保存、发送以及接收写回' 0 'false'
            Field '在历史中遮掩敏感文本' '检测常见密钥格式、带标签的密码和卡号' 0 'true'
            Field '敏感文本仅限本机' '向设备发送时跳过命中的文本' 0 'true'
            Field '忽略应用' '用逗号分隔进程文件名' 1 'example.exe'
            Field '忽略连续重复' '连续复制相同内容时跳过后续采集' 0 'true'
        }
    })
    $data.devices = @(
        @{name='ThinkBook14';address='100.64.0.15';status='已配对 · 在线';online=$true;paired=$true},
        @{name='A6000';address='100.64.0.21';status='已配对 · 离线';online=$false;paired=$true}
    )
    if ($Scenario -eq 'offline') {
        $data.devices[0].status = '已配对 · 离线'
        $data.devices[0].online = $false
    }
    if ($Scenario -eq 'unlimited') {
        $data.capacity = '236 MiB · 无上限'
        $data.usage = 0
        $data.limited = $false
        $data.count = '168 条 · 无上限'
        $data['count-usage'] = 0
    }
    if ($Scenario -eq 'empty') {
        $data.capacity = '0 MiB / 512 MiB'
        $data.usage = 0
        $data.count = '0 / 200 条'
        $data['count-usage'] = 0
    }
}
$directory = New-Item -ItemType Directory -Force (Join-Path $repo "target/ui-previews/$Page/$Theme/$Size/$Scenario")
$fixture = Join-Path $directory.FullName 'data.json'
$data | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $fixture -Encoding utf8NoBOM
if ($McpPort) {
    $previousPort = $env:SLINT_MCP_PORT
    $previousBackend = $env:SLINT_BACKEND
    try {
        $env:SLINT_MCP_PORT = [string]$McpPort
        $env:SLINT_BACKEND = 'winit-software'
        & $Viewer @base --auto-reload --load-data $fixture $source
    } finally {
        $env:SLINT_MCP_PORT = $previousPort
        $env:SLINT_BACKEND = $previousBackend
    }
} elseif ($Live) {
    & $Viewer @base --auto-reload --load-data $fixture $source
} else {
    $image = Join-Path $directory.FullName 'preview.png'
    & $Viewer @base --size $Size --load-data $fixture --screenshot $image $source
    if (!$LASTEXITCODE) { Write-Output $image }
}
if ($LASTEXITCODE) { throw 'Slint Viewer did not complete successfully.' }
