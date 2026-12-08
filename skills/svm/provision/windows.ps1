# Sets up base-windows: Git for Windows, and nothing that updates, indexes or sleeps on its own.
# Runs as the machine's account, an administrator, elevated.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

Write-Output '==> Nothing updates, indexes or sleeps on its own'
$au = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU'
New-Item -Path $au -Force | Out-Null
Set-ItemProperty -Path $au -Name NoAutoUpdate -Value 1 -Type DWord
Set-ItemProperty -Path $au -Name AUOptions -Value 1 -Type DWord
$store = 'HKLM:\SOFTWARE\Policies\Microsoft\WindowsStore'
New-Item -Path $store -Force | Out-Null
Set-ItemProperty -Path $store -Name AutoDownload -Value 2 -Type DWord
foreach ($service in 'WSearch', 'SysMain', 'DiagTrack') {
    try {
        Stop-Service -Name $service -Force -ErrorAction Stop
        Set-Service -Name $service -StartupType Disabled -ErrorAction Stop
    } catch {
        Write-Output "  $service stays: $($_.Exception.Message)"
    }
}
# No hibernation file, which is as large as the memory.
powercfg /hibernate off
powercfg /change standby-timeout-ac 0
powercfg /change monitor-timeout-ac 0

Write-Output '==> Installing Git for Windows'
if (-not (Test-Path 'C:\Program Files\Git\cmd\git.exe')) {
    $arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { '64-bit' }
    $release = Invoke-RestMethod -UseBasicParsing -Uri 'https://api.github.com/repos/git-for-windows/git/releases/latest' -Headers @{ 'User-Agent' = 'svm-vms' }
    $asset = $release.assets | Where-Object { $_.name -match "^Git-[0-9.]+-$arch\.exe$" } | Select-Object -First 1
    if (-not $asset) { throw "Git for Windows $($release.tag_name) has no $arch installer." }
    $installer = Join-Path $env:TEMP $asset.name
    Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile $installer
    $process = Start-Process -FilePath $installer -ArgumentList '/VERYSILENT', '/NORESTART', '/SUPPRESSMSGBOXES', '/SP-', '/NOCANCEL' -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "Git's installer ended with $($process.ExitCode)." }
    Remove-Item $installer -Force
}
& 'C:\Program Files\Git\cmd\git.exe' --version

Write-Output '==> Making it small'
Remove-Item -Path "$env:TEMP\*", 'C:\Windows\Temp\*', "$env:USERPROFILE\provision.ps1" -Recurse -Force -ErrorAction SilentlyContinue
Optimize-Volume -DriveLetter C -ReTrim
