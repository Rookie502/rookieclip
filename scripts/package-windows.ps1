#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $Executable,
    [Parameter(Mandatory)]
    [string] $OutputDirectory,
    [ValidateSet('x86_64-pc-windows-msvc')]
    [string] $Target = 'x86_64-pc-windows-msvc'
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$inputFile = (Resolve-Path -LiteralPath $Executable).Path
$launcher = (Resolve-Path -LiteralPath (Join-Path (Split-Path -Parent $inputFile) 'RookieClip.exe')).Path
$output = (New-Item -ItemType Directory -Path $OutputDirectory -Force).FullName
$metadata = cargo metadata --manifest-path (Join-Path $repo 'Cargo.toml') --format-version 1 --filter-platform $Target --locked
if ($LASTEXITCODE -ne 0) { throw 'Could not read the locked package version.' }
$packages = ($metadata | ConvertFrom-Json).packages
$version = ($packages | Where-Object name -eq 'rookieclip-daemon').version
if ($version -notmatch '^[0-9]+[.][0-9]+[.][0-9]+(?:-[0-9A-Za-z.-]+)?$') { throw 'Unexpected package version.' }

$name = "rookieclip-v$version-windows-x64.zip"
$archive = Join-Path $output $name
$stage = Join-Path $output ('.portable-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $stage | Out-Null
try {
    Copy-Item -LiteralPath $inputFile -Destination (Join-Path $stage 'rookieclip-daemon.exe')
    Copy-Item -LiteralPath $launcher -Destination (Join-Path $stage 'RookieClip.exe')
    Copy-Item -LiteralPath (Join-Path $repo 'LICENSE'), (Join-Path $repo 'README.md') -Destination $stage
    $notes = Join-Path $repo "docs/releases/v$version.md"
    if (Test-Path -LiteralPath $notes -PathType Leaf) {
        Copy-Item -LiteralPath $notes -Destination (Join-Path $stage 'RELEASE-NOTES.md')
    }
    $notices = & {
        'Lucide Static 0.468.0 — clipboard-check icon'
        Get-Content -LiteralPath (Join-Path $repo 'crates/daemon/resources/vendor/lucide/LICENSE') -Raw
        foreach ($package in ($packages | Where-Object source | Sort-Object name, version)) {
            "$($package.name) $($package.version) — $($package.license)"
            $directory = Split-Path -Parent $package.manifest_path
            $documents = @(Get-ChildItem -LiteralPath $directory -File |
                Where-Object Name -Match '^(LICENSES?|LICENCE|COPYING|NOTICE)(?:[-_.].*)?$')
            $licenseDirectory = Join-Path $directory 'LICENSES'
            if (Test-Path -LiteralPath $licenseDirectory -PathType Container) {
                $documents += Get-ChildItem -LiteralPath $licenseDirectory -File
            }
            if ($package.license_file) {
                $declared = [IO.Path]::GetFullPath($package.license_file, $directory)
                if ($declared.StartsWith($directory + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) {
                    $documents += Get-Item -LiteralPath $declared
                }
            }
            foreach ($document in ($documents | Sort-Object FullName -Unique)) {
                "-- $($document.Name) --"
                Get-Content -LiteralPath $document.FullName -Raw
            }
            ''
        }
    }
    Set-Content -LiteralPath (Join-Path $stage 'THIRD-PARTY-NOTICES.txt') -Value $notices -Encoding utf8
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $archive -Force
    $hash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$archive.sha256" -Value "$hash  $name" -Encoding ascii
    Write-Output $archive
} finally {
    foreach ($file in 'rookieclip-daemon.exe', 'RookieClip.exe', 'LICENSE', 'README.md', 'RELEASE-NOTES.md', 'THIRD-PARTY-NOTICES.txt') {
        $path = Join-Path $stage $file
        if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path }
    }
    [IO.Directory]::Delete($stage)
}
