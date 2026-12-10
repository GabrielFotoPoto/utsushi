app-title = Utsushi player (spike S3)
play = Play
pause = Pause
seek = Playback position
volume = Volume
tracks = Audio tracks
tracks-count = { $count ->
    [0] No track
    [one] { $count } track available
   *[other] { $count } tracks available
}
track-main = French 5.1
track-original = English stereo
track-comment = Director's commentary
language-button = Language: English
theme-button = Theme
bitrate = Bitrate: video { $video } Mb/s, audio { $audio } kb/s
position-text = { $current } of { $total }
volume-text = { $percent } percent
status-theme-ok = Theme applied: { $name }
status-theme-refused = Theme refused: { $reason }
