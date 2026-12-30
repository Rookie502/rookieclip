#Requires -Version 7
[CmdletBinding()]
param(
    [ValidateSet('quick','history','sync','general','storage','privacy','about')]
    [string] $Page = 'quick',
    [ValidateSet('light','dark')]
    [string] $Theme = 'light',
    [ValidateSet('Windows','macOS')]
    [string] $Platform = 'Windows',
    [ValidatePattern('^[0-9]{3,4}x[0-9]{3,4}$')]
    [string] $Size,
    [ValidateSet('mixed','empty','many','missing','offline','near-limit','unlimited','long','image-file','identity-authorization')]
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
$macos = $Platform -eq 'macOS'
$style = if ($macos) { 'cupertino' } else { 'fluent' }
$base = @('--component', $component, '--style', $style, '--edition', '1.19')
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
function Field($Label, $Description, $Editor, $Value, $Choices = @(), $Choice = 0, $Id = 0) {
    @{
        id=$Id; section=$sections[$Page]; label=$Label; description=$Description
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
if ($Scenario -eq 'image-file') {
    $clips[0] = Clip '文件' '7059765037776988aab35bccefab98d4.png' 'PNG · 1920×1080 · 1.2 MiB' 'ThinkBook14' '刚刚'
    $clips[1] = Clip '文件' '产品设计评审与交互流程验收截图（第二次修改）.jpg' 'JPG · 1440×900 · 325 KiB' '本机' '1 分钟前'
    $clips[2] = Clip '文件' '已清理的截图.png' '文件已移动或缓存已清理' 'ThinkBook14' '2 分钟前' $true
}
if ($Scenario -eq 'empty') { $clips = @() }
if ($Scenario -eq 'many') {
    $clips += @(1..1200 | ForEach-Object { Clip '文本' "历史记录 $_ · Clipboard history" '用于检查滚动和截断的混合语言记录。' '台式机' '1 天前' })
}
if ($Scenario -eq 'long') {
    $clips[0].title = '季度设计交接与远程设备同步功能验收记录 · Desktop Clipboard Review'
    $clips[0].summary = '包含全角标点、中文设备备注和连续的英文路径 Project/Clipboard/UnbrokenSampleForNarrowWindow，检查列表截断与详情换行。'
    $clips[0].origin = '办公室台式机 · 用于视觉验收的超长设备备注'
    $clips[0].detail = "$($clips[0].title)`n`n$($clips[0].summary)`n`n" + (($clips[0].summary + "`n") * 20)
}
$data = @{'preview-dark'=($Theme -eq 'dark');'preview-macos'=$macos;clips=$clips}
if ($Page -ne 'quick') {
    $data['preview-page'] = $sections[$Page]
    $data['identity-authorization'] = ($Scenario -eq 'identity-authorization' -and $Page -eq 'sync')
    if ($Page -eq 'about') {
        $data['preview-can-check-update'] = ($Scenario -ne 'empty')
        $data['preview-has-updater'] = ($Scenario -ne 'empty')
        if ($Scenario -eq 'empty') {
            $data['preview-update-status'] = '请使用支持自动更新的安装版。'
        } elseif ($Scenario -eq 'long') {
            $data['preview-can-check-update'] = $false
            $data['preview-update-status'] = '新版已就绪。关闭 RookieClip 的窗口后，会在空闲时升级。'
        }
    }
    $data.fields = @(switch ($Page) {
        'about' { Field '自动检查间隔' '可输入 60–10080 分钟' 3 '360' }
        'general' {
            $statusIcon = if ($macos) { '菜单栏' } else { '托盘' }
            $hotkey = if ($macos) { 'Option+V' } else { 'Alt+V' }
            Field '登录时启动' "随 $Platform 登录启动 RookieClip" 0 'true' -Id 0
            Field "登录启动时仅显示$statusIcon" "从$statusIcon 打开主窗口" 0 'false' -Id 1
            Field "从$statusIcon 打开时复制最新记录" '将最新历史复制到本机剪贴板' 0 'false' -Id 2
            Field '状态栏图标单击动作' "设置单击$statusIcon 图标时的动作" 2 '快捷面板' @('快捷面板','主窗口','切换隐身模式','只复制最新一条') -Id 28
            Field '单击条目后复制并收起' '在快捷面板里单击条目，复制成功后收起面板' 0 'true' -Id 3
            Field '单击条目后自动粘贴' '粘贴到打开面板前的窗口，优先于单击复制' 0 (($Scenario -eq 'long').ToString().ToLowerInvariant()) -Id 30
            Field '粘贴后收起快捷面板' '自动粘贴后收起面板' 0 'true' -Id 26
            Field '界面缩放' '应用于快捷面板、历史和设置' 2 '90%' @('80%','90%','100%','110%','125%') 1 -Id 4
            Field '历史窗口默认置顶' '也可以用历史页右上角的按钮临时切换' 0 'true' -Id 5
            Field '快捷面板热键' "例如 $hotkey" 1 $hotkey -Id 6
            Field '可见时按快捷键收起' '开启后，面板即使没有焦点，再按快捷键也会收起' 0 'false' -Id 27
            Field '主题' '设置应用的明暗' 2 '浅色' @('浅色','深色') ([int]($Theme -eq 'dark')) -Id 7
            Field '强调色' '用于选中条目和主要操作' 2 '青绿' @('青绿','海蓝','蓝紫','莓红','赤陶','岩灰') -Id 8
        }
        'storage' {
            $limitCount = if ($Scenario -eq 'unlimited') { '' } else { '200' }
            $limitSpace = if ($Scenario -eq 'unlimited') { '' } else { '256' }
            Field '最大保留天数' '超期的未置顶记录会自动清理' 1 '30'
            Field '最大保留条数' '范围 1–50000 条' 1 $limitCount
            Field '历史空间上限（MiB）' '按内容占用清理' 1 $limitSpace
            Field '保存图片' '将复制的图片加入历史' 0 'true'
            Field '图片大小上限（MiB）' '保存和同步各按此限制，范围 1–20' 1 '20'
            Field '保存文件路径' '将文件和文件夹加入历史' 0 'true'
            Field '单个文件记录上限（MiB）' '检查直接选中的文件，文件夹仍以路径记录' 1 '2048'
            Field '同步图片' '允许向已配对设备收发图片' 0 'true'
            Field '同步文件' '允许向已配对设备收发文件和文件夹' 0 'true'
            Field '单次文件同步上限（MiB）' '双向生效，按文件与文件夹合计' 1 '2048'
        }
        'privacy' {
            Field '在历史中遮掩敏感文本' '检测常见密钥格式、带标签的密码和卡号' 0 'true'
            Field '敏感文本仅限本机' '向设备发送时跳过命中的文本' 0 'true'
            Field '忽略密码管理器' '按可识别的进程名称排除常用密码管理器' 0 'true'
            Field '忽略应用' '用逗号分隔进程文件名' 1 'example.exe'
            Field '忽略连续重复' '连续复制相同内容时跳过后续采集' 0 'true'
            Field '文本最少字符数' '0 表示允许短文本' 1 '0'
            Field '隐身模式' '暂停保存、发送以及接收写回' 0 'false'
        }
    })
    if ($Page -ne 'general') {
        $firstField = @{storage=9;privacy=19;about=29}[$Page]
        for ($index = 0; $index -lt $data.fields.Count; $index++) {
            $data.fields[$index].id = $firstField + $index
        }
    }
    $data.devices = @(
        @{name='ThinkBook14';address='100.64.0.15';status='已配对 · 在线';online=$true;paired=$true},
        @{name='A6000';address='100.64.0.21';status='已配对 · 离线';online=$false;paired=$true}
    )
    if ($Scenario -eq 'offline') {
        $data.devices[0].status = '已配对 · 离线'
        $data.devices[0].online = $false
    }
    if ($Scenario -eq 'long') {
        $data.devices[0].name = '会议室采集与归档工作站 ThinkBook14 南区备用设备'
        $data['preview-path'] = 'C:/Users/设计研发部门/AppData/Local/RookieClip/用于测试长目录换行且没有空格的备份文件夹/ClipboardHistory'
    }
    if ($Scenario -eq 'unlimited') {
        $data.capacity = '236 MiB · 无上限'
        $data.usage = 0
        $data.limited = $false
        $data.count = '168 条 · 无上限'
        $data['count-usage'] = 0
    }
    if ($Scenario -eq 'empty') {
        if ($Page -eq 'sync') { $data.devices = @() }
        $data.capacity = '0 MiB / 512 MiB'
        $data.usage = 0
        $data.count = '0 / 200 条'
        $data['count-usage'] = 0
    }
}
$previewRoot = if ($macos) { 'target/ui-previews/macos' } else { 'target/ui-previews' }
$directory = New-Item -ItemType Directory -Force (Join-Path $repo "$previewRoot/$Page/$Theme/$Size/$Scenario")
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
