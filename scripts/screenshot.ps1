<#
.SYNOPSIS
Captures named screenshots of rgitui by replaying a scenario against it.

.DESCRIPTION
The Windows counterpart of scripts/screenshot.sh. It needs a build with the
scripted driver compiled in:

    cargo build -p rgitui --features perf

Every `{"screenshot": {"screenshot": "<name>"}}` step in the scenario is saved
as <OutDir>\<name>.png. A second top-level window open at that moment (the
settings window) is saved as <name>_w1.png. Run the same scenario before and
after a change and the two directories pair up by file name.

The run keeps its settings and caches in a throwaway directory under %TEMP%,
so it neither reads nor writes yours.

The window is sized to -Width x -Height physical pixels and parked off-screen
at -X/-Y so it does not cover the desktop; PrintWindow does not need it to be
visible. Pass -X 60 -Y 40 to watch the run instead. Click, hover and scroll
coordinates in a scenario are logical window pixels.

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\screenshot.ps1

.EXAMPLE
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\screenshot.ps1 -Repo C:\src\some-repo -OutDir test_output\after -Width 1300 -Height 820
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot "..\target\debug\rgitui.exe"),
    [string]$Repo = (Join-Path $PSScriptRoot ".."),
    [string]$Scenario = (Join-Path $PSScriptRoot "..\crates\rgitui_perf\scenarios\screens.json"),
    [string]$OutDir = (Join-Path $PSScriptRoot "..\test_output\screens"),
    [string]$Tag = "default",
    [int]$Width = 1920,
    [int]$Height = 1200,
    [int]$X = 6000,
    [int]$Y = 0,
    [int]$TimeoutSec = 240,
    [string]$SeedConfig = ""
)

if (-not (Test-Path $Exe)) {
    Write-Error "No build at $Exe. Run: cargo build -p rgitui --features perf"
    exit 1
}
$Exe = (Resolve-Path $Exe).Path
$Repo = (Resolve-Path $Repo).Path

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Win {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
}
"@
[void][Win]::SetProcessDPIAware()

function Get-AppWindows([int]$ProcessId) {
    $found = New-Object System.Collections.Generic.List[IntPtr]
    $cb = [Win+EnumProc] {
        param($h, $l)
        $p = 0
        [void][Win]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $ProcessId -and [Win]::IsWindowVisible($h)) {
            $r = New-Object Win+RECT
            [void][Win]::GetWindowRect($h, [ref]$r)
            if (($r.R - $r.L) -gt 200 -and ($r.B - $r.T) -gt 150) { $found.Add($h) }
        }
        return $true
    }
    [void][Win]::EnumWindows($cb, [IntPtr]::Zero)
    return $found
}

function Save-Window([IntPtr]$Handle, [string]$Path) {
    $r = New-Object Win+RECT
    if (-not [Win]::GetWindowRect($Handle, [ref]$r)) { return $false }
    $w = $r.R - $r.L; $h = $r.B - $r.T
    if ($w -le 0 -or $h -le 0) { return $false }
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    # 2 = PW_RENDERFULLCONTENT, which is what makes a DirectX surface show up.
    $ok = [Win]::PrintWindow($Handle, $hdc, 2)
    $g.ReleaseHdc($hdc)
    $g.Dispose()
    if ($ok) { $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png) }
    $bmp.Dispose()
    return $ok
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
Get-ChildItem -Path $OutDir -Filter "*.request" -ErrorAction SilentlyContinue | Remove-Item -Force -Confirm:$false

$work = Join-Path $env:TEMP ("rgitui-shot-" + $Tag)
$state = Join-Path $work "state"
$perfOut = Join-Path $work "out"
New-Item -ItemType Directory -Force -Path $state, $perfOut | Out-Null
# A directory whose contents (a settings.json, say) are copied into the run's
# private config directory first. The scenario must then start "warm": a cold
# start clears that directory on launch.
if ($SeedConfig -ne "") {
    $cfg = Join-Path $state "config"
    if (Test-Path $cfg) { Remove-Item -Path $cfg -Recurse -Force -Confirm:$false }
    New-Item -ItemType Directory -Force -Path $cfg | Out-Null
    # The harness refuses a state directory that has files in it and is not
    # marked as its own, so a seeded one is marked here.
    $marker = Join-Path $state ".rgitui-perf-state"
    if (-not (Test-Path $marker)) { New-Item -ItemType File -Path $marker | Out-Null }
    Copy-Item -Path (Join-Path $SeedConfig "*") -Destination $cfg -Recurse -Force
}

$env:RGITUI_PERF = "replay:" + (Resolve-Path $Scenario).Path
$env:RGITUI_PERF_STATE = $state
$env:RGITUI_PERF_OUT = $perfOut
$env:RGITUI_PERF_SHOTS = $OutDir

$errLog = Join-Path $OutDir "app-stderr.log"
$outLog = Join-Path $OutDir "app-stdout.log"
$proc = Start-Process -FilePath $Exe -ArgumentList ('"' + $Repo + '"') -PassThru -RedirectStandardError $errLog -RedirectStandardOutput $outLog

$deadline = (Get-Date).AddSeconds($TimeoutSec)
try {
$main = [IntPtr]::Zero
$saved = 0
while (-not $proc.HasExited -and (Get-Date) -lt $deadline) {
    $windows = @(Get-AppWindows $proc.Id)
    if ($main -eq [IntPtr]::Zero -and $windows.Count -gt 0) { $main = $windows[0] }
    if ($main -ne [IntPtr]::Zero -and ($windows -contains $main)) {
        # The app maximises itself once the splash hands over to the workspace,
        # so the size is re-applied whenever it drifts.
        $r = New-Object Win+RECT
        [void][Win]::GetWindowRect($main, [ref]$r)
        if (($r.R - $r.L) -ne $Width -or ($r.B - $r.T) -ne $Height -or $r.L -ne $X) {
            # 4 = SW_SHOWNOACTIVATE (un-maximises); 0x0014 = SWP_NOZORDER | SWP_NOACTIVATE
            [void][Win]::ShowWindow($main, 4)
            [void][Win]::SetWindowPos($main, [IntPtr]::Zero, $X, $Y, $Width, $Height, 0x0014)
            Start-Sleep -Milliseconds 500
            continue
        }
    }

    foreach ($request in (Get-ChildItem -Path $OutDir -Filter "*.request" -ErrorAction SilentlyContinue)) {
        $name = [System.IO.Path]::GetFileNameWithoutExtension($request.Name)
        $extra = 1
        foreach ($handle in $windows) {
            if ($handle -eq $main) {
                $file = Join-Path $OutDir ($name + ".png")
            } else {
                $file = Join-Path $OutDir ("{0}_w{1}.png" -f $name, $extra)
                $extra++
            }
            if (Save-Window $handle $file) { $saved++ }
        }
        Remove-Item -Path $request.FullName -Force -Confirm:$false
    }
    Start-Sleep -Milliseconds 60
}
} finally {
    # A script error must not leave an off-screen app behind.
    if (-not $proc.HasExited -and (Get-Date) -lt $deadline) { Stop-Process -Id $proc.Id -Force -Confirm:$false }
}

if (-not $proc.HasExited) {
    Stop-Process -Id $proc.Id -Force -Confirm:$false
    Write-Output "TIMEOUT after $TimeoutSec s - app was stopped"
} elseif ($proc.ExitCode -ne $null -and $proc.ExitCode -ne 0) {
    Write-Output ("app exited with code {0} - see {1}" -f $proc.ExitCode, $errLog)
}
Write-Output ("saved {0} images to {1}" -f $saved, $OutDir)
