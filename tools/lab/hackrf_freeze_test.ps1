# Hardware check of the HackRF freeze handling (hackrf_server.py recovery / graceful stop,
# hackrf_unstick.py). Run on the generator laptop from an elevated shell (the ssh session is), with
# nothing else using the HackRF and the TX output into a load or attenuators:
#   powershell -ExecutionPolicy Bypass -File tools\lab\hackrf_freeze_test.ps1 [-TxSerial 2240564b] [-SkipKill]
# Every step prints PASS / FAIL; the log goes to ~/hackrf_freeze_test.out. Takes about 3 minutes.
param([string]$TxSerial = "2240564b", [switch]$SkipKill)
$py = "C:\Users\User\radioconda\envs\hackrf2026\python.exe"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location (Split-Path -Parent (Split-Path -Parent $here))
$out = Join-Path $env:USERPROFILE "hackrf_freeze_test.out"
$stopFile = Join-Path $env:USERPROFILE "sathunter_hackrf\hackrf_server.stop"
function Say($m) { $l = "$(Get-Date -Format s) $m"; Write-Host $l; $l | Out-File -Append $out }
function Result($name, $ok) { Say ("{0} {1}" -f ($(if ($ok) { "PASS" } else { "FAIL" })), $name) }
function Enumerated { $r = & $py -c "import SoapySDR;print(sum(1 for d in SoapySDR.Device.enumerate('driver=hackrf') if dict(d).get('serial','').endswith('$TxSerial')))" 2>$null; return ($r -eq "1") }
function Status { $s = & $py tools\lab\hackrf_ctl.py status 2>$null; try { return ($s | ConvertFrom-Json) } catch { return $null } }
function Start-Srv($tag) {
    $p = Start-Process -PassThru -WindowStyle Hidden -FilePath $py -ArgumentList "-u", "tools\lab\hackrf_server.py", $TxSerial -RedirectStandardOutput (Join-Path $env:USERPROFILE "hackrf_freeze_$tag.log") -RedirectStandardError (Join-Path $env:USERPROFILE "hackrf_freeze_$tag.err")
    $null = $p.Handle
    Start-Sleep 8
    return $p
}
function Streaming { $a = Status; Start-Sleep 3; $b = Status; return ($a -and $b -and $b.written_s -gt $a.written_s) }

Say "=== HackRF freeze test, serial ...$TxSerial"
& $py -u tools\lab\hackrf_unstick.py --diag 2>&1 | Tee-Object -Append $out
Result "unit enumerates before the test" (Enumerated)

# 1. quit command
$p = Start-Srv "1"
Result "1 server streams" (Streaming)
& $py tools\lab\hackrf_ctl.py quit | Out-File -Append $out
$p.WaitForExit(10000) | Out-Null
Result "1 quit: server exited (code $($p.ExitCode))" ($p.HasExited)
Result "1 quit: unit enumerates again at once" (Enumerated)

# 2. stop file
$p = Start-Srv "2"
New-Item -ItemType File -Force $stopFile | Out-Null
$p.WaitForExit(10000) | Out-Null
Result "2 stop file: server exited" ($p.HasExited)
Result "2 stop file: unit enumerates again" (Enumerated)

# 3. vendor reset of an idle unit
& $py -u tools\lab\hackrf_unstick.py $TxSerial --force 2>&1 | Tee-Object -Append $out
Result "3 unstick --force: exit $LASTEXITCODE, unit enumerates" (($LASTEXITCODE -eq 0) -and (Enumerated))

# 4. USB glitch while streaming: pnputil restarts the device under the running server
$p = Start-Srv "4"
Result "4 server streams" (Streaming)
$iid = (Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -like "USB\VID_1D50&PID_6089\*$TxSerial" }).InstanceId
pnputil /restart-device "$iid" | Out-File -Append $out
Start-Sleep 25
$s = Status
Say "4 status after the glitch: $($s | ConvertTo-Json -Compress)"
Result "4 server recovered by itself (recoveries $($s.recoveries), usb_resets $($s.usb_resets))" ((-not $p.HasExited) -and (Streaming))
& $py tools\lab\hackrf_ctl.py quit | Out-File -Append $out
$p.WaitForExit(10000) | Out-Null

# 5. the bad case: force-kill while streaming, then see what unstick finds and whether it fixes it
if (-not $SkipKill) {
    $p = Start-Srv "5"
    Result "5 server streams" (Streaming)
    Stop-Process -Id $p.Id -Force
    $p.WaitForExit(15000) | Out-Null
    Say "5 killed; process gone: $($p.HasExited)"
    Start-Sleep 2
    Say "5 enumerates right after the kill: $(Enumerated)"
    & $py -u tools\lab\hackrf_unstick.py --diag 2>&1 | Tee-Object -Append $out
    & $py -u tools\lab\hackrf_unstick.py $TxSerial --force 2>&1 | Tee-Object -Append $out
    Result "5 after kill: unstick fixed it without a replug (exit $LASTEXITCODE)" (($LASTEXITCODE -eq 0) -and (Enumerated))
}
Say "=== done; server logs: ~/hackrf_freeze_*.log"
