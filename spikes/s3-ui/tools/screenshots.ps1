# Captures de la fenêtre factice (dossier captures/). Même garde que keyboard-test.ps1 : aucune touche si le focus n'est pas chez nous.
param([string]$Exe = ".\target\release\utsushi-spike-s3-ui.exe")
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms
$AE = [System.Windows.Automation.AutomationElement]
function Shot($appArgs, $out, $keys) {
    $p = Start-Process -PassThru $Exe -ArgumentList $appArgs
    try {
        Start-Sleep 2
        $w = $AE::RootElement.FindFirst('Children', (New-Object System.Windows.Automation.PropertyCondition($AE::ProcessIdProperty, $p.Id)))
        $w.SetFocus(); Start-Sleep -Milliseconds 500
        foreach ($k in $keys) {
            if ($AE::FocusedElement.Current.ProcessId -ne $p.Id) { $w.SetFocus(); Start-Sleep -Milliseconds 300 }
            if ($AE::FocusedElement.Current.ProcessId -ne $p.Id) { throw "focus perdu : arrêt" }
            [System.Windows.Forms.SendKeys]::SendWait($k); Start-Sleep -Milliseconds 350
        }
        try { $w.SetFocus() } catch { }; Start-Sleep -Milliseconds 400   # déjà au premier plan : sans conséquence
        .\tools\screenshot.ps1 -Title $w.Current.Name -Out $out
    } finally { $p | Stop-Process }
}
New-Item -ItemType Directory -Force captures | Out-Null
Shot @('--autoplay') 'captures/fr-sombre-liste-pistes.png' @('{TAB}','{TAB}','{TAB}','{TAB}','{ENTER}','{DOWN}')
Shot @('--autoplay','--lang','ar') 'captures/ar-droite-a-gauche.png' @('{TAB}')
Shot @('--lang','en','--theme','themes/high-contrast.toml') 'captures/en-contraste-eleve.png' @('{TAB}','{TAB}','{TAB}')
