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

    $env:CARGO_TARGET_DIR = Join-Path $repo 'target'
    $env:CARGO_BUILD_TARGET = $null
    Invoke-BuildStep 'npm.cmd' @('run', 'build:ui', '--', '--production')
    $env:TAURI_CONFIG = $null
    Invoke-BuildStep 'cargo' @('build', '--locked', '-p', 'listrun', '--features', 'listrun/desktop-preview')
    (Get-Item -LiteralPath 'src\static').LastWriteTime = Get-Date
    $env:TAURI_CONFIG = Get-Content -LiteralPath $previewConfig -Raw
    Invoke-BuildStep 'cargo' @('build', '--locked', '-p', 'seelen-ui', '-p', 'sluhk', '--features', 'seelen-ui/desktop-preview')
    $tauriCli = Join-Path $repo 'node_modules\.bin\tauri.cmd'
    Push-Location (Join-Path $repo 'src')
    try {
        Invoke-BuildStep $tauriCli @(
            'bundle', '--debug', '--ci', '--no-sign',
            '--no-binary-patching', '--bundles', 'nsis', '--config', $previewConfig,
            '--features', 'desktop-preview'
        )
    }
    finally {
        Pop-Location
    }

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
