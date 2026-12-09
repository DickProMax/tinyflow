<#
.SYNOPSIS
    TinyFlow 一键安装 / 升级脚本（Windows 11 x64，免管理员权限）
.EXAMPLE
    irm https://raw.githubusercontent.com/DickProMax/tinyflow/main/install.ps1 | iex
#>
param(
    [switch]$Autostart,
    [switch]$NoLaunch,
    [switch]$Uninstall
)

$ErrorActionPreference = "Stop"
$Repo = "DickProMax/tinyflow"
$AssetName = "tinyflow-x86_64-windows.exe"
$InstallDir = Join-Path $env:LOCALAPPDATA "TinyFlow"
$InstalledExe = Join-Path $InstallDir "tinyflow.exe"

Write-Host ""
Write-Host "  ◈ TinyFlow — Win11 极致省电视频壁纸" -ForegroundColor Cyan
Write-Host "  ──────────────────────────────────────────" -ForegroundColor DarkGray

if ($Uninstall) {
    if (Test-Path $InstalledExe) {
        Write-Host "[1/1] 正在调用 TinyFlow 标准卸载..." -ForegroundColor Yellow
        & $InstalledExe --uninstall --silent
        Write-Host "✓ TinyFlow 已卸载完成。" -ForegroundColor Green
    } else {
        Write-Host "未检测到已安装的 TinyFlow ($InstalledExe)。" -ForegroundColor Yellow
    }
    return
}

if ([Environment]::Is64BitOperatingSystem -eq $false) {
    throw "TinyFlow 仅支持 64 位 (x86_64) Windows 11 系统。"
}

Write-Host "[1/4] 查询 GitHub 最新版本..." -ForegroundColor Gray
$headers = @{ "User-Agent" = "TinyFlow-Installer"; "Accept" = "application/vnd.github+json" }
$release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers $headers
$tag = $release.tag_name
$asset = $release.assets | Where-Object { $_.name -eq $AssetName } | Select-Object -First 1
if (-not $asset) {
    throw "未在 Release ($tag) 中找到 $AssetName，请访问 https://github.com/$Repo/releases 手动下载。"
}
$sumAsset = $release.assets | Where-Object { $_.name -eq "SHA256SUMS.txt" } | Select-Object -First 1

$tmpDir = Join-Path $env:TEMP ("tinyflow_install_" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
$tmpExe = Join-Path $tmpDir $AssetName

try {
    Write-Host "[2/4] 下载 TinyFlow $tag ($([Math]::Round($asset.size / 1KB, 1)) KB)..." -ForegroundColor Gray
    Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $tmpExe -UseBasicParsing

    if ($sumAsset) {
        $tmpSum = Join-Path $tmpDir "SHA256SUMS.txt"
        Invoke-WebRequest -Uri $sumAsset.browser_download_url -OutFile $tmpSum -UseBasicParsing
        $expected = (Get-Content $tmpSum | Where-Object { $_ -match $AssetName } | Select-Object -First 1)
        if ($expected) {
            $expectedHash = ($expected -split "\s+")[0].Trim().ToUpperInvariant()
            $actualHash = (Get-FileHash -Path $tmpExe -Algorithm SHA256).Hash.ToUpperInvariant()
            if ($expectedHash -ne $actualHash) {
                throw "SHA256 校验失败！期望=$expectedHash 实际=$actualHash"
            }
            Write-Host "[3/4] SHA256 完整性校验通过 ($($actualHash.Substring(0, 12))...)" -ForegroundColor Green
        }
    } else {
        Write-Host "[3/4] 跳过 SHA256（未附带校验文件）" -ForegroundColor DarkGray
    }

    Write-Host "[4/4] 安装到 $InstallDir 并创建开始菜单快捷方式..." -ForegroundColor Gray
    $installArgs = @("--install")
    if ($Autostart) { $installArgs += "--autostart" }
    if ($NoLaunch) { $installArgs += "--no-launch" }
    & $tmpExe @installArgs

    Write-Host ""
    Write-Host "✓ TinyFlow $tag 安装完成！" -ForegroundColor Green
    Write-Host "  · 安装路径：$InstalledExe" -ForegroundColor Gray
    Write-Host "  · 开始菜单：TinyFlow / TinyFlow 设置" -ForegroundColor Gray
    Write-Host "  · 卸载方式：Windows 设置 → 应用 → 安装的应用 → TinyFlow" -ForegroundColor Gray
    Write-Host ""
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmpDir
}
