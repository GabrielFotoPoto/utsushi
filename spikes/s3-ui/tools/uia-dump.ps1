# Affiche l'arbre UI Automation d'une fenêtre : rôle, nom, valeur, patterns, états. Lecture seule.
param([Parameter(Mandatory)][string]$Title, [int]$Depth = 8)
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::RootElement
$cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $Title)
$win = $root.FindFirst([System.Windows.Automation.TreeScope]::Children, $cond)
if (-not $win) { Write-Error "fenêtre introuvable : $Title"; exit 1 }
function Dump($el, $level) {
    $c = $el.Current
    $pats = ($el.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName -replace 'PatternIdentifiers.Pattern','' }) -join ','
    $val = ''
    $o = $null
    if ($el.TryGetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern, [ref]$o)) {
        $val = " range=$($o.Current.Value) [$($o.Current.Minimum)..$($o.Current.Maximum)] step=$($o.Current.SmallChange)"
    }
    if ($el.TryGetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern, [ref]$o)) { $val += " value='$($o.Current.Value)'" }
    if ($el.TryGetCurrentPattern([System.Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$o)) { $val += " expand=$($o.Current.ExpandCollapseState)" }
    if ($el.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$o)) { $val += " selected=$($o.Current.IsSelected)" }
    $live = ''
    try { $live = $el.GetCurrentPropertyValue([System.Windows.Automation.AutomationProperty]::LookupById(30135)) } catch { $live = 'n/a' }
    $full = ''
    try { $full = $el.GetCurrentPropertyValue([System.Windows.Automation.AutomationProperty]::LookupById(30159)) } catch { $full = 'n/a' }
    $desc = $el.GetCurrentPropertyValue([System.Windows.Automation.AutomationElement]::HelpTextProperty)
    '{0}{1} name=''{2}''{3} focusable={4} focused={5} desc=''{6}'' live={7} patterns=[{8}]' -f ('  ' * $level), $c.ControlType.ProgrammaticName.Replace('ControlType.', ''), $c.Name, $val, $c.IsKeyboardFocusable, $c.HasKeyboardFocus, $full, $live, $pats
    if ($level -lt $Depth) {
        $kids = $el.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)
        foreach ($k in $kids) { Dump $k ($level + 1) }
    }
}
Dump $win 0
