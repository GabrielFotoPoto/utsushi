# Actions d'accessibilité (comme le ferait un lecteur d'écran) sur une instance : Invoke, SetValue, Expand, Select.
# Ne dépend pas du focus clavier ni de la fenêtre au premier plan : aucune touche envoyée.
param([string]$Exe = ".\target\release\utsushi-spike-s3-ui.exe", [string]$Title = "Lecteur Utsushi (spike S3)")
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$p = Start-Process -PassThru $Exe
Start-Sleep 2
$AE = [System.Windows.Automation.AutomationElement]; $TS = [System.Windows.Automation.TreeScope]
function Win { $AE::RootElement.FindFirst($TS::Children, (New-Object System.Windows.Automation.PropertyCondition($AE::ProcessIdProperty, $p.Id))) }
function Find($name) { (Win).FindFirst($TS::Descendants, (New-Object System.Windows.Automation.PropertyCondition($AE::NameProperty, $name))) }
function FindLike($prefix) { foreach ($e in (Win).FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition)) { if ($e.Current.Name.StartsWith($prefix)) { return $e } } }
function Names { ((Win).FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName.Replace('ControlType.',''))='$($_.Current.Name)'" }) -join ' | ' }
try {
    "Etat initial : $(Names)"
    (Find 'Lecture').GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep -Milliseconds 300
    "Invoke Lecture -> bouton nomme : $(if (FindLike 'Pause') { 'Pause' } else { 'inchange' })"
    $pos = Find 'Position de lecture'
    $rv = $pos.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern)
    $rv.SetValue(120); Start-Sleep -Milliseconds 300
    "SetValue(120) sur la position -> $((Find 'Position de lecture').GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).Current.Value)"
    $vol = Find 'Volume'; $vol.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).SetValue(35); Start-Sleep -Milliseconds 300
    "SetValue(35) sur le volume -> $((Find 'Volume').GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).Current.Value)"
    (FindLike 'Pistes audio').GetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern).Expand(); Start-Sleep -Milliseconds 400
    "Expand pistes -> $(Names)"
    $item = FindLike 'Anglais'
    foreach ($pat in $item.GetSupportedPatterns()) { "motif du choix de piste : $($pat.ProgrammaticName)" }
    try { $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select() } catch { "Invoke sur l'option : $($_.Exception.Message)" }
    Start-Sleep -Milliseconds 400
    "Apres choix -> $(Names)"
    foreach ($i in 1..3) { (FindLike 'Th').GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep -Milliseconds 400; "Theme x$i -> statut : $((((Win).FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.Name -like 'Th*' -and $_.Current.ControlType.ProgrammaticName -like '*Text' }) | ForEach-Object { $_.Current.Name }))" }
    foreach ($i in 4..6) { (FindLike 'Th').GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep -Milliseconds 400; "Theme x$i -> statut : $((((Win).FindAll($TS::Descendants, [System.Windows.Automation.Condition]::TrueCondition) | Where-Object { $_.Current.Name -like 'Th*' -and $_.Current.ControlType.ProgrammaticName -like '*Text' }) | ForEach-Object { $_.Current.Name }))" }
    foreach ($i in 1..3) { (FindLike @('Langue','Language','اللغة')[($i-1)%3]).GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke(); Start-Sleep -Milliseconds 400; "Langue x$i -> $(Names)" }
} finally { $p | Stop-Process }
