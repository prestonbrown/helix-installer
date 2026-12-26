# SPDX-License-Identifier: GPL-3.0-or-later
# powershell windows.ps1 guard|real EXE NAME   the same checks as mac.sh, driven through Windows'
# accessibility interface. Screenshots of the whole desktop go to out/.
param([string]$Mode, [string]$Exe, [string]$Name = $Mode)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms, System.Drawing
$here = $PSScriptRoot; $script:bad = $false
New-Item -ItemType Directory -Force out | Out-Null
$AE = [System.Windows.Automation.AutomationElement]; $T = [System.Windows.Automation.ControlType]

function Shot($n) {
  $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $i = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  [System.Drawing.Graphics]::FromImage($i).CopyFromScreen(0, 0, 0, 0, $i.Size)
  $i.Save("$pwd\out\$Name-$n.png")
}
function Check($what, $ok) { if ($ok) { "PASS $what" } else { "FAIL $what"; $script:bad = $true } }
function Parts($type) {
  $app.Refresh()
  if ($app.HasExited -or $app.MainWindowHandle -eq 0) { return @() }
  $w = $AE::FromHandle($app.MainWindowHandle)
  $c = New-Object System.Windows.Automation.PropertyCondition($AE::ControlTypeProperty, $type)
  @($w.FindAll([System.Windows.Automation.TreeScope]::Descendants, $c))
}
function Words { (Parts $T::Text | ForEach-Object { $_.Current.Name }) -join "`n" }
function Find($type, $words, $tries = 40) {
  for ($n = 0; $n -lt $tries; $n++) {
    $e = Parts $type | Where-Object { $_.Current.Name -match $words } | Select-Object -First 1
    if ($e) { return $e }
    Start-Sleep -Milliseconds 750
  }
  Shot 'stuck'; Write-Host (Words); Write-Host ((Parts $T::Button | ForEach-Object { "[" + $_.Current.Name + "]" }) -join ' ')
  throw "not found: $words"
}
function Press($words) { (Find $T::Button $words).GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep 1 }
function Ended { $app.Refresh(); $app.HasExited }

$fake = $null
if ($Mode -eq 'guard') {
  $fake = Start-Process python "`"$here\fake_printer.py`"" -PassThru -NoNewWindow
  $env:HELIX_INSTALLER_MANIFEST = "$here\list\manifest.json"
  $env:HELIX_INSTALLER_PUBKEY = "$here\list\dev.pub"
  $env:HELIX_INSTALLER_PQ_PUBKEY = "$here\list\dev-pq.pub"
}
$app = Start-Process $Exe -PassThru
try {
  Start-Sleep 15
  Check 'opens' (-not (Ended))
  Shot 'open'; Words
  if ($Mode -eq 'guard') {
    Press "isn't listed"
    $box = Find $T::Edit 'address'
    $box.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern).SetValue('127.0.0.1')
    Press '^Continue'
    Press '^Install Helix'
    Start-Sleep 4; Shot 'under-way'; Words
    [void]$app.CloseMainWindow(); Start-Sleep 2; Shot 'close-asked'
    Check 'closing asks first' ((-not (Ended)) -and ((Words) -match "isn't finished"))
    Press 'Keep it open'
    Check 'Keep it open keeps it' (-not (Ended))
    [void]$app.CloseMainWindow(); Start-Sleep 1
    Press 'Close anyway'
    Check 'Close anyway ends it' ($app.WaitForExit(10000))
  } else {
    [void]$app.CloseMainWindow()
    Check 'closing with nothing under way ends it' ($app.WaitForExit(10000))
  }
} finally {
  if ($fake) { Stop-Process -Id $fake.Id -ErrorAction SilentlyContinue }
  if (-not (Ended)) { Stop-Process -Id $app.Id }
}
if ($script:bad) { exit 1 }
