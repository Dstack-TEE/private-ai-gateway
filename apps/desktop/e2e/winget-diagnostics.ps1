param([Parameter(Mandatory)][string] $OutputDirectory)

$ErrorActionPreference = 'Stop'
$processes = @(Get-CimInstance Win32_Process | Select-Object Name, ProcessId, ParentProcessId, SessionId, ExecutablePath, CommandLine)
ConvertTo-Json -InputObject $processes -Depth 3 | Set-Content (Join-Path $OutputDirectory 'processes.json')
$mainWindows = @(Get-Process | Where-Object MainWindowTitle | Select-Object Id, ProcessName, SessionId, MainWindowTitle)
ConvertTo-Json -InputObject $mainWindows -Depth 3 | Set-Content (Join-Path $OutputDirectory 'main-windows.json')

# Modal ShellExecute warnings can have a window even if MainWindowTitle skips it.
try {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class VisibleWindows {
    private delegate bool Callback(IntPtr window, IntPtr argument);
    [DllImport("user32.dll")] private static extern bool EnumWindows(Callback callback, IntPtr argument);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowText(IntPtr window, StringBuilder title, int size);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);

    public static string[] Get() {
        var windows = new List<string>();
        EnumWindows((window, argument) => {
            if (IsWindowVisible(window)) {
                var title = new StringBuilder(1024);
                GetWindowThreadProcessId(window, out uint processId);
                if (GetWindowText(window, title, title.Capacity) > 0) windows.Add(processId + "\t" + title);
            }
            return true;
        }, IntPtr.Zero);
        return windows.ToArray();
    }
}
'@
    @("PID`tVisible window title") + [VisibleWindows]::Get() |
        Set-Content (Join-Path $OutputDirectory 'visible-windows.tsv')
} catch {
    $_ | Out-String | Set-Content (Join-Path $OutputDirectory 'window-enumeration-error.txt')
}

$logs = @()
foreach ($root in @(
    (Join-Path $env:LOCALAPPDATA 'Packages\Microsoft.DesktopAppInstaller_8wekyb3d8bbwe\LocalState\DiagOutputDir'),
    (Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\DiagOutputDir')
)) {
    if (Test-Path -LiteralPath $root) {
        $label = if ($root -like '*\Packages\*') { 'packaged' } else { 'unpackaged' }
        Copy-Item -LiteralPath $root -Destination (Join-Path $OutputDirectory "DiagOutputDir-$label") -Recurse
        $logs += @(Get-ChildItem -LiteralPath $root -Filter '*.log' -File)
    }
}

$launches = @($logs | Select-String -Pattern "Starting: '(?<exe>[^']+\.exe)'", 'Installer args:', 'Installer hash', 'Mark.of.the.web')
$launches | Out-String -Width 4096 | Set-Content (Join-Path $OutputDirectory 'winget-launch-lines.txt')
$installers = @(
    foreach ($line in $launches) {
        foreach ($match in $line.Matches) {
            if ($match.Groups['exe'].Success) { $match.Groups['exe'].Value }
        }
    }
)
$downloadRoot = Join-Path $env:TEMP 'WinGet'
if (Test-Path -LiteralPath $downloadRoot) {
    $installers += @(Get-ChildItem -LiteralPath $downloadRoot -Filter '*.exe' -Recurse -File |
        Where-Object FullName -Like '*DstackTEE.PrivateAIProxy*' | Select-Object -ExpandProperty FullName)
}
$report = foreach ($installer in ($installers | Sort-Object -Unique)) {
    "Installer: $installer"
    if (Test-Path -LiteralPath $installer) {
        "Authenticode: $((Get-AuthenticodeSignature -LiteralPath $installer).Status)"
        $stream = Get-Item -LiteralPath $installer -Stream Zone.Identifier -ErrorAction SilentlyContinue
        if ($stream) { Get-Content -LiteralPath $installer -Stream Zone.Identifier }
        else { 'Zone.Identifier is absent' }
        $active = @($processes | Where-Object { $_.ExecutablePath -eq $installer -or $_.Name -eq [IO.Path]::GetFileName($installer) })
        if ($active) { $active | ConvertTo-Json -Depth 3 }
        else { 'No process has this executable path' }
    } else {
        'Installer file is absent'
    }
}
if (!$report) { $report = @('No WinGet installer path was found') }
$report | Set-Content (Join-Path $OutputDirectory 'installer-zone.txt')
