# Follows the steps of Settings > Browser extension in the real Chrome, and gets yt-dlp.
# Run by .github/workflows/browser-extension.yml on a Windows that nobody uses, on its desktop.
# Usage: try-extension-windows.ps1 -Ndm ndm.exe -Out FOLDER
param([Parameter(Mandatory)][string]$Ndm, [Parameter(Mandatory)][string]$Out)
$ErrorActionPreference = 'Continue'
New-Item -ItemType Directory -Force $Out | Out-Null
$script:failed = 0
Add-Type -AssemblyName System.Windows.Forms, System.Drawing, UIAutomationClient, UIAutomationTypes
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Mouse {
  [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] static extern void mouse_event(uint f, uint x, uint y, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  public static void Click(int x, int y) { SetCursorPos(x, y); mouse_event(2, 0, 0, 0, IntPtr.Zero); mouse_event(4, 0, 0, 0, IntPtr.Zero); }
}
'@
function Check($name, [scriptblock]$what) {
  $ok = $false; try { $ok = [bool](& $what) } catch { Write-Host "  $_" }
  if ($ok) { Write-Host "ok      $name" } else { Write-Host "FAILED  $name"; $script:failed = 1 }
}
function Shot($name, $wait = 1) {
  Start-Sleep $wait
  $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $i = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  $g = [System.Drawing.Graphics]::FromImage($i); $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
  $i.Save((Join-Path $Out "$name.png")); $g.Dispose(); $i.Dispose()
}
function Wait-For([scriptblock]$what, $seconds = 30) { foreach ($n in 1..$seconds) { if (& $what) { return $true }; Start-Sleep 1 }; $false }
function Row { & $Ndm native-host status | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.browser -eq 'chrome' } }
function Keys($k) { [System.Windows.Forms.SendKeys]::SendWait($k); Start-Sleep -Milliseconds 700 }
function Press($name) {
  $is = New-Object System.Windows.Automation.PropertyCondition ([System.Windows.Automation.AutomationElement]::NameProperty), $name
  foreach ($n in 1..15) {
    $all = [System.Windows.Automation.AutomationElement]::RootElement.FindAll([System.Windows.Automation.TreeScope]::Descendants, $is)
    foreach ($e in $all) {
      $r = $e.Current.BoundingRectangle
      if ($e.Current.ControlType.ProgrammaticName -match 'Button|CheckBox' -and -not $r.IsEmpty) {
        [Mouse]::Click([int]($r.X + $r.Width / 2), [int]($r.Y + $r.Height / 2)); Write-Host "  pressed $name"; return
      }
    }
    Start-Sleep 1
  }
  Write-Host "  $name was not found"
}
$chrome = "$env:ProgramFiles\Google\Chrome\Application\chrome.exe"
function Open-Chrome {
  Start-Process $chrome -ArgumentList '--force-renderer-accessibility', '--no-first-run', '--no-default-browser-check', '--window-position=0,0', '--window-size=1000,700', 'about:blank'
  Start-Sleep 8
  $w = Get-Process chrome | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
  [Mouse]::SetForegroundWindow($w.MainWindowHandle) | Out-Null; Start-Sleep 1
}
function Close-Chrome {
  Get-Process chrome -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 } | ForEach-Object { $_.CloseMainWindow() | Out-Null }
  Wait-For { -not (Get-Process chrome -ErrorAction SilentlyContinue) } 20
}

& $Ndm native-host add-extension --browser chrome
$row = Row
Check 'it is not one click here' { -not $row.one_click }
Check 'the steps are left' { $row.state -eq 'steps' }
$folder = $row.folder; Write-Host "  $folder"
Check 'the folder is there' { Test-Path "$folder\manifest.json" }
$key = 'HKCU:\Software\Google\Chrome\NativeMessagingHosts\dev.ndm.native_host'
Check 'the helper is registered' { Test-Path (Get-ItemProperty $key).'(default)' }

Open-Chrome
Set-Clipboard 'chrome://extensions'
Keys '^l'; Keys '^v'; Keys '{ENTER}'; Shot '1-page' 3
Press 'Developer mode'; Shot '2-developer' 2
Press 'Load unpacked'; Shot '3-window' 4
Set-Clipboard $folder
Keys '^v'; Shot '4-pasted'
Press 'Select Folder'
Check 'it says Connected' { Wait-For { (Row).state -eq 'connected' } }
Shot '5-loaded' 2

Check 'Chrome closes' { Close-Chrome }
Set-Content "$folder\ui.css" 'old'; Open-Chrome; Shot '6-again' 3
Check 'it is still there, and its files are renewed' { (Get-Item "$folder\ui.css").Length -gt 100 }
Close-Chrome | Out-Null
& $Ndm native-host remove-extension --browser chrome
Check 'it is taken away' { -not (Test-Path $folder) -and -not (Test-Path $key) -and (Row).state -eq 'none' }

# YouTube often refuses the addresses of data centres; yt-dlp has to come and run anyway.
# Its output goes to files: the service that `ndm get` starts keeps the output open, so a pipe would never end.
$get = Start-Process $Ndm "get -o `"$Out\..\video`" https://www.youtube.com/watch?v=jNQXAC9IVRw" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$Out\youtube.txt" -RedirectStandardError "$Out\youtube-errors.txt"
$null = $get.Handle   # without this PowerShell forgets the exit code
Check 'ndm get comes to an end' { $get.WaitForExit(180000) }
Write-Host "  get: $($get.ExitCode)"; Get-Content "$Out\youtube.txt", "$Out\youtube-errors.txt" -Tail 5
$yt = (Get-ChildItem $env:LOCALAPPDATA, $env:APPDATA -Recurse -Filter 'yt-dlp*.exe' -ErrorAction SilentlyContinue | Select-Object -First 1).FullName; Write-Host "  $yt"
Check 'NDM got yt-dlp and it runs' { (& $yt --version) -match '^\d{4}\.' }
Get-ChildItem "$Out\..\video" -ErrorAction SilentlyContinue
& $Ndm daemon stop
exit $script:failed
