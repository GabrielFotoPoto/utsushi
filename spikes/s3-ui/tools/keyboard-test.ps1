# Pilotage au clavier seul d'une instance de la fenêtre factice, observé par UI Automation.
param([string]$Exe = ".\target\release\utsushi-spike-s3-ui.exe", [string]$Title = "Lecteur Utsushi (spike S3)")
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, System.Windows.Forms
$p = Start-Process -PassThru $Exe
Start-Sleep 2
function Focused {
    $f = [System.Windows.Automation.AutomationElement]::FocusedElement
    $o = $null; $v = ''
    if ($f.TryGetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern, [ref]$o)) { $v = " valeur=$([math]::Round($o.Current.Value,1))" }
    if ($f.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$o)) { $v += " etat=$($o.Current.ExpandCollapseState)" }
    "{0} '{1}'{2}" -f $f.Current.ControlType.ProgrammaticName.Replace('ControlType.',''), $f.Current.Name, $v
}
# Garde : aucune touche n'est envoyée si le focus n'est pas dans NOTRE processus (jamais d'effet sur une autre application).
function Key($keys, $label) {
    for ($try = 0; [System.Windows.Automation.AutomationElement]::FocusedElement.Current.ProcessId -ne $p.Id; $try++) {
        if ($try -ge 2) { throw "focus hors de la fenêtre du spike avant '$label' : arrêt, aucune touche envoyée" }
        $script:w.SetFocus(); Start-Sleep -Milliseconds 300   # ramène NOTRE fenêtre, puis revérifie
    }
    [System.Windows.Forms.SendKeys]::SendWait($keys); Start-Sleep -Milliseconds 350; "{0,-22} -> {1}" -f $label, (Focused)
}
try {
    $script:w = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst('Children', (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $Title)))
    $script:w.SetFocus(); Start-Sleep -Milliseconds 400
    "depart                 -> $(Focused)"
    function GoTo($prefix) { for ($i = 0; $i -lt 9 -and -not (Focused).Contains("'$prefix"); $i++) { Key '{TAB}' "Tab vers $prefix" | Out-Null }; "atteint : $(Focused)" }
    "--- ordre de Tab (un tour complet, puis retour au debut)"
    1..7 | ForEach-Object { Key '{TAB}' "Tab" }
    "--- Maj+Tab"
    Key '+{TAB}' 'Maj+Tab'; Key '+{TAB}' 'Maj+Tab'
    "--- curseur de position : Droite x2, Gauche, Fin, Debut"
    GoTo 'Position'
    Key '{RIGHT}' 'Droite'; Key '{RIGHT}' 'Droite'; Key '{LEFT}' 'Gauche'; Key '{END}' 'Fin'; Key '{HOME}' 'Debut'
    "--- bouton lecture : Espace puis Entree (le nom alterne Lecture / Pause)"
    GoTo 'Lecture'
    Key ' ' 'Espace'; Key '{ENTER}' 'Entree'
    "--- volume : Gauche x2, Fin"
    GoTo 'Volume'
    Key '{LEFT}' 'Gauche'; Key '{LEFT}' 'Gauche'; Key '{END}' 'Fin'
    "--- pistes audio : ouvre, Bas, Bas, Haut, Entree ; puis rouvre et Echap"
    GoTo 'Pistes'
    Key '{ENTER}' 'Entree (ouvre)'; Start-Sleep -Milliseconds 400
    Key '{DOWN}' 'Bas'; Key '{DOWN}' 'Bas'; Key '{UP}' 'Haut'; Key '{ENTER}' 'Entree (choisit)'
    Key '{ENTER}' 'Entree (rouvre)'; Start-Sleep -Milliseconds 400; Key '{ESC}' 'Echap'
    "--- langue puis theme (Entree)"
    GoTo 'Langue'
    Key '{ENTER}' 'Entree (langue)'
    GoTo 'Th'
    Key '{ENTER}' 'Entree (theme)'
} catch { "ARRET : $_" } finally { $p | Stop-Process }
