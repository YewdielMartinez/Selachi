<#
.SYNOPSIS
  Uploads a Selachi release to Cloudflare R2 (wrangler, no AWS tooling).

.DESCRIPTION
  1. Collects the release assets: either -Dir (a folder that already holds them, e.g. what CI
     downloads from the GitHub release) or the local build outputs (installer/dist, target/release,
     grammars/dist), and writes SHA256SUMS.txt over all of them.
  2. Uploads each file to  <bucket>/releases/v<version>/<file>  (immutable, long cache). A version
     that is already in the bucket is refused unless -Force.
  3. With -Latest, writes  <bucket>/latest.json  (no cache) in the same shape as GitHub's
     "latest release" JSON (tag_name, body, html_url, published_at, assets[].browser_download_url),
     so crates/updater can read it by pointing updater::Config.release_url / asset_url_prefix at
     R2_PUBLIC_URL. Without -Latest nobody is offered the new version yet.

  Credentials come from the environment, never from arguments or files in the repo:
    CLOUDFLARE_API_TOKEN   Cloudflare API token with "Workers R2 Storage: Edit" on the account
    CLOUDFLARE_ACCOUNT_ID  the account id
    R2_BUCKET              bucket name (default: selachi-releases)
    R2_PUBLIC_URL          public base URL of the bucket (custom domain or https://pub-xxx.r2.dev);
                           needed for -Latest

.PARAMETER Version
  x.y.z (a leading v is ignored). Default: crates/app/Cargo.toml.

.PARAMETER Dir
  Folder with the assets to upload as they are. Default: the local build outputs.

.PARAMETER Notes
  Markdown file with the release notes (body of latest.json). Default: empty.

.EXAMPLE
  $env:CLOUDFLARE_API_TOKEN = '...'; $env:CLOUDFLARE_ACCOUNT_ID = '...'
  ./packaging/release-r2.ps1 -DryRun
  ./packaging/release-r2.ps1 -Latest -Notes CHANGELOG-v0.1.0.md
#>
[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$Dir = '',
    [string]$Notes = '',
    [switch]$Latest,
    [switch]$Force,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$bucket = if ($env:R2_BUCKET) { $env:R2_BUCKET } else { 'selachi-releases' }
$publicUrl = "$env:R2_PUBLIC_URL".TrimEnd('/')
$wrangler = @('--yes', 'wrangler@4')

function Step([string]$m) { Write-Host "==> $m" -ForegroundColor Cyan }

# --- version ------------------------------------------------------------------------------
if (-not $Version) {
    $m = Select-String -Path (Join-Path $repo 'crates\app\Cargo.toml') -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $m) { throw 'could not read the selachi version from crates/app/Cargo.toml' }
    $Version = $m.Matches[0].Groups[1].Value
}
$Version = $Version.TrimStart('v')
if ($Version -notmatch '^\d+\.\d+\.\d+') { throw "version '$Version' is not x.y.z[-suffix]" }
$tag = "v$Version"
$prefix = "releases/$tag"

if (-not $DryRun) {
    if (-not $env:CLOUDFLARE_API_TOKEN) { throw 'CLOUDFLARE_API_TOKEN is not set' }
    if (-not $env:CLOUDFLARE_ACCOUNT_ID) { throw 'CLOUDFLARE_ACCOUNT_ID is not set' }
}
if ($Latest -and -not $publicUrl) { throw '-Latest needs R2_PUBLIC_URL (the public base URL of the bucket)' }

# --- assets -------------------------------------------------------------------------------
Step "collecting the assets of $tag"
if ($Dir) {
    $files = @(Get-ChildItem -LiteralPath $Dir -File | Where-Object Name -ne 'SHA256SUMS.txt')
} else {
    $setup = Join-Path $repo "packaging\installer\dist\Selachi-Setup-$Version.exe"
    if (-not (Test-Path $setup)) { throw "$setup is missing; run packaging/installer/build.ps1 first" }
    $files = @(Get-Item $setup)
    foreach ($exe in 'selachi.exe', 'selachi-agent.exe') {
        $p = Join-Path $repo "target\release\$exe"
        if (Test-Path $p) { $files += Get-Item $p }
    }
    $g = Join-Path $repo 'packaging\grammars\dist'
    if (Test-Path $g) { $files += @(Get-ChildItem -Path "$g\*" -File -Include *.zip, grammars.toml) }
}
if (-not ($files | Where-Object Name -eq "Selachi-Setup-$Version.exe")) {
    throw "Selachi-Setup-$Version.exe is not among the assets"
}

$stage = Join-Path ([System.IO.Path]::GetTempPath()) "selachi-r2-$tag"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
foreach ($f in $files) { Copy-Item -LiteralPath $f.FullName $stage }
Get-ChildItem $stage -File |
    ForEach-Object { '{0}  {1}' -f (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant(), $_.Name } |
    Set-Content -Encoding ascii (Join-Path $stage 'SHA256SUMS.txt')
$assets = @(Get-ChildItem $stage -File | Sort-Object Name)
$assets | Format-Table Name, Length | Out-Host

function ContentType([string]$name) {
    switch -Regex ($name) {
        '\.exe$' { 'application/vnd.microsoft.portable-executable' }
        '\.zip$' { 'application/zip' }
        '\.json$' { 'application/json' }
        '\.(txt|toml)$' { 'text/plain; charset=utf-8' }
        default { 'application/octet-stream' }
    }
}

function Put([string]$key, [string]$file, [string]$cache) {
    $wargs = @('r2', 'object', 'put', "$bucket/$key", '--file', $file, '--remote',
        '--content-type', (ContentType $key), '--cache-control', $cache)
    if ($DryRun) { Write-Host "  (dry run) npx wrangler $($wargs -join ' ')"; return }
    & npx @wrangler @wargs
    if ($LASTEXITCODE -ne 0) { throw "upload of $key failed" }
}

# --- refuse to overwrite a published version -------------------------------------------------
if (-not $DryRun -and -not $Force) {
    $probe = Join-Path $stage '.probe'
    & npx @wrangler r2 object get "$bucket/$prefix/SHA256SUMS.txt" --file $probe --remote *> $null
    if ($LASTEXITCODE -eq 0) {
        throw "$tag is already in the bucket $bucket; use -Force to overwrite it"
    }
}

# --- upload -------------------------------------------------------------------------------
Step "uploading to r2://$bucket/$prefix/"
# Everything but the sums first: a reader that sees SHA256SUMS.txt finds every file it lists.
foreach ($a in $assets | Where-Object Name -ne 'SHA256SUMS.txt') {
    Put "$prefix/$($a.Name)" $a.FullName 'public, max-age=31536000, immutable'
}
Put "$prefix/SHA256SUMS.txt" (Join-Path $stage 'SHA256SUMS.txt') 'public, max-age=31536000, immutable'

# --- latest.json --------------------------------------------------------------------------
if ($Latest) {
    Step 'writing latest.json'
    $body = if ($Notes) { Get-Content -Raw -LiteralPath $Notes } else { '' }
    $latest = [ordered]@{
        tag_name     = $tag
        name         = "Selachi $tag"
        body         = $body
        html_url     = "https://github.com/YewdielMartinez/Selachi/releases/tag/$tag"
        published_at = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
        draft        = $false
        prerelease   = $Version.Contains('-')
        assets       = @($assets | ForEach-Object {
                [ordered]@{
                    name                 = $_.Name
                    size                 = $_.Length
                    browser_download_url = "$publicUrl/$prefix/$($_.Name)"
                }
            })
    }
    $json = Join-Path $stage 'latest.json'
    [System.IO.File]::WriteAllText($json, ($latest | ConvertTo-Json -Depth 5), (New-Object System.Text.UTF8Encoding $false))
    Put 'latest.json' $json 'no-cache'
}

Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
Step "done: $tag$(if ($Latest) { ' (latest.json updated)' } else { ' (latest.json untouched)' })"
if ($publicUrl) { Write-Host "  $publicUrl/$prefix/Selachi-Setup-$Version.exe" }
