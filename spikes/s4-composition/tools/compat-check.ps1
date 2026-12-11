# Verifications d'integration (accessibilite, focus, souris, redimensionnement) d'une composition, sans souris ni
# touche systeme hors garde : les touches (Tab, Espace) ne partent que si le focus est dans NOTRE processus.
param([Parameter(Mandatory)][ValidateSet('a', 'b')][string]$Mode, [string]$Exe = ".\target\release\utsushi-spike-s4.exe",
      [string]$File = "media\h264-1080p60.mp4", [string]$Title = "Utsushi S4 (spike)", [string]$Out = "captures")
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, System.Windows.Forms, System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Collections.Generic; using System.Runtime.InteropServices;
public static class W32 {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr p, EnumProc cb, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, int m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    public static List<IntPtr> Children(IntPtr parent) { var r = new List<IntPtr>(); EnumChildWindows(parent, (h, l) => { r.Add(h); return true; }, IntPtr.Zero); return r; }
    public static string Class(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
}
'@
$p = Start-Process -PassThru $Exe -ArgumentList "play --mode $Mode --file $File --loops 6 --seconds 40"
try {
    Start-Sleep 4
    $win = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst('Children', (New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $Title)))
    $hwnd = [IntPtr]$win.Current.NativeWindowHandle
    "mode $Mode : fenetre principale hwnd=$hwnd, fenetres filles Win32 : $(([W32]::Children($hwnd) | ForEach-Object { [W32]::Class($_) }) -join ', ')"
    foreach ($c in [W32]::Children($hwnd)) {
        $r = New-Object W32+RECT; [void][W32]::GetWindowRect($c, [ref]$r)
        $x = [int](($r.L + $r.R) / 2); $y = [int](($r.T + $r.B) / 2)
        $hit = [W32]::SendMessage($c, 0x84, [IntPtr]::Zero, [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)))
        "  fille '$([W32]::Class($c))' $($r.R-$r.L)x$($r.B-$r.T) a ($($r.L),$($r.T)) : WM_NCHITTEST au centre = $hit (-1 = HTTRANSPARENT : la souris traverse jusqu'a Slint)"
    }
    function Focused { $f = [System.Windows.Automation.AutomationElement]::FocusedElement; "{0} '{1}' (pid {2})" -f $f.Current.ControlType.ProgrammaticName.Replace('ControlType.', ''), $f.Current.Name, $f.Current.ProcessId }
    function Key($keys, $label) {
        for ($try = 0; [System.Windows.Automation.AutomationElement]::FocusedElement.Current.ProcessId -ne $p.Id; $try++) {
            if ($try -ge 2) { throw "focus hors de la fenetre du spike avant '$label' : arret, aucune touche envoyee" }
            $win.SetFocus(); Start-Sleep -Milliseconds 300
        }
        [System.Windows.Forms.SendKeys]::SendWait($keys); Start-Sleep -Milliseconds 350; "  {0,-8} -> {1}" -f $label, (Focused)
    }
    $win.SetFocus(); Start-Sleep -Milliseconds 400
    "clavier (garde de focus avant chaque touche) :"
    1..4 | ForEach-Object { Key '{TAB}' 'Tab' }
    Key ' ' 'Espace'
    Key ' ' 'Espace'
    # Redimensionnement : agrandir, capturer, restaurer (motif de fenetre UI Automation, sans souris).
    $wp = $win.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern)
    $wp.SetWindowVisualState('Maximized'); Start-Sleep -Seconds 2
    $r = $win.Current.BoundingRectangle
    $bmp = New-Object System.Drawing.Bitmap([int]$r.Width, [int]$r.Height)
    [System.Drawing.Graphics]::FromImage($bmp).CopyFromScreen([int]$r.X, [int]$r.Y, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $Out "maximise-$Mode.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    "agrandie : $([int]$r.Width)x$([int]$r.Height), capture $Out\maximise-$Mode.png"
    $wp.SetWindowVisualState('Normal')
} catch { "ARRET : $_" } finally { $p | Stop-Process -ErrorAction SilentlyContinue }
