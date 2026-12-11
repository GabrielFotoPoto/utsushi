# Mesure comparee des deux compositions : n executions par cas, mediane de chaque colonne.
# Cas : interface seule (sans video), H.264 1080p60, H.264 4K30. Les chiffres viennent de la ligne RESULT de `play`.
param([string]$Exe = ".\target\release\utsushi-spike-s4.exe", [int]$Runs = 5, [int]$Seconds = 10, [string]$Out = "mesures.txt", [int[]]$Only = @(0, 1, 2))
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function Median($a) { $s = @($a | Sort-Object); $s[[int][math]::Floor(($s.Count - 1) / 2)] }
$cases = @(
    @{ name = 'interface seule'; args = '' },
    @{ name = 'H.264 1080p60'; args = '--file media\h264-1080p60.mp4 --loops 4' },
    @{ name = 'H.264 4K30'; args = '--file media\h264-4k30.mp4 --loops 6' })
$cols = 't_window_ms', 't_video_ms', 'frames', 'dropped', 'fps', 'cpu_parent_pct', 'cpu_child_pct', 'cpu_total_pct', 'parent_ws_mb', 'parent_priv_mb', 'child_ws_mb', 'child_priv_mb'
$log = @(); function Say($s) { $s; $script:log += $s }
Say ("mode | cas | " + ($cols -join ' | '))
foreach ($case in $cases[$Only]) {
    foreach ($mode in 'a', 'b') {
        $rows = @()
        1..$Runs | ForEach-Object {
            $line = (& $Exe play --mode $mode --seconds $Seconds ($case.args -split ' ' | Where-Object { $_ }) 2>$null | Select-String '^RESULT').Line
            if ($line) { $h = @{}; ($line -replace '^RESULT ', '') -split ' ' | ForEach-Object { $k, $v = $_ -split '='; $h[$k] = $v }; $rows += , $h }
            Start-Sleep -Milliseconds 800
        }
        $vals = $cols | ForEach-Object { $c = $_; Median ($rows | ForEach-Object { [double]$_[$c] }) }
        Say ("$mode | $($case.name) | " + (($vals | ForEach-Object { '{0:0.#}' -f $_ }) -join ' | ') + " | (n=$($rows.Count))")
    }
}
Set-Content -Path $Out -Value $log -Encoding utf8
