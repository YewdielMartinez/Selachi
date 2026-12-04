<#
.SYNOPSIS
    Screenshots of the smart tint in the real app: runs bench/tint-demo.ps1 inside Selachi in a
    throwaway data folder (dark and light) and saves PNGs.

.DESCRIPTION
    The terminal opens a profile whose program is `pwsh -File bench/tint-demo.ps1`; nothing is typed or
    clicked. Needs `target/release/selachi.exe` (or pass -Exe). Output: <OutDir>/tint-dark.png,
    tint-light.png and tint-off.png (setting turned off, for comparison).

.EXAMPLE
    pwsh -File bench/tint-shots.ps1 -OutDir $env:TEMP
#>
param(
    [string]$Exe = 'target/release/selachi.exe',
    [string]$OutDir = (Join-Path $env:TEMP 'selachi-tint'),
    [int]$WaitSeconds = 7
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$demo = Join-Path $PSScriptRoot 'tint-demo.ps1'
New-Item -ItemType Directory -Force $OutDir | Out-Null

function Invoke-Shot([string]$name, [string]$mode, [bool]$tint) {
    $data = Join-Path $OutDir "data-$name"
    Remove-Item -Recurse -Force $data -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force $data | Out-Null
    Set-Content -LiteralPath (Join-Path $data 'onboarding.done') -Value 'selachi onboarding v1 done (shot seed)'
    $prog = (Get-Command pwsh.exe).Source -replace '\\', '\\'
    $script = $demo -replace '\\', '\\'
    $tintText = $tint.ToString().ToLowerInvariant()
    $toml = @"
[appearance]
mode = "$mode"

[terminal]
default_profile = "demo"
smart_tint = $tintText

[[profiles]]
name = "demo"
program = "$prog"
args = ["-NoLogo", "-NoProfile", "-NoExit", "-File", "$script"]
"@
    Set-Content -LiteralPath (Join-Path $data 'config.toml') -Value $toml -Encoding utf8
    $env:SELACHI_DATA_DIR = $data
    & (Join-Path $PSScriptRoot 'shot.ps1') -Exe (Join-Path $root $Exe) -Out (Join-Path $OutDir "tint-$name.png") -WaitSeconds $WaitSeconds
}

Invoke-Shot 'dark' 'dark' $true
Invoke-Shot 'light' 'light' $true
Invoke-Shot 'off' 'dark' $false
