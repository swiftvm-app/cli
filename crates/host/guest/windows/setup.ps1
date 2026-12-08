# Sets a Windows machine up once Windows' setup is over, before anyone signs in, as SYSTEM:
# SetupComplete.cmd runs it from C:\Windows\Setup\Scripts, where setup copied the seed disc's files.
# It installs the drivers of the machine's network card and of the port that the host reaches
# the agent through, OpenSSH, and the agent, which it starts. The host takes the agent's
# answer as the sign that the machine is ready. What it does goes to @NAME@-setup.log, next to it.
$ErrorActionPreference = 'Continue'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'ARM64' } else { 'amd64' }

# The disc of virtio-win's drivers, which has them for every Windows and processor.
$drivers = Get-PSDrive -PSProvider FileSystem |
    Where-Object { Test-Path (Join-Path $_.Root 'NetKVM\w11') } |
    Select-Object -First 1
if ($drivers) {
    foreach ($driver in 'NetKVM', 'vioserial') {
        $folder = Join-Path $drivers.Root "$driver\w11\$arch"
        Write-Output "Installing the drivers in $folder"
        & pnputil.exe /add-driver (Join-Path $folder '*.inf') /install
    }
} else {
    Write-Output 'The disc of drivers is missing: the network and the agent will not work.'
}

# The clock that the host sets is in UTC, which Windows otherwise takes the hardware's for.
& reg.exe add 'HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation' /v RealTimeIsUniversal /t REG_DWORD /d 1 /f

# No hibernation file, and so no fast startup: a machine that is shut down is off, and what its
# disk holds is all of it, which an image of it depends on.
& powercfg.exe /hibernate off

# The host's shared folders come over WebDAV, which Windows maps as a drive with a service of its
# own. It is off until it is needed, and takes files of 50 MB at most unless told otherwise.
$webClient = 'HKLM:\SYSTEM\CurrentControlSet\Services\WebClient\Parameters'
if (Test-Path $webClient) {
    Set-ItemProperty -Path $webClient -Name FileSizeLimitInBytes -Value 0xFFFFFFFF -Type DWord
    & sc.exe config WebClient start= auto | Out-Null
}

# OpenSSH's server, which `@NAME@ ssh` signs in with, reached from the host through the agent.
Write-Output 'Installing OpenSSH'
$msi = Join-Path $here 'openssh.msi'
Start-Process -Wait -FilePath msiexec.exe -ArgumentList '/i', "`"$msi`"", '/qn', '/norestart'
Set-Service -Name sshd -StartupType Automatic
Start-Service -Name sshd
# Keys of accounts in Administrators go here, which only administrators and SYSTEM may change.
$keys = Join-Path $env:ProgramData 'ssh\administrators_authorized_keys'
if (-not (Test-Path $keys)) { New-Item -ItemType File -Path $keys -Force | Out-Null }
& icacls.exe $keys /inheritance:r /grant '*S-1-5-32-544:F' /grant '*S-1-5-18:F'

# The agent, started now and at each start of Windows, as SYSTEM. If it ends, it is started again.
# At normal priority, which the commands that it runs get too: a task's is below normal.
Write-Output 'Installing the agent'
$folder = Join-Path $env:ProgramFiles '@NAME@'
New-Item -ItemType Directory -Path $folder -Force | Out-Null
$agent = Join-Path $folder 'agent.exe'
Copy-Item -Path (Join-Path $here '@NAME@-agent.exe') -Destination $agent -Force
$action = New-ScheduledTaskAction -Execute $agent
$trigger = New-ScheduledTaskTrigger -AtStartup
$principal = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 `
    -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -MultipleInstances IgnoreNew -Priority 4
Register-ScheduledTask -TaskName '@NAME@ agent' -Action $action -Trigger $trigger -Principal $principal `
    -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName '@NAME@ agent'

# The account's password was on the seed disc, whose copy is no longer needed.
Remove-Item -Path (Join-Path $here 'autounattend.xml') -Force -ErrorAction SilentlyContinue
Remove-Item -Path (Join-Path $here 'openssh.msi') -Force -ErrorAction SilentlyContinue
Write-Output 'Done'
