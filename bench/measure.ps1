<#
.SYNOPSIS
Measures what a program and all of its child processes cost.

.DESCRIPTION
Waits 30 seconds, then samples for 60 seconds. Writes one CSV row per sample
and prints a summary. CPU and GPU averages come from cumulative counters, so
short peaks between two samples are not lost. Needs no administrator rights
and works on any display language.

.EXAMPLE
.\bench\measure.ps1 -Name driftwall -Label driftwall-visible

.EXAMPLE
.\bench\measure.ps1 -Name Lively -Label lively-visible
#>
[CmdletBinding(DefaultParameterSetName = 'Name')]
param(
    # Process names without .exe. Children are found automatically.
    [Parameter(Mandatory, ParameterSetName = 'Name')] [string[]] $Name,
    [Parameter(Mandatory, ParameterSetName = 'Id')] [int[]] $Id,
    [string] $Label = 'run',
    [int] $Warmup = 30,
    [int] $Seconds = 60,
    [int] $Interval = 5,
    [string] $OutDir
)

Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
# Not a parameter default: Windows PowerShell 5.1 leaves $PSScriptRoot empty there.
if (-not $OutDir) { $OutDir = Join-Path $PSScriptRoot 'results' }

# Windows' usual CPU time only looks at timer ticks and misses programs that work
# in short bursts, like every wallpaper engine. Cycle counts have no such gap.
Add-Type -TypeDefinition @'
using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
public static class Cycles {
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, int id);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")] static extern bool QueryProcessCycleTime(IntPtr process, out ulong cycles);
    [DllImport("kernel32.dll")] static extern bool QueryThreadCycleTime(IntPtr thread, out ulong cycles);
    [DllImport("kernel32.dll")] static extern IntPtr GetCurrentThread();

    // Total cycles of a process, or -1 if it is gone or not accessible.
    public static double Of(int id) {
        IntPtr handle = OpenProcess(0x1000, false, id);
        if (handle == IntPtr.Zero) return -1;
        ulong cycles;
        bool ok = QueryProcessCycleTime(handle, out cycles);
        CloseHandle(handle);
        return ok ? (double)cycles : -1;
    }

    // Cycles per second of one busy core: the best of several short busy loops.
    public static double PerSecond() {
        double best = 0;
        for (int i = 0; i < 10; i++) {
            ulong from, to;
            Stopwatch watch = Stopwatch.StartNew();
            QueryThreadCycleTime(GetCurrentThread(), out from);
            while (watch.ElapsedMilliseconds < 30) { }
            QueryThreadCycleTime(GetCurrentThread(), out to);
            best = Math.Max(best, (to - from) / watch.Elapsed.TotalSeconds);
        }
        return best;
    }
}
'@

function Get-Tree {
    # A child must be younger than its parent, because Windows reuses process ids.
    $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name, CreationDate)
    $children = $all | Group-Object ParentProcessId -AsHashTable
    if ($PSCmdlet.ParameterSetName -eq 'Id') {
        $queue = @($all | Where-Object { $Id -contains $_.ProcessId })
    } else {
        $wanted = $Name | ForEach-Object { ($_ -replace '\.exe$', '') + '.exe' }
        $queue = @($all | Where-Object { $wanted -contains $_.Name })
    }
    $found = @{}
    while ($queue.Count) {
        $next = @()
        foreach ($p in $queue) {
            if ($found.ContainsKey([int]$p.ProcessId)) { continue }
            $found[[int]$p.ProcessId] = $p.Name
            if ($children.ContainsKey($p.ProcessId)) {
                $next += $children[$p.ProcessId] | Where-Object { $_.CreationDate -ge $p.CreationDate }
            }
        }
        $queue = $next
    }
    $found
}

# One reading of everything. Cumulative values are kept per process and engine.
function Get-Reading {
    $tree = Get-Tree
    if (-not $tree.Count) { throw 'No matching process is running.' }
    $r = @{ Tree = $tree; Cpu = @{}; Gpu = @{}; Private = 0L; Committed = 0L; GpuDedicated = 0L; GpuShared = 0L; Unreadable = 0 }

    $filter = ($tree.Keys | ForEach-Object { "IDProcess=$_" }) -join ' OR '
    foreach ($p in Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter $filter) {
        $r.Private += [long]$p.WorkingSetPrivate
        $r.Committed += [long]$p.PrivateBytes
    }
    foreach ($process in $tree.Keys) {
        $cycles = [Cycles]::Of($process)
        if ($cycles -ge 0) { $r.Cpu[$process] = $cycles } else { $r.Unreadable++ }
    }
    $r.CpuAt = $clock.Elapsed.TotalSeconds

    foreach ($e in Get-CimInstance Win32_PerfRawData_GPUPerformanceCounters_GPUEngine -Property Name, RunningTime) {
        if ($e.Name -match '^pid_(\d+)_' -and $tree.ContainsKey([int]$Matches[1])) {
            $r.Gpu[$e.Name] = [double]$e.RunningTime                   # 100 ns units
        }
    }
    $r.GpuAt = $clock.Elapsed.TotalSeconds

    foreach ($m in Get-CimInstance Win32_PerfRawData_GPUPerformanceCounters_GPUProcessMemory) {
        if ($m.Name -match '^pid_(\d+)_' -and $tree.ContainsKey([int]$Matches[1])) {
            $r.GpuDedicated += [long]$m.DedicatedUsage
            $r.GpuShared += [long]$m.SharedUsage
        }
    }
    $r
}

function Get-Growth($from, $to) {
    $sum = 0.0
    foreach ($key in $to.Keys) {
        # A process or engine that is new in this sample started at zero.
        $start = if ($from.ContainsKey($key)) { $from[$key] } else { 0 }
        $sum += [math]::Max(0, $to[$key] - $start)
    }
    $sum
}

$cores = [Environment]::ProcessorCount
$clock = [Diagnostics.Stopwatch]::StartNew()
$cyclesPerSecond = [Cycles]::PerSecond()
[void](Get-Tree)
Write-Host "Warm-up: $Warmup s"
Start-Sleep -Seconds $Warmup

$previous = Get-Reading
$begin = $clock.Elapsed.TotalSeconds
$rows = @()
$cpuTotal = 0.0; $gpuTotal = 0.0
$cpuSpan = 0.0; $gpuSpan = 0.0
Write-Host "Measuring: $Seconds s"
for ($n = 1; $n * $Interval -le $Seconds; $n++) {
    $pause = $begin + $n * $Interval - $clock.Elapsed.TotalSeconds
    if ($pause -gt 0) { Start-Sleep -Milliseconds ([int]($pause * 1000)) }
    $now = Get-Reading
    $cpu = (Get-Growth $previous.Cpu $now.Cpu) / $cyclesPerSecond
    $gpu = (Get-Growth $previous.Gpu $now.Gpu) / 1e7
    $cpuTime = $now.CpuAt - $previous.CpuAt
    $gpuTime = $now.GpuAt - $previous.GpuAt
    $cpuTotal += $cpu; $gpuTotal += $gpu
    $cpuSpan += $cpuTime; $gpuSpan += $gpuTime
    $rows += [pscustomobject][ordered]@{
        label             = $Label
        second            = [math]::Round($clock.Elapsed.TotalSeconds - $begin, 1)
        processes         = $now.Tree.Count
        private_mb        = [math]::Round($now.Private / 1MB, 1)
        committed_mb      = [math]::Round($now.Committed / 1MB, 1)
        cpu_percent_core  = [math]::Round(100 * $cpu / $cpuTime, 3)
        cpu_percent_pc    = [math]::Round(100 * $cpu / $cpuTime / $cores, 4)
        gpu_percent       = [math]::Round(100 * $gpu / $gpuTime, 3)
        gpu_dedicated_mb  = [math]::Round($now.GpuDedicated / 1MB, 1)
        gpu_shared_mb     = [math]::Round($now.GpuShared / 1MB, 1)
    }
    $previous = $now
}
if ($previous.Unreadable) {
    Write-Warning "$($previous.Unreadable) processes could not be read. CPU is too low."
}

$idle = @($rows | Where-Object { $_.gpu_percent -eq 0 }).Count
if ($idle) {
    Write-Warning "No GPU work in $idle of $($rows.Count) samples. The wallpaper was probably paused, so do not use this run as 'visible'."
}

[void](New-Item -ItemType Directory -Force $OutDir)
$file = Join-Path $OutDir ('{0}-{1:yyyyMMdd-HHmmss}.csv' -f $Label, (Get-Date))
$lines = $rows | ConvertTo-Csv -NoTypeInformation
# Invariant numbers: a German Windows would otherwise write decimal commas.
$culture = [Globalization.CultureInfo]::InvariantCulture
$lines = @($lines[0]) + @($rows | ForEach-Object {
    ($_.PSObject.Properties | ForEach-Object { '"' + [string]::Format($culture, '{0}', $_.Value) + '"' }) -join ','
})
[IO.File]::WriteAllLines($file, $lines)

$memory = $rows | Measure-Object private_mb -Average -Maximum
[pscustomobject][ordered]@{
    Label                      = $Label
    Processes                  = ($previous.Tree.Values | Sort-Object -Unique) -join ', '
    'Private memory, average'  = '{0:N1} MB' -f $memory.Average
    'Private memory, maximum'  = '{0:N1} MB' -f $memory.Maximum
    'Committed memory, maximum' = '{0:N1} MB' -f ($rows | Measure-Object committed_mb -Maximum).Maximum
    'CPU, share of one core'   = '{0:N2} %' -f (100 * $cpuTotal / $cpuSpan)
    'CPU, share of the PC'     = '{0:N3} %' -f (100 * $cpuTotal / $cpuSpan / $cores)
    'GPU, busy time'           = '{0:N2} %' -f (100 * $gpuTotal / $gpuSpan)
    'GPU memory, dedicated'    = '{0:N1} MB' -f $rows[-1].gpu_dedicated_mb
    CSV                        = $file
} | Format-List
