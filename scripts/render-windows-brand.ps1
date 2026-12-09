#Requires -Version 5.1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName WindowsBase, PresentationCore
$resources = Join-Path (Split-Path -Parent $PSScriptRoot) 'crates/daemon/resources'
$vendor = Join-Path $resources 'vendor/lucide'

function Brush([string] $hex) {
    [Windows.Media.SolidColorBrush]::new([Windows.Media.ColorConverter]::ConvertFromString($hex))
}

function Draw-Lucide($drawing, [xml] $source, [string] $foreground, [string] $check, [double] $stroke) {
    $paths = @($source.DocumentElement.ChildNodes | Where-Object NodeType -eq 'Element')
    foreach ($part in $paths) {
        $color = if ($check -and $part -eq $paths[-1]) { $check } else { $foreground }
        $pen = [Windows.Media.Pen]::new((Brush $color), $stroke)
        $pen.StartLineCap = [Windows.Media.PenLineCap]::Round
        $pen.EndLineCap = [Windows.Media.PenLineCap]::Round
        $pen.LineJoin = [Windows.Media.PenLineJoin]::Round
        switch ($part.LocalName) {
            'path' { $drawing.DrawGeometry($null, $pen, [Windows.Media.Geometry]::Parse($part.GetAttribute('d'))) }
            'rect' {
                $shape = [Windows.Rect]::new([double]$part.x, [double]$part.y, [double]$part.width, [double]$part.height)
                $drawing.DrawRoundedRectangle($null, $pen, $shape, [double]$part.rx, [double]$part.ry)
            }
            'circle' {
                $center = [Windows.Point]::new([double]$part.cx, [double]$part.cy)
                $drawing.DrawEllipse($null, $pen, $center, [double]$part.r, [double]$part.r)
            }
            default { throw "Unsupported icon element: $($part.LocalName)" }
        }
    }
}

function New-Frame([int] $size, [xml] $source, [string] $color, [bool] $brand, [bool] $private) {
    $visual = [Windows.Media.DrawingVisual]::new()
    $context = $visual.RenderOpen()
    try {
        if ($brand) {
            $context.PushTransform([Windows.Media.ScaleTransform]::new(($size / 48), ($size / 48)))
            $gradient = [Windows.Media.LinearGradientBrush]::new(
                [Windows.Media.ColorConverter]::ConvertFromString($(if ($private) { '#292637' } else { '#142F3E' })),
                [Windows.Media.ColorConverter]::ConvertFromString($(if ($private) { '#55486A' } else { '#17665D' })), 45
            )
            $context.DrawRoundedRectangle($gradient, $null, [Windows.Rect]::new(1,1,46,46), 12, 12)
            $context.PushTransform([Windows.Media.TranslateTransform]::new(9.6, 9.4))
            $context.PushTransform([Windows.Media.ScaleTransform]::new(1.2, 1.2))
            Draw-Lucide $context $source '#FAFCFC' '#83F2BC' 2.1
            $context.Pop()
            $context.Pop()
            if ($private) {
                $from = [Windows.Point]::new(8, 39)
                $to = [Windows.Point]::new(40, 9)
                $context.DrawLine([Windows.Media.Pen]::new((Brush '#292637'), 8), $from, $to)
                $context.DrawLine([Windows.Media.Pen]::new((Brush '#FFCEA1'), 4), $from, $to)
            }
        } else {
            $context.PushTransform([Windows.Media.ScaleTransform]::new(($size / 24), ($size / 24)))
            Draw-Lucide $context $source $color '' 2
        }
        $context.Pop()
    } finally {
        $context.Close()
    }
    $bitmap = [Windows.Media.Imaging.RenderTargetBitmap]::new($size,$size,96,96,[Windows.Media.PixelFormats]::Pbgra32)
    $bitmap.Render($visual)
    $encoder = [Windows.Media.Imaging.PngBitmapEncoder]::new()
    $encoder.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bitmap))
    $stream = [IO.MemoryStream]::new()
    try { $encoder.Save($stream); return ,$stream.ToArray() } finally { $stream.Dispose() }
}

function Write-Icon($name, [xml] $source, [string] $color, [bool] $brand, [bool] $private) {
    $sizes = if ($brand) { @(16,20,24,32,40,48,64,256) } else { @(16,20,24,32,40,48) }
    $frames = [Collections.Generic.List[byte[]]]::new()
    foreach ($size in $sizes) { $frames.Add((New-Frame $size $source $color $brand $private)) }
    $stream = [IO.File]::Create((Join-Path $resources "$name.ico"))
    $writer = [IO.BinaryWriter]::new($stream)
    try {
        $writer.Write([uint16]0)
        $writer.Write([uint16]1)
        $writer.Write([uint16]$sizes.Count)
        $offset = 6 + 16 * $sizes.Count
        for ($i = 0; $i -lt $sizes.Count; $i++) {
            $size = [byte]($sizes[$i] % 256)
            $writer.Write($size)
            $writer.Write($size)
            $writer.Write([byte]0)
            $writer.Write([byte]0)
            $writer.Write([uint16]1)
            $writer.Write([uint16]32)
            $writer.Write([uint32]$frames[$i].Length)
            $writer.Write([uint32]$offset)
            $offset += $frames[$i].Length
        }
        foreach ($frame in $frames) { $writer.Write([byte[]]$frame) }
    } finally {
        $writer.Dispose()
    }
    if ($brand -and !$private) { [IO.File]::WriteAllBytes((Join-Path $resources 'rookieclip.png'), $frames[$frames.Count - 1]) }
}

[xml]$clipboard = Get-Content -Raw -LiteralPath (Join-Path $vendor 'clipboard-check.svg')
Write-Icon 'rookieclip' $clipboard '' $true $false
Write-Icon 'rookieclip-private' $clipboard '' $true $true
