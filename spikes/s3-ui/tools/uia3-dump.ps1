# Arbre UI Automation 3 (COM natif) : description complète, région vivante, rôle ARIA, aide. Lecture seule.
param([Parameter(Mandatory)][string]$Title)
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
[ComImport, Guid("d22108aa-8ac5-49a5-837b-37bbb3d7591e"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IUIAutomationElement {
    void SetFocus(); void GetRuntimeId(); void FindFirst(); 
    [return: MarshalAs(UnmanagedType.Interface)] IUIAutomationElementArray FindAll(int scope, [MarshalAs(UnmanagedType.Interface)] object cond);
    void FindFirstBuildCache(); void FindAllBuildCache(); void BuildUpdatedCache();
    [return: MarshalAs(UnmanagedType.Struct)] object GetCurrentPropertyValue(int id);
}
[ComImport, Guid("14314595-b4bc-4055-95f2-58f2e42c9855"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IUIAutomationElementArray { int get_Length(); [return: MarshalAs(UnmanagedType.Interface)] IUIAutomationElement GetElement(int i); }
[ComImport, Guid("30cbe57d-d9d0-452a-ab13-7ac5ac4825ee"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IUIAutomation {
    void CompareElements(); void CompareRuntimeIds(); void GetRootElement();
    [return: MarshalAs(UnmanagedType.Interface)] IUIAutomationElement ElementFromHandle(IntPtr h);
    void ElementFromPoint(); void GetFocusedElement(); void GetRootElementBuildCache(); void ElementFromHandleBuildCache();
    void ElementFromPointBuildCache(); void GetFocusedElementBuildCache(); void CreateTreeWalker(); void get_ControlViewWalker();
    void get_ContentViewWalker(); void get_RawViewWalker(); void get_RawViewCondition(); void get_ControlViewCondition();
    void get_ContentViewCondition(); void CreateCacheRequest();
    [return: MarshalAs(UnmanagedType.Interface)] object CreateTrueCondition();
}
public static class Uia {
    static string P(IUIAutomationElement e, int id) {
        object v = e.GetCurrentPropertyValue(id);
        return (v is string || v is int || v is bool) ? v.ToString() : "(non pris en charge)";
    }
    public static string[] Dump(IntPtr hwnd) {
        var a = (IUIAutomation)Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("e22ad333-b25f-460c-83d0-0581107395c9")));
        var all = a.ElementFromHandle(hwnd).FindAll(4, a.CreateTrueCondition());
        var r = new string[all.get_Length()];
        for (int i = 0; i < r.Length; i++) {
            var e = all.GetElement(i);
            r[i] = string.Format("{0,-6} name='{1}' fullDescription='{2}' liveSetting={3} help='{4}' ariaRole='{5}' focusable={6}",
                P(e, 30003), P(e, 30005), P(e, 30159), P(e, 30135), P(e, 30013), P(e, 30101), P(e, 30009));
        }
        return r;
    }
}
'@
$cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $Title)
$w = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst([System.Windows.Automation.TreeScope]::Children, $cond)
if (-not $w) { Write-Error "fenêtre introuvable : $Title"; exit 1 }
[Uia]::Dump([IntPtr]$w.Current.NativeWindowHandle)
