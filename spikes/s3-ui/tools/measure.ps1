# Mesures : temps de démarrage (première image) et mémoire / CPU au repos. Plusieurs exécutions, médiane.
param([string]$Exe = ".\target\release\utsushi-spike-s3-ui.exe", [int]$Runs = 7)
[Console]::OutputEncoding = [Text.Encoding]::UTF8
function Median($a) { $s = $a | Sort-Object; $s[[int][math]::Floor(($s.Count - 1) / 2)] }
$first = @(); $wall = @()
1..$Runs | ForEach-Object {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $out = & $Exe --exit-after-first-frame
    $sw.Stop(); $wall += $sw.ElapsedMilliseconds
    $first += [int](($out | Select-String 'premiere_image_ms=(\d+)').Matches[0].Groups[1].Value)
}
"premiere image (in-app, depuis main) ms : mediane $(Median $first)  min $(($first | Measure-Object -Minimum).Minimum)  max $(($first | Measure-Object -Maximum).Maximum)"
"processus complet jusqu'a la sortie ms   : mediane $(Median $wall)  min $(($wall | Measure-Object -Minimum).Minimum)  max $(($wall | Measure-Object -Maximum).Maximum)"
$ws = @(); $priv = @(); $cpu = @(); $thr = @()
1..$Runs | ForEach-Object {
    $p = Start-Process -PassThru $Exe
    Start-Sleep -Seconds 4
    $p.Refresh(); $c0 = $p.TotalProcessorTime.TotalMilliseconds
    Start-Sleep -Seconds 5
    $p.Refresh(); $c1 = $p.TotalProcessorTime.TotalMilliseconds
    $ws += [math]::Round($p.WorkingSet64 / 1MB, 1); $priv += [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
    $cpu += [math]::Round(($c1 - $c0) / 5000 * 100, 2); $thr += $p.Threads.Count
    $p | Stop-Process
}
"memoire residente (WorkingSet) Mo apres 4 s : mediane $(Median $ws)  [$($ws -join ' ')]"
"memoire privee Mo apres 4 s                 : mediane $(Median $priv)  [$($priv -join ' ')]"
"CPU au repos (5 s, lecture arretee, % d'un coeur) : mediane $(Median $cpu)  [$($cpu -join ' ')]"
"threads : $(Median $thr)"
"taille du binaire : $([math]::Round((Get-Item $Exe).Length / 1MB, 1)) Mo"
