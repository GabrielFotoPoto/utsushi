# Mesure comparee des moteurs de la barre du plein ecran (C37) : N executions par option, en tournant (une
# execution de chaque option, puis la suivante) pour que la charge du poste se repartisse ; mediane de chaque colonne.
# Chaque execution dure ~37 s (mode C37_BENCH du spike) ; des fenetres s'affichent sur le bureau.
# Aucune touche, aucune souris. Resultats : captures/bench/bruts.txt (lignes BENCH) et captures/bench/resume.txt.
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\utsushi-spike-c37.exe'),
    [int]$Runs = 5,
    [string[]]$Options = @('software', 'femtovg-wgpu', 'femtovg')
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$out = Join-Path $PSScriptRoot '..\captures\bench'
New-Item -ItemType Directory -Force $out | Out-Null
$utf8 = New-Object Text.UTF8Encoding($false)
function Median($a) { $s = @($a | Sort-Object); if ($s.Count -eq 0) { return $null }; $s[[int][math]::Floor(($s.Count - 1) / 2)] }

$raw = New-Object Collections.Generic.List[string]
function Say([string]$s) { $s; $script:raw.Add($s) }

# Etat du poste pendant la mesure : charge totale et plus gros consommateurs de CPU.
$load = 1..3 | ForEach-Object { (Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'").PercentProcessorTime; Start-Sleep -Seconds 2 }
Say ("poste : charge CPU totale avant mesure = {0:0.0} % (3 echantillons espaces de 2 s)" -f (($load | Measure-Object -Average).Average))
Say ("poste : " + ((Get-Process | Where-Object { $_.ProcessName -ne 'Idle' } | Sort-Object CPU -Descending | Select-Object -First 6 | ForEach-Object { "$($_.ProcessName)" }) -join ', ') + ' (plus gros temps CPU cumule)')

$results = @{}
foreach ($o in $Options) { $results[$o] = New-Object Collections.Generic.List[hashtable] }
for ($run = 1; $run -le $Runs; $run++) {
    foreach ($o in $Options) {
        Remove-Item Env:C37_RENDERER, Env:C37_MIXED -ErrorAction SilentlyContinue
        $env:C37_BENCH = '1'
        switch ($o) {
            'mixed' { $env:C37_RENDERER = 'femtovg'; $env:C37_MIXED = '1' }
            default { $env:C37_RENDERER = $o }
        }
        Say "=== execution $run/$Runs, option $o ==="
        $lines = cmd /c "`"$Exe`" 2>nul" | Where-Object { $_ -match '^(BENCH|C37 (video|mixed))' }
        $lines | ForEach-Object { Say $_ }
        $row = @{}
        foreach ($l in $lines) {
            if ($l -match '^BENCH phase=(\S+) (.*)$') {
                $phase = $Matches[1]
                foreach ($kv in ($Matches[2] -split ' ')) { $k, $v = $kv -split '='; $row["$phase.$k"] = $v }
            } elseif ($l -match '^BENCH appear\.(\w+?)(_ms)?=(\S+)') {
                $row["appear.$($Matches[1])"] = $Matches[3]
            }
        }
        $results[$o].Add($row)
        Start-Sleep -Seconds 2
    }
}
Remove-Item Env:C37_BENCH, Env:C37_RENDERER, Env:C37_MIXED -ErrorAction SilentlyContinue

$phases = 'windowed.no_bar', 'windowed.bar_shown', 'fullscreen.bar_shown', 'fullscreen.bar_hidden'
$cols = 'cpu_pct', 'ws_mb', 'priv_mb', 'dropped', 'slow', 'max_gap_ms'
$sum = New-Object Collections.Generic.List[string]
$sum.Add("option | phase | " + ($cols -join ' | ') + " | n")
foreach ($o in $Options) {
    foreach ($p in $phases) {
        $vals = foreach ($c in $cols) {
            $xs = @($results[$o] | Where-Object { $_.ContainsKey("$p.$c") } | ForEach-Object { [double]::Parse($_["$p.$c"], [Globalization.CultureInfo]::InvariantCulture) })
            $m = Median $xs
            if ($null -eq $m) { 'n/a' } else { '{0:0.#}' -f $m }
        }
        $n = @($results[$o] | Where-Object { $_.ContainsKey("$p.cpu_pct") }).Count
        $sum.Add("$o | $p | " + ($vals -join ' | ') + " | $n")
    }
    foreach ($a in 'first', 'reshow') {
        $all = @($results[$o] | ForEach-Object { $_["appear.$a"] })
        $nums = @($all | Where-Object { $_ -match '^\d+$' } | ForEach-Object { [double]$_ })
        $text = if ($nums.Count -gt 0) { 'mediane {0} ms sur {1} mesures ({2}); autres : {3}' -f (Median $nums), $nums.Count, (($nums | Sort-Object) -join ' '), (($all | Where-Object { $_ -notmatch '^\d+$' }) -join ',') } else { 'aucune apparition : ' + ($all -join ',') }
        $sum.Add("$o | apparition $a | $text")
    }
}
$sum | ForEach-Object { Say $_ }
[IO.File]::WriteAllText((Join-Path $out 'bruts.txt'), (($raw -join "`n") + "`n"), $utf8)
[IO.File]::WriteAllText((Join-Path $out 'resume.txt'), (($sum -join "`n") + "`n"), $utf8)
