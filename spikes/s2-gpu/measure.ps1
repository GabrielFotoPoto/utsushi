# Mesure d'une lecture : lance `play`, echantillonne chaque seconde les compteurs GPU Windows
# (\GPU Engine) du principal et du fils, puis affiche la ligne RESULT et la moyenne par moteur.
# Usage : .\measure.ps1 -File media\h264-1080p60.mp4 -Loops 6 -Paced [-Extra "--pool 5"] [-Label x]
param(
  [Parameter(Mandatory)][string]$File,
  [int]$Loops = 6,
  [switch]$Paced,
  [string]$Extra = "",
  [string]$Label = ""
)
$exe = Join-Path $PSScriptRoot "target\release\utsushi-spike-s2.exe"
$out = New-TemporaryFile
$err = New-TemporaryFile
$argList = @('play', '--file', $File, '--loops', $Loops) + @($Extra -split ' ' | Where-Object { $_ })
if ($Paced) { $argList += '--paced' }
$p = Start-Process $exe -ArgumentList $argList -PassThru -NoNewWindow -RedirectStandardOutput $out -RedirectStandardError $err
$rows = @()
while (-not $p.HasExited) {
  $kids = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id)" -ErrorAction SilentlyContinue | ForEach-Object { $_.ProcessId })
  if ($kids.Count -eq 0) { Start-Sleep -Milliseconds 200; continue }   # le fils n'est pas encore la
  $s = (Get-Counter '\GPU Engine(*)\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples
  foreach ($x in $s) {
    if ($x.InstanceName -match 'pid_(\d+)_.*engtype_(.+)$') {
      $pid_ = [int]$Matches[1]
      $role = if ($pid_ -eq $p.Id) { 'principal' } elseif ($kids -contains $pid_) { 'fils' } else { $null }
      if ($role) { $rows += [pscustomobject]@{ t = [int][double]::Parse((Get-Date -UFormat %s)); role = $role; eng = $Matches[2]; v = $x.CookedValue } }
    }
  }
}
$p.WaitForExit()
Get-Content $err | Select-Object -Last 3
Get-Content $out | Where-Object { $_ -like 'RESULT*' }
# Somme par instant, puis moyenne sur les instants ou le moteur est actif (>0), et maximum.
$rows | Group-Object role, eng, t | ForEach-Object {
  [pscustomobject]@{ role = $_.Group[0].role; eng = $_.Group[0].eng; t = $_.Group[0].t; v = ($_.Group | Measure-Object v -Sum).Sum }
} | Group-Object role, eng | ForEach-Object {
  $n = ($rows | Where-Object { $_.t } | Select-Object -ExpandProperty t -Unique).Count
  $vals = $_.Group | ForEach-Object { $_.v }
  $mean = ($vals | Measure-Object -Sum).Sum / [Math]::Max($n, 1)
  $max = ($vals | Measure-Object -Maximum).Maximum
  if ($max -gt 0.05) { "GPU {0} {1} {2}: moyenne {3:N1} % (max {4:N1} %) sur {5} s" -f $Label, $_.Group[0].role, $_.Group[0].eng, $mean, $max, $n }
} | Sort-Object
Remove-Item $out, $err -ErrorAction SilentlyContinue
