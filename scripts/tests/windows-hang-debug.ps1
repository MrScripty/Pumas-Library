# TEMPORARY (issue #274): run a test filter repeatedly; if a run is still
# going after WaitSeconds, dump every thread's stack with cdb, then stop it.
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$Filter = '',
    [switch]$Exact,
    [int]$Threads = 1,
    [int]$WaitSeconds = 150,
    [int]$Iterations = 1
)
$arguments = @()
if ($Filter) { $arguments = @($Filter) }
if ($Exact) { $arguments += '--exact' }
if ($Threads -gt 0) { $arguments += "--test-threads=$Threads" }
$out = Join-Path $env:RUNNER_TEMP 'test-out.txt'
$err = Join-Path $env:RUNNER_TEMP 'test-err.txt'
function Show-Output {
    Write-Host '--- notable lines ---'
    Select-String -Path $out, $err -Pattern 'running for over|FAILED|panicked|test result|made no progress' -ErrorAction SilentlyContinue | Out-Host
    Write-Host '--- stdout (tail) ---'
    Get-Content $out -ErrorAction SilentlyContinue | Select-Object -Last 120 | Out-Host
    Write-Host '--- stderr (tail) ---'
    Get-Content $err -ErrorAction SilentlyContinue | Select-Object -Last 120 | Out-Host
}
for ($i = 1; $i -le $Iterations; $i++) {
    $start = @{ FilePath = $Exe; PassThru = $true; NoNewWindow = $true
        RedirectStandardOutput = $out; RedirectStandardError = $err }
    if ($arguments.Count -gt 0) { $start.ArgumentList = $arguments }
    $began = Get-Date
    $process = Start-Process @start
    $finished = $process.WaitForExit($WaitSeconds * 1000)
    if (-not $finished) {
        Write-Host "::warning::iteration $i of '$Filter' still running after $WaitSeconds s; dumping stacks of process $($process.Id)"
        $cdb = Get-ChildItem -Path 'C:\Program Files (x86)\Windows Kits' -Recurse -Filter cdb.exe -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } | Select-Object -First 1
        if ($cdb) {
            $symbols = Split-Path -Parent $Exe
            & $cdb.FullName -p $process.Id -y $symbols -c '.reload; ~*k 80; ~*e r rcx; !handle 0 f File; qd' 2>&1 | Out-Host
        } else {
            Write-Host '::warning::cdb.exe was not found'
        }
        Stop-Process -Id $process.Id -Force
        $process.WaitForExit()
        Show-Output
        exit 1
    }
    $seconds = [int]((Get-Date) - $began).TotalSeconds
    if ($process.ExitCode -ne 0) {
        Write-Host "::error::iteration $i exited $($process.ExitCode)"
        Show-Output
        exit $process.ExitCode
    }
    Write-Host "iteration $i passed in $seconds s"
}
exit 0
