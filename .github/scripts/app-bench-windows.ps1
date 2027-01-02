# The Windows app's start time and what it uses when idle (app-bench.yml). Old and new are
# $env:BENCH/old/freemkv.exe and $env:BENCH/new/freemkv.exe; the lines are those of app-bench.sh.
$ErrorActionPreference = 'Stop'
$rounds = [int]$env:ROUNDS
New-Item -ItemType Directory -Force $env:OUT | Out-Null
Add-Type -Namespace Fmkv -Name Win -MemberDefinition '[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(System.IntPtr h, System.Text.StringBuilder s, int n);'

function Add-Line($section, $measure, $unit, $side, $round, $value) {
  $number = ([double]$value).ToString('F4', [Globalization.CultureInfo]::InvariantCulture)
  [IO.File]::AppendAllText("$env:OUT/data.tsv", (($section, $measure, $unit, $side, $round, $number) -join "`t") + "`n")
}
function Get-Sides($round) { if ($round % 2) { 'old', 'new' } else { 'new', 'old' } }

# The app with its main window shown, and the ms that took.
function Start-App($side) {
  $exe = (Resolve-Path "$env:BENCH/$side/freemkv.exe").Path
  $watch = [Diagnostics.Stopwatch]::StartNew()
  $p = Start-Process -FilePath $exe -PassThru
  $name = [Text.StringBuilder]::new(256)
  do {
    [Threading.Thread]::Sleep(1)
    $p.Refresh()
    if ($p.HasExited -or $watch.Elapsed.TotalSeconds -gt 60) { throw "$side showed no window" }
    if ($p.MainWindowHandle -ne 0) { $null = [Fmkv.Win]::GetClassName($p.MainWindowHandle, $name, 256) }
  } until ("$name" -eq 'FmkvMain')
  @{ Process = $p; Ms = $watch.Elapsed.TotalMilliseconds }
}
function Stop-App($app) { Stop-Process -Id $app.Process.Id -Force; $app.Process.WaitForExit(); Start-Sleep 1 }

foreach ($side in 'old', 'new', 'old', 'new') { $app = Start-App $side; Start-Sleep 3; Stop-App $app }
foreach ($round in 1..10) {
  foreach ($side in Get-Sides $round) {
    $app = Start-App $side
    Add-Line 'Desktop app (Windows): start' 'Time until the window is there' 'ms' $side $round $app.Ms
    Start-Sleep 1; Stop-App $app
  }
}
$section = 'Desktop app (Windows): idle, nothing open'
foreach ($round in 1..$rounds) {
  foreach ($side in Get-Sides $round) {
    $app = Start-App $side
    $p = $app.Process
    Start-Sleep 20
    $p.Refresh()
    # The private working set is what Task Manager shows as "Memory".
    $own = (Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$($p.Id)").WorkingSetPrivate
    Add-Line $section 'Memory (as Task Manager shows it)' 'MB' $side $round ($own / 1e6)
    Add-Line $section 'Memory (working set)' 'MB' $side $round ($p.WorkingSet64 / 1e6)
    Add-Line $section 'Memory (committed)' 'MB' $side $round ($p.PrivateMemorySize64 / 1e6)
    $before = $p.TotalProcessorTime.TotalMilliseconds
    Start-Sleep 60
    $p.Refresh()
    Add-Line $section 'CPU' 'ms per minute' $side $round ($p.TotalProcessorTime.TotalMilliseconds - $before)
    Add-Line $section 'Threads' '' $side $round $p.Threads.Count
    Stop-App $app
  }
}
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$os = (Get-CimInstance Win32_OperatingSystem).Caption
[IO.File]::WriteAllText("$env:OUT/machine.md", "- Windows app: $($cpu.Name.Trim()), $($cpu.NumberOfLogicalProcessors) threads, $os`n")
