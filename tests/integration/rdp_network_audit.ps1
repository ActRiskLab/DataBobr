$ErrorActionPreference = "Continue"
$repoRoot = if ($env:DATABOBR_ROOT) { $env:DATABOBR_ROOT } else { (Resolve-Path "$PSScriptRoot\..\..").Path }
$exe = if ($env:DATABOBR_EXE) { $env:DATABOBR_EXE } else { "$repoRoot\src-tauri\target\release\databobr.exe" }
$outDir = if ($env:DATABOBR_TEST_OUT) { $env:DATABOBR_TEST_OUT } else { "$repoRoot\tests\integration\.out" }
$dataDir = "$outDir\tmp_config_gui"
$wvDir = "$outDir\tmp_webview2"

if (Test-Path $dataDir) { Remove-Item -Recurse -Force $dataDir }
if (Test-Path $wvDir) { Remove-Item -Recurse -Force $wvDir }
New-Item -ItemType Directory -Force -Path $outDir, $dataDir, $wvDir | Out-Null

# Minimal config (note: leaving autoCheckUpdatesOnStartup true here to observe actual default egress!)
@'
{
  "showWelcome": false,
  "mcpReadonlyDefault": true
}
'@ | Set-Content -Path "$dataDir\config.json" -Encoding UTF8

$env:DATABOBR_DATA_DIR = $dataDir
$env:TABULARIS_DATA_DIR = $dataDir
$env:TABULARIS_DISABLE_PLUGIN_AUTO_INSTALL = "1"
$env:TABULARIS_SECRET_STORE = "file"
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--disable-gpu --disable-gpu-compositing"
$env:WEBVIEW2_USER_DATA_FOLDER = $wvDir

Write-Output "Starting $exe with --disable-gpu --disable-gpu-compositing..."
$proc = Start-Process -FilePath $exe -PassThru

$allOutbound = @()
$allListen = @()

for ($i = 0; $i -lt 15; $i++) {
    Start-Sleep -Seconds 1
    $treePids = @($proc.Id) + (Get-CimInstance Win32_Process | Where-Object { $_.ParentProcessId -eq $proc.Id } | Select-Object -ExpandProperty ProcessId)
    # Also include grandchildren (WebView2 renderer/network processes)
    $grandPids = Get-CimInstance Win32_Process | Where-Object { $treePids -contains $_.ParentProcessId } | Select-Object -ExpandProperty ProcessId
    $allPids = ($treePids + $grandPids) | Where-Object { $_ } | Select-Object -Unique

    $conns = Get-NetTCPConnection -ErrorAction SilentlyContinue | Where-Object { $allPids -contains $_.OwningProcess }
    foreach ($c in $conns) {
        $pname = (Get-Process -Id $c.OwningProcess -ErrorAction SilentlyContinue).ProcessName
        $entry = "$($c.State) | $pname ($($c.OwningProcess)) | $($c.LocalAddress):$($c.LocalPort) -> $($c.RemoteAddress):$($c.RemotePort)"
        if ($c.State -eq 'Listen') {
            if ($allListen -notcontains $entry) { $allListen += $entry }
        } else {
            if ($allOutbound -notcontains $entry) { $allOutbound += $entry }
        }
    }
}

$treePids = @($proc.Id) + (Get-CimInstance Win32_Process | Where-Object { $_.ParentProcessId -eq $proc.Id } | Select-Object -ExpandProperty ProcessId)
$grandPids = Get-CimInstance Win32_Process | Where-Object { $treePids -contains $_.ParentProcessId } | Select-Object -ExpandProperty ProcessId
$allPids = ($treePids + $grandPids) | Where-Object { $_ } | Select-Object -Unique

$procs = Get-Process -Id $allPids -ErrorAction SilentlyContinue | Select-Object ProcessName, Id, @{N='WorkingSetMB';E={[math]::Round($_.WorkingSet64/1MB,2)}}, @{N='PrivateMB';E={[math]::Round($_.PrivateMemorySize64/1MB,2)}}
$totalWS = [math]::Round((($procs | Measure-Object -Property WorkingSetMB -Sum).Sum), 2)
$totalPriv = [math]::Round((($procs | Measure-Object -Property PrivateMB -Sum).Sum), 2)

Write-Output "=== PROCESS TREE & RAM ==="
$procs | Format-Table -AutoSize
Write-Output "Total WorkingSet MB: $totalWS | Total Private MB: $totalPriv | Alive after 15s: $(!$proc.HasExited)"

Write-Output "=== LISTENING PORTS ==="
if ($allListen.Count -eq 0) { Write-Output "NONE (0 listening TCP ports)" } else { $allListen }

Write-Output "=== OBSERVED TCP CONNECTIONS ==="
if ($allOutbound.Count -eq 0) { Write-Output "NONE" } else { $allOutbound }

# Clean shutdown
foreach ($pidToKill in ($allPids | Sort-Object -Descending)) {
    Stop-Process -Id $pidToKill -Force -ErrorAction SilentlyContinue
}

$report = @{
    alive_after_15s = (!$proc.HasExited)
    total_working_set_mb = $totalWS
    total_private_mb = $totalPriv
    processes = $procs
    listening_ports = $allListen
    tcp_connections = $allOutbound
}
$report | ConvertTo-Json -Depth 4 | Set-Content -Path "$outDir\rdp_audit_results.json" -Encoding UTF8
