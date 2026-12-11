# Capture de la fenêtre par son titre (copie de l'écran dans le rectangle de la fenêtre).
param([Parameter(Mandatory)][string]$Title, [Parameter(Mandatory)][string]$Out)
Add-Type -AssemblyName UIAutomationClient, System.Drawing
$root = [System.Windows.Automation.AutomationElement]::RootElement
$cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $Title)
$win = $root.FindFirst([System.Windows.Automation.TreeScope]::Children, $cond)
$r = $win.Current.BoundingRectangle
$bmp = New-Object System.Drawing.Bitmap([int]$r.Width, [int]$r.Height)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen([int]$r.X, [int]$r.Y, 0, 0, $bmp.Size)
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
"$Out $([int]$r.Width)x$([int]$r.Height)"
