# Installs NDM on a Windows that nobody uses, uses it the way a person does, and takes pictures.
# It has to run on the desktop (not over ssh alone): it opens windows and presses keys.
# Usage: try-windows.ps1 -Setup NDM-setup.exe -Out FOLDER
param([Parameter(Mandatory)][string]$Setup, [Parameter(Mandatory)][string]$Out,
  # crates/ndm-update/examples/whole_update.rs and the folder it publishes in; without them the
  # installer is started as the updater starts it.
  [string]$Updater, [string]$Place)
$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force $Out | Out-Null
$log = Join-Path $Out 'result.txt'; Set-Content $log ''
$script:failed = 0
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Win {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
}
'@
function Say($text) { Add-Content $log $text; Write-Host $text }
function Check($name, [scriptblock]$what) {
  $ok = $false; try { $ok = [bool](& $what) } catch { Say "  $_" }
  if ($ok) { Say "ok      $name" } else { Say "FAILED  $name"; $script:failed = 1 }
}
function Shot($name, $wait = 2) {
  Start-Sleep $wait
  $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $i = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  $g = [System.Drawing.Graphics]::FromImage($i); $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
  $i.Save((Join-Path $Out "$name.png")); $g.Dispose(); $i.Dispose()
}
function App { Get-Process ndm-desktop -ErrorAction SilentlyContinue | Select-Object -First 1 }
function Window { $a = App; if ($a) { $a.Refresh(); $a.MainWindowHandle } else { [IntPtr]::Zero } }
function Wait-For([scriptblock]$what, $seconds = 20) { foreach ($n in 1..(2 * $seconds)) { if (& $what) { return $true }; Start-Sleep -Milliseconds 500 }; $false }

$file = 'NDM-0.0.2-x86_64.AppImage'
$sum = 'ec618b68c9085301f91bbcc8f0a7092258c24be28337cc6397348c60d1a37a78'
$magnet = 'magnet:?xt=urn:btih:dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c&dn=Big+Buck+Bunny'

Start-Process $Setup -ArgumentList '/S' -Wait
$ndm = (Get-ChildItem $env:LOCALAPPDATA -Recurse -Filter ndm.exe -ErrorAction SilentlyContinue | Select-Object -First 1).FullName
Check 'it installs' { $ndm }
if (-not $ndm) { exit 1 }
$dir = Split-Path $ndm; $exe = Join-Path $dir 'ndm-desktop.exe'; Say "  $dir"
Check 'it is in the Start menu' { Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu" -Recurse -Filter 'NDM*.lnk' }
Check 'it answers' { (& $ndm --version) -match '^ndm \d' }

Start-Process $exe
Check 'it starts with a window' { Wait-For { (Window) -ne [IntPtr]::Zero } 60 }
Shot '01-started' 6
Check 'no black console window' { -not (Get-Process ndm, conhost -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 -and $_.Id -ne $PID -and $_.ProcessName -eq 'ndm' }) }

$got = Join-Path $Out 'downloaded'
& $ndm get --sha256 $sum -o $got "https://github.com/kryptonpust/ndm/releases/download/v0.0.2/$file" *> (Join-Path $Out 'get.txt')
Check 'a download is right' { (Get-FileHash (Join-Path $got $file)).Hash -eq $sum }
Check 'it is marked as from the internet' { (Get-Content (Join-Path $got $file) -Stream Zone.Identifier) -contains 'ZoneId=3' }
Shot '02-downloaded'

$before = (App).Id
[Win]::PostMessage((Window), 0x10, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null   # WM_CLOSE
Check 'closing the window closes it' { Wait-For { (Window) -eq [IntPtr]::Zero } }
Start-Sleep 8   # An app that ends takes a moment.
Check 'and leaves NDM in the tray' { (App).Id -eq $before }
Shot '03-closed'
Start-Process $exe
Check 'starting it again shows the window' { Wait-For { (Window) -ne [IntPtr]::Zero } }
Check 'there is only one, the same' { (Wait-For { @(Get-Process ndm-desktop).Count -eq 1 }) -and (App).Id -eq $before }
Shot '04-again'

Start-Process $exe -ArgumentList '--', $magnet
Shot '05-magnet' 8
Check 'still only one' { @(Get-Process ndm-desktop).Count -eq 1 }
Get-Process ndm-desktop | Stop-Process; Start-Sleep 2

foreach ($page in 'settings', 'history') {
  Start-Process $exe -ArgumentList '--theme', 'dark', '--page', $page
  Check "the page $page opens" { Wait-For { (Window) -ne [IntPtr]::Zero } }
  Shot "06-$page" 6
  Get-Process ndm-desktop -ErrorAction SilentlyContinue | Stop-Process; Start-Sleep 2
}

Check 'the background service answers' { & $ndm status *> (Join-Path $Out 'status.txt'); $LASTEXITCODE -eq 0 }
& $ndm native-host install --browser chrome *> (Join-Path $Out 'native-host.txt')
$key = 'HKCU:\Software\Google\Chrome\NativeMessagingHosts\dev.ndm.native_host'
Check 'the browser helper is set up' { Test-Path (Get-ItemProperty $key).'(default)' }
& $ndm native-host uninstall --browser chrome *> $null
Check 'and taken out again' { -not (Test-Path $key) }

# The way NDM's updater does it, with the window and the background service running. The bytes at
# the end (they do no harm) show whether the file was replaced.
$size = (Get-Item $ndm).Length
Get-Process ndm -ErrorAction SilentlyContinue | Stop-Process; Start-Sleep 2
Add-Content $ndm 'old'
# (Windows looks for viruses in a new or changed program before it starts: up to 20 seconds.)
Start-Process $exe
Check 'the background service runs' { Wait-For { Get-Process ndm -ErrorAction SilentlyContinue } 60 }
Start-Sleep 3
$old = (App).Id
if ($Updater) {
  & $Updater $Place $Setup *> (Join-Path $Out 'update.txt')
  Check 'an update is found, downloaded and verified' { $LASTEXITCODE -eq 0 }
} else { Start-Process $Setup -ArgumentList '/P', '/R' }
Check 'an update puts it in place and starts it' { Wait-For { (App) -and (App).Id -ne $old -and (Window) -ne [IntPtr]::Zero } 120 }
Wait-For { -not (Get-Process ndm-9.9.9*, (Get-Item $Setup).BaseName -ErrorAction SilentlyContinue) } 60 | Out-Null
Check 'the background service is the new one' { (Get-Item $ndm).Length -eq $size }
Check 'and answers' { Wait-For { & $ndm status *> $null; $LASTEXITCODE -eq 0 } 60 }
Shot '07-updated' 4

# What the buttons in Settings write. Magnet links belong to another program here.
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$classes = 'HKCU:\Software\Classes'
Set-ItemProperty $run 'NDM' "$exe --background"
Set-ItemProperty $run 'NDM-other' 'C:\other\other.exe'
foreach ($c in @('ndm', $exe), @('NDM.Torrent', $exe), @('magnet', 'C:\other\other.exe')) {
  New-Item "$classes\$($c[0])\shell\open\command" -Force -Value "`"$($c[1])`" -- `"%1`"" | Out-Null
  Set-Item "$classes\$($c[0])" 'test'
}
New-Item "$classes\.torrent" -Force -Value 'NDM.Torrent' | Out-Null
& $ndm native-host install --browser chrome *> $null
function Left { @(
  (Get-ItemProperty $run).NDM
  Get-Item "$classes\ndm", "$classes\NDM.Torrent", $key -ErrorAction SilentlyContinue
  (Get-Item "$classes\.torrent").GetValue('') | Where-Object { $_ -eq 'NDM.Torrent' }
) | Where-Object { $_ } }
Check 'start at login, links and the browser helper are set' { @(Left).Count -eq 5 }

# An installer of another version, opened by hand, takes the old one out with /P first. (/S: no question.)
Start-Process (Join-Path $dir 'uninstall.exe') -ArgumentList '/S', '/P' -Wait
Check 'another version can take its place' { Wait-For { -not (Test-Path $exe) -and -not (Test-Path $ndm) } 60 }
Start-Sleep 3
Check 'which keeps them' { @(Left).Count -eq 5 }
Start-Process $Setup -ArgumentList '/S' -Wait
Start-Process $exe
Check 'and starts' { Wait-For { (Window) -ne [IntPtr]::Zero } 60 }

# With everything still running.
Start-Process (Join-Path $dir 'uninstall.exe') -ArgumentList '/S' -Wait
# (The uninstaller goes on from a copy of itself.)
Check 'it uninstalls' { Wait-For { -not (Test-Path $exe) -and -not (Test-Path $ndm) } }
Check 'its shortcuts are gone' { Wait-For { -not (Get-ChildItem "$env:APPDATA\Microsoft\Windows\Start Menu", ([Environment]::GetFolderPath('Desktop')) -Recurse -Filter 'NDM*.lnk') } }
Check 'nothing of NDM is left in the settings of Windows' { Wait-For { @(Left).Count -eq 0 } }
Check 'and what belongs to others stays' { (Get-ItemProperty $run).'NDM-other' -and (Get-Item "$classes\magnet\shell\open\command").GetValue('') -like '*other.exe*' }
Say "finished, failed: $script:failed"
exit $script:failed
