# Matrice du micro-spike 1.2a : chaque cas lance `run` (principal + fils) et resume la sortie du fils en une ligne.
# Usage : .\measure.ps1 [-Seeks 30] ; les videos viennent de `gen` (voir README), dans media\.
param([int]$Seeks = 30)
$ErrorActionPreference = 'Continue'
$exe = Join-Path $PSScriptRoot 'target\release\utsushi-spike-s12a.exe'
$cases = @(
  @{ Name = 'h264-720p30';  File = 'media\h264-720p30.mp4' },
  @{ Name = 'hevc-1080p30'; File = 'media\hevc-1080p30.mp4' },
  @{ Name = 'hevc-4k30';    File = 'media\hevc-4k30.mp4' }
)
$variants = @(
  @{ Label = 'chemin, SetCurrentPosition';       Mode = 'path';   Extra = @() },
  @{ Label = 'poignee, SetCurrentPosition';      Mode = 'handle'; Extra = @() },
  @{ Label = 'chemin, lecteur rouvert';          Mode = 'path';   Extra = @('--reopen') },
  @{ Label = 'poignee, lecteur rouvert';         Mode = 'handle'; Extra = @('--reopen') },
  @{ Label = 'poignee, logiciel (sans DXVA)';    Mode = 'handle'; Extra = @('--hw', '0') },
  @{ Label = 'chemin, logiciel (sans DXVA)';     Mode = 'path';   Extra = @('--hw', '0') },
  @{ Label = 'poignee + droit de chemin retire'; Mode = 'handle'; Extra = @('--deny') },
  @{ Label = 'poignee, AppContainer';            Mode = 'handle'; Extra = @('--ac') },
  @{ Label = 'poignee, AppContainer, rouvert';   Mode = 'handle'; Extra = @('--ac', '--reopen') },
  @{ Label = 'chemin, AppContainer (echec attendu)'; Mode = 'path'; Extra = @('--ac') }
)
foreach ($c in $cases) {
  foreach ($v in $variants) {
    $out = & $exe run --file (Join-Path $PSScriptRoot $c.File) --mode $v.Mode --seeks $Seeks @($v.Extra) 2>&1 | Out-String
    $kv = @{}
    foreach ($l in ($out -split "`r?`n")) { if ($l -match '^([a-z_0-9]+)=(.*)$') { $kv[$Matches[1]] = $Matches[2] } }
    '{0,-13} {1,-36} frames={2} hash={3} gpu={4} wdeny={5} open={6}ms seek={7}ms mem/seek={8}MB handles+={9} offsets={10} live={11} exit={12} {13} {14}' -f `
      $c.Name, $v.Label, $kv['frames'], $kv['first_hash'], $kv['first_frame_in_gpu_texture'], $kv['write_denied'], $kv['open_ms'], `
      $kv['seek_ms_avg'], $kv['private_mb_per_seek'], $kv['handles_growth'], $kv['seek_offsets_sum_100ns'], $kv['live_streams_at_end'], `
      $kv['child_exit'], $kv['path_open_after_deny'], $kv['probe_open_by_path']
  }
}
