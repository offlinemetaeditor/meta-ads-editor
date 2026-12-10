# Builds the Windows release and two downloads in dist\:
#   meta-ads-editor-<version>-windows-x86_64-setup.exe     the installer (Inno Setup 6)
#   meta-ads-editor-<version>-windows-x86_64-portable.zip  mae-gui.exe and mae.exe, no install
# Both programs carry the icon (build.rs). The installer needs Inno Setup 6 (ISCC.exe):
# winget install JRSoftware.InnoSetup. Without it, only the zip is built.
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..\..')

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
cargo build --release
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

New-Item -ItemType Directory -Force dist | Out-Null
$zip = "dist\meta-ads-editor-$version-windows-x86_64-portable.zip"
Remove-Item $zip -ErrorAction SilentlyContinue
Compress-Archive -Path target\release\mae-gui.exe, target\release\mae.exe, LICENSE -DestinationPath $zip
Write-Output "Built $zip"

$iscc = @(
    (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source,
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) {
    Write-Warning 'Inno Setup 6 not found: no installer built (winget install JRSoftware.InnoSetup)'
    exit 0
}
& $iscc /Q "/DAppVersion=$version" packaging\windows\installer.iss
if ($LASTEXITCODE -ne 0) { throw 'ISCC failed' }
Write-Output "Built dist\meta-ads-editor-$version-windows-x86_64-setup.exe"
