# Essai C37 : lance le spike et, a chaque jalon (`PHASE <nom>` sur sa sortie), lit l'arbre UI Automation de
# la barre possedee, prend des captures et agit par UI Automation (Invoke, SetValue). AUCUNE touche n'est
# envoyee : les actions visent le processus du spike seulement (garde sur le ProcessId avant chaque action).
# Resultats : captures/essai.log et captures/*.png.
param([string]$Exe = (Join-Path $PSScriptRoot '..\target\release\utsushi-spike-c37.exe'))
$ErrorActionPreference = 'Stop'
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();' -Name Dpi -Namespace Win32
[Win32.Dpi]::SetProcessDPIAware() | Out-Null  # coordonnees physiques, comme le spike
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h); [DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr h, IntPtr dc); [DllImport("gdi32.dll")] public static extern bool BitBlt(IntPtr d, int x, int y, int w, int h, IntPtr s, int sx, int sy, int rop);' -Name Gdi -Namespace Win32
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$out = Join-Path $PSScriptRoot '..\captures'
New-Item -ItemType Directory -Force $out | Out-Null
$log = Join-Path $out 'essai.log'
$stdout = Join-Path $out 'spike-stdout.txt'
Remove-Item $log, $stdout -ErrorAction SilentlyContinue

function Write-Log([string]$Text) { $Text | Tee-Object -FilePath $log -Append }

$AE = [System.Windows.Automation.AutomationElement]
$TS = [System.Windows.Automation.TreeScope]

function Get-Windows([int]$ProcessId) {
    $cond = New-Object System.Windows.Automation.PropertyCondition($AE::ProcessIdProperty, $ProcessId)
    $AE::RootElement.FindAll($TS::Children, $cond)
}

function Show-Tree($Element, [int]$Depth = 0) {
    $c = $Element.Current
    $patterns = ($Element.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName -replace 'Identifiers\.Pattern', '' }) -join ','
    Write-Log ("{0}{1} name='{2}' focusable={3} focused={4} patterns=[{5}]" -f ('  ' * $Depth), ($c.ControlType.ProgrammaticName -replace 'ControlType\.', ''), $c.Name, $c.IsKeyboardFocusable, $c.HasKeyboardFocus, $patterns)
    $walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker
    for ($child = $walker.GetFirstChild($Element); $child; $child = $walker.GetNextSibling($child)) {
        Show-Tree $child ($Depth + 1)
    }
}

function Save-Region([int]$X, [int]$Y, [int]$W, [int]$H, [string]$Name) {
    $bmp = New-Object System.Drawing.Bitmap($W, $H)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    # BitBlt avec CAPTUREBLT : inclut les fenetres en couches, que CopyFromScreen omet.
    $hdc = $g.GetHdc(); $screen = [Win32.Gdi]::GetDC([IntPtr]::Zero)
    [Win32.Gdi]::BitBlt($hdc, 0, 0, $W, $H, $screen, $X, $Y, 0x40CC0020) | Out-Null
    [Win32.Gdi]::ReleaseDC([IntPtr]::Zero, $screen) | Out-Null; $g.ReleaseHdc($hdc)
    $path = Join-Path $out $Name
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    Write-Log "capture $Name ${W}x${H} a ($X,$Y)"
}

$proc = Start-Process -FilePath $Exe -PassThru -RedirectStandardOutput $stdout -WindowStyle Normal
Write-Log "spike lance, pid $($proc.Id)"
$seen = @{}
$deadline = (Get-Date).AddSeconds(60)
while (-not $proc.HasExited -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 200
    $lines = @(Get-Content $stdout -ErrorAction SilentlyContinue)
    foreach ($line in $lines) {
        if ($line -notmatch '^PHASE (\S+)' -or $seen.ContainsKey($Matches[1])) { continue }
        $phase = $Matches[1]
        $seen[$phase] = $true
        Write-Log "=== $phase ==="
        if ($proc.HasExited) { break }
        $windows = Get-Windows $proc.Id
        Write-Log ("fenetres de premier niveau du processus : {0}" -f (($windows | ForEach-Object { "'" + $_.Current.Name + "'" }) -join ' ; '))
        $main = $windows | Where-Object { $_.Current.Name -like '*lecteur*' } | Select-Object -First 1
        $winCond = New-Object System.Windows.Automation.PropertyCondition($AE::ControlTypeProperty, [System.Windows.Automation.ControlType]::Window)
        $owned = $main.FindAll($TS::Descendants, $winCond)
        Write-Log ("fenetres possedees vues sous la fenetre du lecteur : {0}" -f (($owned | ForEach-Object { "'" + $_.Current.Name + "'" }) -join ' ; '))
        if ($phase -eq 'baseline') { Show-Tree $main }
        $focused = $AE::FocusedElement
        Write-Log ("focus UI Automation : name='{0}' pid={1} (spike : {2})" -f $focused.Current.Name, $focused.Current.ProcessId, $proc.Id)
        $candidates = @($owned) + @($windows | Where-Object { $_.Current.Name -notlike '*lecteur*' })
        $bar = $candidates | Where-Object { $_.Current.Name -like '*barre*' } | Select-Object -First 1
        if (-not $bar -and $phase -ne 'baseline') { $bar = $candidates | Select-Object -First 1 }
        if ($bar -and $phase -ne 'baseline') { Show-Tree $bar }
        if ($bar) {
            $r = $bar.Current.BoundingRectangle
            Write-Log ("barre : {0},{1} {2}x{3}" -f [int]$r.X, [int]$r.Y, [int]$r.Width, [int]$r.Height)
            if ($phase -in 'bar-windowed', 'fullscreen') {
                # La barre et 300 pixels de video au-dessus d'elle.
                Save-Region ([int]$r.X) ([Math]::Max(0, [int]$r.Y - 300)) ([Math]::Max([int]$r.Width, 400)) ([int]$r.Height + 300) "$phase.png"
            }
        }
        if ($phase -eq 'bar-focused' -and $bar -and $bar.Current.ProcessId -eq $proc.Id) {
            # Actions UI Automation sur la barre (sans clavier ni souris) : Invoke du bouton, SetValue du curseur.
            $buttonCond = New-Object System.Windows.Automation.AndCondition(
                (New-Object System.Windows.Automation.PropertyCondition($AE::ControlTypeProperty, [System.Windows.Automation.ControlType]::Button)),
                (New-Object System.Windows.Automation.PropertyCondition($AE::ProcessIdProperty, $proc.Id)))
            $button = $bar.FindFirst($TS::Descendants, $buttonCond)
            if ($button) {
                Write-Log "Invoke sur le bouton '$($button.Current.Name)'"
                $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
            }
            $sliderCond = New-Object System.Windows.Automation.PropertyCondition($AE::ControlTypeProperty, [System.Windows.Automation.ControlType]::Slider)
            $slider = $bar.FindFirst($TS::Descendants, $sliderCond)
            if ($slider) {
                $range = $slider.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern)
                Write-Log ("curseur '{0}' valeur {1} (min {2}, max {3})" -f $slider.Current.Name, $range.Current.Value, $range.Current.Minimum, $range.Current.Maximum)
                $range.SetValue(120)
                Start-Sleep -Milliseconds 300
                Write-Log "SetValue(120) -> valeur lue : $($slider.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).Current.Value)"
            }
        }
    }
}
if (-not $proc.HasExited) { $proc.Kill() }
$proc.WaitForExit()
Write-Log "sortie du spike : code $($proc.ExitCode)"
Write-Log '--- sortie standard du spike ---'
Get-Content $stdout | Where-Object { $_ -match '^(C37|EVENT)' } | ForEach-Object { Write-Log $_ }
