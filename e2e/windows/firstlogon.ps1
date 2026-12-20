# Runs once, at the test user's first autologon, from the config ISO.
# Leaves the VM at "logged in, idle, SSH up" and writes C:\nightcap\firstlogon.done.
param([string]$Media = 'D:')
$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force C:\nightcap | Out-Null
Start-Transcript -Path C:\nightcap\firstlogon.log -Append
$t0 = Get-Date

# OpenSSH Server from the MSI on the config ISO (offline, no Windows Update needed).
Start-Process msiexec.exe -Wait -ArgumentList "/i `"$Media\openssh.msi`" /qn /norestart ADDLOCAL=Server,Client"
Set-Service sshd -StartupType Automatic
New-Item -ItemType Directory -Force C:\ProgramData\ssh | Out-Null
Copy-Item "$Media\authorized_keys" C:\ProgramData\ssh\administrators_authorized_keys -Force
icacls.exe C:\ProgramData\ssh\administrators_authorized_keys /inheritance:r /grant 'Administrators:F' /grant 'SYSTEM:F'
# The MSI starts sshd before the key is in place, and every host connection arrives from the
# same NAT address (10.0.2.2), so OpenSSH >= 9.8's per-source penalties lock the host out.
# At the top: the default config ends in a Match block, where sshd refuses this directive.
$cfg = 'C:\ProgramData\ssh\sshd_config'
Set-Content $cfg -Encoding ascii -Value (@('PerSourcePenalties no') + (Get-Content $cfg))
& 'C:\Program Files\OpenSSH\sshd.exe' -t
if ($LASTEXITCODE) { throw "sshd_config invalid" }
New-ItemProperty -Path HKLM:\SOFTWARE\OpenSSH -Name DefaultShell -Force `
  -Value C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -PropertyType String | Out-Null
if (-not (Get-NetFirewallRule -Name nightcap-sshd -ErrorAction SilentlyContinue)) {
  New-NetFirewallRule -Name nightcap-sshd -DisplayName 'OpenSSH (nightcap)' -Direction Inbound -Protocol TCP -LocalPort 22 -Action Allow -Profile Any | Out-Null
}
Restart-Service sshd

# Windows Update off.
$au = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU'
New-Item -Force $au | Out-Null
Set-ItemProperty $au -Name NoAutoUpdate -Value 1 -Type DWord
Set-ItemProperty 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate' -Name DoNotConnectToWindowsUpdateInternetLocations -Value 1 -Type DWord
foreach ($s in 'wuauserv', 'UsoSvc') { Stop-Service $s -Force -ErrorAction SilentlyContinue; Set-Service $s -StartupType Disabled -ErrorAction SilentlyContinue }

# No search indexing or prefetching churning the disk and CPU during runs.
foreach ($s in 'WSearch', 'SysMain') { Stop-Service $s -Force -ErrorAction SilentlyContinue; Set-Service $s -StartupType Disabled -ErrorAction SilentlyContinue }

# Never sleep, never blank the screen, no lock screen: capture needs a live desktop.
powercfg /change monitor-timeout-ac 0
powercfg /change standby-timeout-ac 0
powercfg /hibernate off
Set-ItemProperty 'HKCU:\Control Panel\Desktop' -Name ScreenSaveActive -Value 0
New-Item -Force 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Personalization' | Out-Null
Set-ItemProperty 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Personalization' -Name NoLockScreen -Value 1 -Type DWord

# No UAC prompts for the admin test user (installers run unattended), no Defender scans of test files.
Set-ItemProperty HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System -Name ConsentPromptBehaviorAdmin -Value 0 -Type DWord
Add-MpPreference -ExclusionPath C:\nightcap -ErrorAction SilentlyContinue

'{0:N0} s' -f ((Get-Date) - $t0).TotalSeconds | Set-Content C:\nightcap\firstlogon.done
Stop-Transcript
