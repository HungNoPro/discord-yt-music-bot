$ErrorActionPreference = "Stop"

$repo = "HungNoPro/discord-yt-music-bot"
$installDir = Join-Path $env:USERPROFILE "discord-yt-music-bot"
$zipPath = Join-Path $env:TEMP "discord-yt-music-bot-portable.zip"

Write-Host "==================================================" -ForegroundColor Cyan
Write-Host "  Cai dat tu dong Discord Music Bot (Portable)" -ForegroundColor Cyan
Write-Host "==================================================" -ForegroundColor Cyan

# 1. Lay link ban Release moi nhat tu GitHub
Write-Host "[1/4] Dang kiem tra phien ban moi nhat tren GitHub..." -ForegroundColor Yellow
$release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -Headers @{ "User-Agent" = "discord-yt-music-bot-installer" }
$asset = $release.assets | Where-Object { $_.name -eq "discord-yt-music-bot-portable.zip" } | Select-Object -First 1
if (-not $asset) {
    throw "Khong tim thay file discord-yt-music-bot-portable.zip trong Release moi nhat."
}
Write-Host "      Phien ban: $($release.tag_name)" -ForegroundColor Green

# 2. Tai file zip (dung curl.exe de hien thanh tien trinh va tai nhanh)
Write-Host "[2/4] Dang tai ban Portable (~117 MB)..." -ForegroundColor Yellow
curl.exe -L -# -o "$zipPath" "$($asset.browser_download_url)"
if ($LASTEXITCODE -ne 0 -or -not (Test-Path $zipPath)) {
    throw "Tai file that bai. Vui long thu lai."
}

# 3. Giai nen vao thu muc cai dat (giu nguyen .env va settings.json neu dang cap nhat)
Write-Host "[3/4] Dang giai nen vao: $installDir" -ForegroundColor Yellow
New-Item -ItemType Directory -Path $installDir -Force | Out-Null
Get-Process -Name "discord-yt-music-bot" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
Expand-Archive -Path $zipPath -DestinationPath $installDir -Force
Remove-Item $zipPath -Force -ErrorAction SilentlyContinue

# 4. Tao shortcut ngoai Desktop cho tien mo
Write-Host "[4/4] Dang tao shortcut ngoai Desktop..." -ForegroundColor Yellow
try {
    $desktop = [Environment]::GetFolderPath("Desktop")
    $lnkPath = Join-Path $desktop "Discord Music Bot.lnk"
    $wsh = New-Object -ComObject WScript.Shell
    $sc = $wsh.CreateShortcut($lnkPath)
    $sc.TargetPath = Join-Path $installDir "discord-yt-music-bot.exe"
    $sc.WorkingDirectory = $installDir
    $sc.Description = "Discord Music Bot (Rust)"
    $sc.Save()
    Write-Host "      Da tao shortcut: $lnkPath" -ForegroundColor Green
} catch {
    Write-Host "      (Bo qua tao shortcut Desktop)" -ForegroundColor DarkGray
}

Write-Host ""
Write-Host "Cai dat hoan tat! Dang mo bot..." -ForegroundColor Green
Write-Host "Lan dau chay, hay dan DISCORD_TOKEN cua ban vao cua so bot nhe." -ForegroundColor Cyan
Start-Process -FilePath (Join-Path $installDir "discord-yt-music-bot.exe") -WorkingDirectory $installDir
