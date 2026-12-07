$ErrorActionPreference = "Stop"

function Invoke-Installer {
    param(
        [string]$Name,
        [string]$Url
    )

    Write-Host "Installing $Name..."
    $shell = (Get-Process -Id $PID).Path
    $command = '$ErrorActionPreference = "Stop"; irm ' + $Url + ' | iex'
    & $shell -NoProfile -ExecutionPolicy Bypass -Command $command
    if ($LASTEXITCODE -ne 0) {
        throw "$Name installer failed with exit code $LASTEXITCODE"
    }
}

Invoke-Installer "pish" "https://github.com/audsiui/pish/releases/latest/download/pish-installer.ps1"
Invoke-Installer "aic" "https://github.com/audsiui/aic/releases/latest/download/aic-installer.ps1"

Write-Host ""
Write-Host "安装完成。请新开终端，然后运行 pish setup。"
