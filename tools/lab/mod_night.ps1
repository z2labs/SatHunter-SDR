# Overnight decode soak: every 30 min, CW / AFSK / G3RUH 1k0-9k6 at -90 and -105 dBm on 2440.3 and
# 436.1 MHz (tools/lab/mod_check.py, HackRF generator through hackrf_server.py), until -Until.
# The generator server is always stopped gracefully (quit command, then the stop file); it is only
# force-killed as a last resort, and then hackrf_unstick.py resets the HackRF (a killed transmission
# can leave it unopenable until a replug; see docs/LAB.md "HackRF generator: freezes").
param([string]$Until = "07:00", [string]$Phone = "192.168.1.237", [string]$Pin = "1027", [string]$TxSerial = "2240564b", [double]$PpmRef = 1.9)
$py = "C:\Users\User\radioconda\envs\hackrf2026\python.exe"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent (Split-Path -Parent $here)
Set-Location $repo
$log = Join-Path $env:USERPROFILE "mod_night.out"
$stopFile = Join-Path $env:USERPROFILE "sathunter_hackrf\hackrf_server.stop"

function Start-HackRfServer {
    $p = Start-Process -PassThru -WindowStyle Hidden -FilePath $py -ArgumentList "-u", "tools\lab\hackrf_server.py", $TxSerial -RedirectStandardOutput (Join-Path $env:USERPROFILE "hackrf_server_night.log") -RedirectStandardError (Join-Path $env:USERPROFILE "hackrf_server_night.err")
    $null = $p.Handle  # keeps the handle so ExitCode is readable after it exits
    Start-Sleep 8
    return $p
}

# Stop a running hackrf_server.py without killing it mid-transmission. $p may be $null (a server
# started by someone else: found by its command line).
function Stop-HackRfServer($p) {
    & $py tools\lab\hackrf_ctl.py quit 2>&1 | Out-File -Append $log
    $procs = @(Get-CimInstance Win32_Process -Filter "Name='python.exe'" | Where-Object { $_.CommandLine -match 'hackrf_server\.py' })
    $t = (Get-Date).AddSeconds(10)
    while ($procs.Count -gt 0 -and (Get-Date) -lt $t) {
        Start-Sleep -Milliseconds 500
        $procs = @($procs | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue })
    }
    if ($procs.Count -gt 0) {
        "$(Get-Date -Format s) server did not quit, trying the stop file" | Out-File -Append $log
        New-Item -ItemType File -Force $stopFile | Out-Null
        Start-Sleep 5
        $procs = @($procs | Where-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue })
    }
    if ($procs.Count -gt 0) {
        "$(Get-Date -Format s) server still running, force-killing it and resetting the HackRF" | Out-File -Append $log
        $procs | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        Start-Sleep 3
        & $py -u tools\lab\hackrf_unstick.py $TxSerial 2>&1 | Out-File -Append $log
    }
    Remove-Item -Force -ErrorAction SilentlyContinue $stopFile
}

$end = [datetime]::ParseExact($Until, "HH:mm", $null); if ($end -lt (Get-Date)) { $end = $end.AddDays(1) }
# A server left over from an earlier session holds the HackRF: stop it properly first.
if (Get-CimInstance Win32_Process -Filter "Name='python.exe'" | Where-Object { $_.CommandLine -match 'hackrf_server\.py' }) {
    "$(Get-Date -Format s) stopping the generator server already running" | Out-File -Append $log
    Stop-HackRfServer $null
}
$srv = Start-HackRfServer
"$(Get-Date -Format s) night start, until $end" | Out-File -Append $log
while ((Get-Date) -lt $end) {
    $t0 = Get-Date
    foreach ($hz in "2440.3e6", "436.1e6") {
        & $py -u tools\lab\mod_check.py --phone $Phone --pin $Pin --parts rf --hz $hz "--levels=-90,-105" --ppm-ref $PpmRef 2>&1 | Out-File -Append $log
    }
    if ($srv.HasExited) {
        # exit code 3 = it gave up recovering by itself (stream restart, reopen and USB reset all
        # failed); it runs hackrf_unstick at start-up again before giving up
        "$(Get-Date -Format s) generator server gone (exit $($srv.ExitCode)), restarting" | Out-File -Append $log
        $srv = Start-HackRfServer
    }
    $wait = 1800 - ((Get-Date) - $t0).TotalSeconds
    if ($wait -gt 0) { Start-Sleep -Seconds ([int]$wait) }
}
Stop-HackRfServer $srv
"$(Get-Date -Format s) night end" | Out-File -Append $log
