app-title = Lecteur Utsushi (spike S3)
play = Lecture
pause = Pause
seek = Position de lecture
volume = Volume
tracks = Pistes audio
tracks-count = { $count ->
    [0] Aucune piste
    [one] { $count } piste disponible
   *[other] { $count } pistes disponibles
}
track-main = Français 5.1
track-original = Anglais stéréo
track-comment = Commentaire du réalisateur
language-button = Langue : français
theme-button = Thème
bitrate = Débit : vidéo { $video } Mb/s, audio { $audio } kb/s
position-text = { $current } sur { $total }
volume-text = { $percent } pour cent
status-theme-ok = Thème appliqué : { $name }
status-theme-refused = Thème refusé : { $reason }
