# Start the shipped app and require its main window. `--version` opens none, and 1.8.14
# shipped an app that ended before it had one.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
Add-Type -Namespace Fmkv -Name Win -MemberDefinition '[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(System.IntPtr h, System.Text.StringBuilder s, int n);'
$p = Start-Process -FilePath $Exe -PassThru
$null = $p.Handle   # keeps ExitCode readable after the process ends
$class = ''
for ($i = 0; $i -lt 120 -and -not $p.HasExited -and $class -ne 'FmkvMain'; $i++) {
  Start-Sleep -Milliseconds 500
  $p.Refresh()
  if (-not $p.HasExited -and $p.MainWindowHandle -ne 0) {
    $s = [Text.StringBuilder]::new(256)
    $null = [Fmkv.Win]::GetClassName($p.MainWindowHandle, $s, 256)
    $class = "$s"
  }
}
if ($class -eq 'FmkvMain') { Start-Sleep 3 }   # still there after its first ticks
if ($p.HasExited) { throw "$Exe ended with exit code $($p.ExitCode) instead of showing its window" }
Stop-Process -Id $p.Id -Force
$p.WaitForExit()
if ($class -ne 'FmkvMain') { throw "$Exe showed no main window within a minute (window class '$class')" }
Write-Output "$Exe shows its window"
