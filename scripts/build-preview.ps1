$ErrorActionPreference = 'Stop'

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$previewConfig = Join-Path $repo 'src\tauri.preview.conf.json'
$previousTauriConfig = $env:TAURI_CONFIG
$previousTargetDir = $env:CARGO_TARGET_DIR
$previousBuildTarget = $env:CARGO_BUILD_TARGET

function Invoke-BuildStep {
    param([string]$Program, [string[]]$Arguments)

    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Program $($Arguments -join ' ') exited with code $LASTEXITCODE."
    }
}

Push-Location $repo
try {
    $buildHost = rustc -vV | Select-String -SimpleMatch 'host: x86_64-pc-windows-msvc'
    if ($LASTEXITCODE -ne 0 -or -not $buildHost) {
        throw 'The preview installer requires the Windows x64 MSVC Rust toolchain.'
    }

    $listRun = Get-Item -LiteralPath 'src\static\listrun\listrun.exe' -ErrorAction SilentlyContinue
    $listRunLicense = Get-Item -LiteralPath 'src\static\listrun\LICENSE.txt' -ErrorAction SilentlyContinue
    if (-not $listRun -or $listRun.Length -lt 64 -or -not $listRunLicense.Length) {
        throw 'Stage ListRun first with npx tsx scripts/prepare-listrun.ts <listrun.exe> <LICENSE>.'
    }
    $listRunBytes = [IO.File]::ReadAllBytes($listRun.FullName)
    $peOffset = [BitConverter]::ToUInt32($listRunBytes, 60)
    if ($peOffset -gt $listRunBytes.Length - 6 -or
        [BitConverter]::ToUInt32($listRunBytes, $peOffset) -ne 0x4550 -or
        [BitConverter]::ToUInt16($listRunBytes, ($peOffset + 4)) -ne 0x8664) {
        throw 'Stage a Windows x64 build of ListRun for this preview.'
    }

    $env:TAURI_CONFIG = Get-Content -LiteralPath $previewConfig -Raw
    $env:CARGO_TARGET_DIR = Join-Path $repo 'target'
    $env:CARGO_BUILD_TARGET = $null
    Invoke-BuildStep 'npm.cmd' @('run', 'build:ui', '--', '--production')
    Invoke-BuildStep 'cargo' @('build', '--locked', '-p', 'seelen-ui', '-p', 'sluhk', '--features', 'seelen-ui/desktop-preview')
    Invoke-BuildStep 'npx.cmd' @(
        '--no-install', 'tauri', 'bundle', '--debug', '--ci', '--no-sign',
        '--no-binary-patching', '--bundles', 'nsis', '--config', $previewConfig,
        '--features', 'desktop-preview'
    )

    $version = (Get-Content -LiteralPath 'package.json' -Raw | ConvertFrom-Json).version
    $installer = Get-Item -LiteralPath "target\debug\bundle\nsis\MacDock-Win_${version}_x64-setup.exe"
    $hash = (Get-FileHash -LiteralPath $installer.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath ($installer.FullName + '.sha256') -Value "$hash  $($installer.Name)" -Encoding ascii
    Write-Host "Preview installer: $($installer.FullName)"
    Write-Host "SHA-256: $hash"
}
finally {
    $env:TAURI_CONFIG = $previousTauriConfig
    $env:CARGO_TARGET_DIR = $previousTargetDir
    $env:CARGO_BUILD_TARGET = $previousBuildTarget
    Pop-Location
}
