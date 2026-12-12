# Mesure du CPU et de la memoire (mode bench) : N tours, chacun = une execution avec superposition puis une execution
# temoin sans superposition (memes phases, aucune fenetre de superposition). Le programme ne mesure que son
# propre processus : aucune touche, aucune souris, aucune capture. Resume : captures/bench/resume.txt
param([int]$Tours = 5, [string]$Exe = "target/release/utsushi-spike-s73.exe", [string]$Sortie = "captures/bench", [string]$Variante = "blur")
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force $Sortie | Out-Null
$env:S73_TOPMOST = '1'; $env:S73_VARIANT = $Variante
$lignes = @()
for ($i = 1; $i -le $Tours; $i++) {
    foreach ($mode in @('avec', 'temoin')) {
        if ($mode -eq 'temoin') { $env:S73_BENCH_NOOVERLAY = '1' } else { Remove-Item Env:S73_BENCH_NOOVERLAY -ErrorAction SilentlyContinue }
        $journal = Join-Path $Sortie "tour$i-$mode.log"
        $p = Start-Process -FilePath $Exe -ArgumentList 'bench' -RedirectStandardOutput $journal -PassThru -WindowStyle Normal
        if (-not $p.WaitForExit(150000)) { $p.Kill(); "tour $i $mode : depassement de delai" }
        Get-Content $journal | Where-Object { $_ -like 'BENCH phase=*' } | ForEach-Object { $lignes += "$mode $i $_" }
    }
}
Remove-Item Env:S73_BENCH_NOOVERLAY -ErrorAction SilentlyContinue
$lignes | Set-Content (Join-Path $Sortie 'bruts.txt')
function Mediane($v) { $t = @($v | Sort-Object); $t[[int][math]::Floor(($t.Count - 1) / 2)] }
$groupes = $lignes | ForEach-Object {
    $m = [regex]::Match($_, '^(\w+) (\d+) BENCH phase=(\S+) secs=\S+ cpu_pct=(\S+) ws_mb=(\S+) priv_mb=(\S+) fps=(\S+) dropped=(\d+) slow=(\d+) max_gap_ms=(\S+)')
    [pscustomobject]@{ Mode = $m.Groups[1].Value; Phase = $m.Groups[3].Value; Cpu = [double]::Parse($m.Groups[4].Value, [cultureinfo]::InvariantCulture); Ws = [double]::Parse($m.Groups[5].Value, [cultureinfo]::InvariantCulture); Priv = [double]::Parse($m.Groups[6].Value, [cultureinfo]::InvariantCulture); Fps = [double]::Parse($m.Groups[7].Value, [cultureinfo]::InvariantCulture); Dropped = [int]$m.Groups[8].Value; Slow = [int]$m.Groups[9].Value; Gap = [double]::Parse($m.Groups[10].Value, [cultureinfo]::InvariantCulture) }
} | Group-Object Mode, Phase
$resume = $groupes | ForEach-Object {
    $c = $_.Group | ForEach-Object Cpu
    "{0,-30} CPU med {1,5:N1} % (plage {2:N1} a {3:N1})  resid. {4,6:N1} Mo  privee {5,6:N1} Mo  fps {6:N1}  jetees {7}  lentes {8}  ecart max {9:N1} ms  n={10}" -f $_.Name, (Mediane $c), ($c | Measure-Object -Minimum).Minimum, ($c | Measure-Object -Maximum).Maximum, (Mediane ($_.Group | ForEach-Object Ws)), (Mediane ($_.Group | ForEach-Object Priv)), (Mediane ($_.Group | ForEach-Object Fps)), ($_.Group | Measure-Object Dropped -Sum).Sum, ($_.Group | Measure-Object Slow -Sum).Sum, (Mediane ($_.Group | ForEach-Object Gap)), $_.Count
}
$resume | Set-Content (Join-Path $Sortie 'resume.txt')
$resume
