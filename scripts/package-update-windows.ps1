#Requires -Version 7.0
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string] $PortableArchive,
    [Parameter(Mandatory)]
    [string] $OutputDirectory,
    [string] $Vpk = 'vpk',
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9._-]*$')]
    [string] $Channel = 'win-preview',
    [string] $RepositoryUrl,
    [switch] $FetchPrevious
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$archive = Get-Item -LiteralPath $PortableArchive
if ($archive.Name -notmatch '^rookieclip-v(?<version>[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?)-windows-x64\.zip$') {
    throw 'Expected a RookieClip Windows x64 portable release archive.'
}
$version = $Matches.version
$expected = (Get-Content -LiteralPath ($archive.FullName + '.sha256') -Raw).Trim().Split(' ')[0]
if ((Get-FileHash -LiteralPath $archive.FullName).Hash -ne $expected) {
    throw 'Portable archive checksum mismatch.'
}
$output = (New-Item -ItemType Directory -Path $OutputDirectory -Force).FullName
if ($FetchPrevious) {
    if (-not $RepositoryUrl) {
        $metadata = cargo metadata --manifest-path (Join-Path $repo 'Cargo.toml') --format-version 1 --no-deps --locked
        if ($LASTEXITCODE -ne 0) { throw 'Could not read the update repository from Cargo.' }
        $RepositoryUrl = (($metadata | ConvertFrom-Json).packages | Where-Object name -eq 'rookieclip-daemon').repository
        if (-not $RepositoryUrl) { throw 'Set the Cargo package repository or pass -RepositoryUrl.' }
    }
    & $Vpk --skip-updates download github --repoUrl $RepositoryUrl --pre --channel $Channel -o $output
    if ($LASTEXITCODE -ne 0) { throw 'Could not load the previous update release.' }
}

$stage = (New-Item -ItemType Directory -Path (Join-Path $output ('.update-' + [guid]::NewGuid().ToString('N')))).FullName
try {
    Expand-Archive -LiteralPath $archive.FullName -DestinationPath $stage
    $notes = Join-Path $stage 'RELEASE-NOTES.md'
    $notesArg = if (Test-Path -LiteralPath $notes -PathType Leaf) { @('--releaseNotes', $notes) } else { @() }
    & $Vpk --skip-updates pack -u RookieClip.Program -v $version -p $stage -e RookieClip.exe -o $output --runtime win-x64 --channel $Channel --packTitle RookieClip --noPortable --icon (Join-Path $repo 'crates/daemon/resources/rookieclip.ico') @notesArg
    if ($LASTEXITCODE -ne 0) { throw 'Velopack packaging failed.' }
} finally {
    foreach ($file in 'rookieclip-daemon.exe', 'RookieClip.exe', 'LICENSE', 'README.md', 'RELEASE-NOTES.md', 'THIRD-PARTY-NOTICES.txt') {
        $path = Join-Path $stage $file
        if (Test-Path -LiteralPath $path -PathType Leaf) { Remove-Item -LiteralPath $path }
    }
    [IO.Directory]::Delete($stage)
}
