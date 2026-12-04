# ida-connect unter Windows installieren, aktualisieren oder entfernen (PowerShell; fragt einmal per UAC nach Administrator).
#
# Den fertigen Befehl (mit Code) gibt IDA Health unter "Geraet hinzufuegen" -> Windows. Von Hand:
#
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/L8teNever/Ida-connect/main/install.ps1))) -Server https://health.example.com -Code abc123-def456-789abc
#   ... -Update                 # neue Version holen (macht ida-connect sonst alle 6 Stunden selbst)
#   ... -Uninstall [-Purge]     # entfernen (-Purge: auch Kopplung/Config)
#
# -Health: Programm ueber IDA Health laden (Repo darf privat sein; Anmeldung mit -Code bzw. der Kopplung).
#
# ida-connect liegt dann in %LOCALAPPDATA%\Programs\ida-connect (mit config.json und ida-connect.log) und startet ueber die
# Aufgabenplanung (Aufgabe "ida-connect") bei deiner Anmeldung ohne Fenster - als DEIN Benutzer, aber als Administrator
# ("Mit hoechsten Privilegien", ohne UAC-Abfrage beim Start). Befehle aus IDA laufen so mit deinem git, node, PATH usw. und
# duerfen alles, was eine Admin-PowerShell darf. -NoAdmin: ohne Administrator (Befehle nur mit normalen Rechten).
# Lokale Seite: http://127.0.0.1:1111 (PIN: ida-connect pin).
# Das Skript laeuft per scriptblock in deiner Sitzung: deshalb nie "exit" (das wuerde dein Fenster schliessen), sondern throw/return.
param(
    [string]$Server = "",
    [string]$Code = "",
    [switch]$Health,
    [switch]$Update,
    [switch]$Uninstall,
    [switch]$Purge,
    [switch]$NoAdmin,
    # intern: beim Neustart als Administrator (UAC) Benutzer und Profilordner des Aufrufers mitgeben
    [string]$ForUser = "",
    [string]$ForAppData = ""
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

# ---- Administrator: einmal per UAC neu starten (die Aufgabe "mit hoechsten Privilegien" darf nur ein Admin anlegen) ----
$elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $NoAdmin -and -not $elevated) {
    Write-Host '> ida-connect braucht einmal Administrator-Rechte - bitte die Windows-Abfrage bestaetigen' -ForegroundColor Cyan
    $self = Join-Path $env:TEMP 'ida-connect-install.ps1'
    Set-Content -Path $self -Value $MyInvocation.MyCommand.ScriptBlock.ToString() -Encoding UTF8
    $q = { param($v) "'" + ($v -replace "'", "''") + "'" }
    $inner = "& $(& $q $self) -ForUser $(& $q "$env:USERDOMAIN\$env:USERNAME") -ForAppData $(& $q $env:LOCALAPPDATA)"
    if ($Server) { $inner += " -Server $(& $q $Server)" }
    if ($Code) { $inner += " -Code $(& $q $Code)" }
    foreach ($sw in 'Health', 'Update', 'Uninstall', 'Purge') { if ((Get-Variable $sw -ValueOnly).IsPresent) { $inner += " -$sw" } }
    # Fenster bleibt offen, bis man Enter drueckt - sonst sieht man Fehler nicht
    $inner = "try { $inner } catch { Write-Host `$_ -ForegroundColor Red }; Read-Host 'Fertig - Enter schliesst das Fenster'"
    $enc = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))  # so kommen Anfuehrungszeichen heil an
    try {
        Start-Process powershell.exe -Verb RunAs -Wait -ArgumentList "-NoProfile -ExecutionPolicy Bypass -EncodedCommand $enc"
    } catch {
        throw 'Ohne Administrator geht es nicht (Abfrage abgelehnt?). Ohne Admin-Rechte installieren: dasselbe mit -NoAdmin.'
    } finally {
        Start-Sleep -Milliseconds 300
    }
    Remove-Item -Force $self -ErrorAction SilentlyContinue
    Write-Host 'OK fertig (Ausgabe im Administrator-Fenster)' -ForegroundColor Green
    return
}

$Repo = 'L8teNever/Ida-connect'
$Asset = 'ida-connect-windows-x86_64.exe'
$AppData = if ($ForAppData) { $ForAppData } else { $env:LOCALAPPDATA }
$Dir = Join-Path $AppData 'Programs\ida-connect'
$Exe = Join-Path $Dir 'ida-connect.exe'
$Conf = Join-Path $Dir 'config.json'
$Task = 'ida-connect'
$RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$Me = if ($ForUser) { $ForUser } else { "$env:USERDOMAIN\$env:USERNAME" }
$Level = if ($elevated -and -not $NoAdmin) { 'Highest' } else { 'Limited' }

function Say($m) { Write-Host "> $m" -ForegroundColor Cyan }
function Ok($m) { Write-Host "OK $m" -ForegroundColor Green }

function Stop-Agent {
    Stop-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue
    Get-Process -Name 'ida-connect*' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and $_.Path.StartsWith($Dir, [StringComparison]::OrdinalIgnoreCase) } |
        Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 800
}

function Set-UserPath([bool]$add) {
    $p = [Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = @($p -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ne $Dir) })
    if ($add) { $parts += $Dir }
    [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
    if ($add -and -not (($env:Path -split ';') -contains $Dir)) { $env:Path = "$env:Path;$Dir" }
}

if ($Uninstall) {
    Say 'ida-connect wird entfernt'
    Stop-Agent
    Unregister-ScheduledTask -TaskName $Task -Confirm:$false -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $RunKey -Name $Task -ErrorAction SilentlyContinue
    Set-UserPath $false
    if ($Purge) {
        Remove-Item -Recurse -Force $Dir -ErrorAction SilentlyContinue
        Ok 'entfernt (mit Kopplung und Einstellungen)'
    } else {
        Get-ChildItem $Dir -Filter '*.exe' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
        Ok "entfernt - Kopplung und Einstellungen bleiben in $Dir (alles weg: -Uninstall -Purge)"
    }
    return
}

if ($env:PROCESSOR_ARCHITECTURE -notin @('AMD64', 'ARM64')) {
    throw "ida-connect gibt es nur fuer 64-Bit-Windows (dieses: $env:PROCESSOR_ARCHITECTURE)."
}
if ($Server -and -not ($Server -match '^https?://')) { throw 'Die Adresse muss mit https:// anfangen.' }
$Server = $Server.TrimEnd('/')
New-Item -ItemType Directory -Force -Path $Dir | Out-Null

# ---- Programm laden: ueber Health (mit Code oder Kopplung), sonst GitHub ----
$tmp = Join-Path $Dir 'ida-connect.download.exe'
Remove-Item -Force $tmp -ErrorAction SilentlyContinue
$loaded = $false
if ($Health) {
    $base = $Server
    $auth = ''
    if ($Code) { $auth = "Pair $Code" }
    elseif (Test-Path $Conf) {
        $c = Get-Content $Conf -Raw | ConvertFrom-Json
        if ($c.device_id -and $c.secret) { $auth = "Bearer $($c.device_id):$($c.secret)" }
        if (-not $base) { $base = "$($c.server)".TrimEnd('/') }
    }
    if ($base -and $auth) {
        try {
            Say "lade ida-connect ueber IDA Health ($base)"
            Invoke-WebRequest -UseBasicParsing -Headers @{ Authorization = $auth } -Uri "$base/api/v1/agent/download/windows-x86_64" -OutFile $tmp
            $loaded = $true
        } catch {
            Say "ueber Health ging es nicht ($($_.Exception.Message)) - versuche GitHub"
        }
    }
}
if (-not $loaded) {
    Say 'lade ida-connect von GitHub'
    Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/$Repo/releases/latest/download/$Asset" -OutFile $tmp
}
$head = New-Object byte[] 2
$fs = [IO.File]::OpenRead($tmp); [void]$fs.Read($head, 0, 2); $fs.Close()
if ((Get-Item $tmp).Length -lt 200000 -or $head[0] -ne 0x4D -or $head[1] -ne 0x5A) {
    Remove-Item -Force $tmp -ErrorAction SilentlyContinue
    throw 'Der Download ist kein Windows-Programm (Release kaputt oder Anmeldung falsch?).'
}
Unblock-File -Path $tmp -ErrorAction SilentlyContinue

Stop-Agent
# alte Version weg; laeuft sie doch noch, wenigstens umbenennen (loeschen geht dann nicht, umbenennen schon)
$old = Join-Path $Dir 'ida-connect.old.exe'
if (Test-Path $old) {
    try { Remove-Item -Force $old } catch { Move-Item -Force $old (Join-Path $Dir ("ida-connect.trash-" + [guid]::NewGuid().ToString('N').Substring(0, 8) + ".exe")) }
}
Get-ChildItem $Dir -Filter 'ida-connect.trash-*.exe' -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
if (Test-Path $Exe) { Move-Item -Force $Exe (Join-Path $Dir 'ida-connect.old.exe') }
Move-Item -Force $tmp $Exe
Ok "installiert: $(& $Exe --version)"

# ---- Adresse und Code ----
if ($Server) { & $Exe server $Server | Out-Null }
if ($Code) { & $Exe pair $Code | Out-Null }
Remove-Item -Force (Join-Path $Dir 'restart') -ErrorAction SilentlyContinue

# ---- Autostart: Aufgabe bei Anmeldung (ohne Fenster), sonst Run-Schluessel ----
$hidden = Join-Path $env:WINDIR 'System32\conhost.exe'
$arg = "--headless `"$Exe`" service"
$viaTask = $false
try {
    $a = New-ScheduledTaskAction -Execute $hidden -Argument $arg -WorkingDirectory $Dir
    $t = New-ScheduledTaskTrigger -AtLogOn -User $Me
    $p = New-ScheduledTaskPrincipal -UserId $Me -LogonType Interactive -RunLevel $Level
    $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable `
        -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1)
    Register-ScheduledTask -TaskName $Task -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null
    Remove-ItemProperty -Path $RunKey -Name $Task -ErrorAction SilentlyContinue
    Start-ScheduledTask -TaskName $Task
    $viaTask = $true
    if ($Level -eq 'Highest') { Ok 'Autostart: Aufgabe "ida-connect" (bei Anmeldung, ohne Fenster, als Administrator)' }
    else { Ok 'Autostart: Aufgabe "ida-connect" (bei Anmeldung, ohne Fenster, ohne Administrator)' }
} catch {
    Say "Aufgabenplanung nicht moeglich ($($_.Exception.Message)) - nehme den Autostart im Benutzerprofil"
    Set-ItemProperty -Path $RunKey -Name $Task -Value "`"$hidden`" $arg"
    Start-Process -FilePath $hidden -ArgumentList $arg -WorkingDirectory $Dir -WindowStyle Hidden
    Ok 'Autostart: Run-Eintrag (bei Anmeldung)'
}
Set-UserPath $true

# ---- Koppeln abwarten ----
if ($Code) {
    Say 'verbinde mit IDA Health ...'
    $paired = $false
    for ($i = 0; $i -lt 20; $i++) {
        Start-Sleep -Seconds 1
        $st = (& $Exe status) -join "`n"
        if ($st -match 'Gekoppelt:\s+ja') { $paired = $true; break }
    }
    if ($paired) { Ok 'gekoppelt - das Geraet steht jetzt in IDA Health' }
    else { Say "noch nicht gekoppelt - Log: $Dir\ida-connect.log (Code 10 Minuten gueltig)" }
}
Write-Host ''
Write-Host "  Status:        ida-connect status"
Write-Host "  Lokale Seite:  http://127.0.0.1:1111  (PIN: $(& $Exe pin))"
Write-Host "  Entfernen:     & ([scriptblock]::Create((irm https://raw.githubusercontent.com/$Repo/main/install.ps1))) -Uninstall"
if (-not $viaTask) { Write-Host '  (laeuft ab der naechsten Anmeldung automatisch)' }
