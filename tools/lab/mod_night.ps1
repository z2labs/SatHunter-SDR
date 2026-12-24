# Overnight decode soak: every 30 min, CW / AFSK / G3RUH 1k0-9k6 at -90 and -105 dBm on 2440.3 and
# 436.1 MHz (tools/lab/mod_check.py, HackRF generator through hackrf_server.py), until -Until.
param([string]$Until = "07:00", [string]$Phone = "192.168.1.237", [string]$Pin = "1027", [string]$TxSerial = "2240564b", [double]$PpmRef = 1.9)
$py = "C:\Users\User\radioconda\envs\hackrf2026\python.exe"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent (Split-Path -Parent $here)
Set-Location $repo
$log = Join-Path $env:USERPROFILE "mod_night.out"
$end = [datetime]::ParseExact($Until, "HH:mm", $null); if ($end -lt (Get-Date)) { $end = $end.AddDays(1) }
$srv = Start-Process -PassThru -WindowStyle Hidden -FilePath $py -ArgumentList "-u", "tools\lab\hackrf_server.py", $TxSerial -RedirectStandardOutput (Join-Path $env:USERPROFILE "hackrf_server_night.log") -RedirectStandardError (Join-Path $env:USERPROFILE "hackrf_server_night.err")
Start-Sleep 8
"$(Get-Date -Format s) night start, until $end" | Out-File -Append $log
while ((Get-Date) -lt $end) {
    $t0 = Get-Date
    foreach ($hz in "2440.3e6", "436.1e6") {
        & $py -u tools\lab\mod_check.py --phone $Phone --pin $Pin --parts rf --hz $hz --levels "-90,-105" --ppm-ref $PpmRef 2>&1 | Out-File -Append $log
    }
    if ($srv.HasExited) {
        "$(Get-Date -Format s) generator server gone, restarting" | Out-File -Append $log
        $srv = Start-Process -PassThru -WindowStyle Hidden -FilePath $py -ArgumentList "-u", "tools\lab\hackrf_server.py", $TxSerial -RedirectStandardOutput (Join-Path $env:USERPROFILE "hackrf_server_night.log") -RedirectStandardError (Join-Path $env:USERPROFILE "hackrf_server_night.err")
        Start-Sleep 8
    }
    $wait = 1800 - ((Get-Date) - $t0).TotalSeconds
    if ($wait -gt 0) { Start-Sleep -Seconds ([int]$wait) }
}
& "C:\Users\User\radioconda\python.exe" -c "import socket,json;s=socket.create_connection(('127.0.0.1',5125),5);f=s.makefile('rw');f.write(json.dumps({'cmd':'quit'})+chr(10));f.flush();print(f.readline().strip())" | Out-File -Append $log
"$(Get-Date -Format s) night end" | Out-File -Append $log
