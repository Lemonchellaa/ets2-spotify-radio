using System.Runtime.InteropServices;

namespace Ets2SpotifyRadio.Platform;

/// <summary>
/// Глобальные горячие клавиши (работают и когда игра на переднем плане):
/// Ctrl+Alt+→ следующий трек, Ctrl+Alt+← предыдущий, Ctrl+Alt+L — в любимые, Ctrl+Alt+P — пауза/продолжить.
/// </summary>
public sealed class Hotkeys : NativeWindow, IDisposable
{
    public enum HotkeyAction { Next = 1, Previous = 2, Like = 3, PlayPause = 4 }

    private const int WM_HOTKEY = 0x0312;
    private const uint MOD_ALT = 1, MOD_CONTROL = 2, MOD_NOREPEAT = 0x4000;
    private readonly List<int> _registered = [];

    public event System.Action<HotkeyAction>? Pressed;

    public Hotkeys() => CreateHandle(new CreateParams());

    public void Enable(bool on)
    {
        foreach (var id in _registered) UnregisterHotKey(Handle, id);
        _registered.Clear();
        if (!on) return;
        Reg(HotkeyAction.Next, Keys.Right);
        Reg(HotkeyAction.Previous, Keys.Left);
        Reg(HotkeyAction.Like, Keys.L);
        Reg(HotkeyAction.PlayPause, Keys.P);
    }

    private void Reg(HotkeyAction a, Keys key)
    {
        if (RegisterHotKey(Handle, (int)a, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, (uint)key))
            _registered.Add((int)a);
    }

    protected override void WndProc(ref Message m)
    {
        if (m.Msg == WM_HOTKEY) Pressed?.Invoke((HotkeyAction)m.WParam.ToInt32());
        base.WndProc(ref m);
    }

    public void Dispose()
    {
        Enable(false);
        DestroyHandle();
    }

    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool RegisterHotKey(IntPtr hWnd, int id, uint fsModifiers, uint vk);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool UnregisterHotKey(IntPtr hWnd, int id);
}
