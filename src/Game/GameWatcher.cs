using System.Diagnostics;

namespace Ets2SpotifyRadio.Game;

/// <summary>Раз в 2 секунды проверяет, запущены ли ETS2 / ATS. Почти не тратит ресурсов.</summary>
public sealed class GameWatcher : IDisposable
{
    private static readonly string[] GameProcesses = ["eurotrucks2", "amtrucks"];
    private readonly System.Threading.Timer _timer;
    private bool _running;

    public event Action? GameStarted;
    public event Action? GameExited;

    public bool IsRunning => _running;

    public GameWatcher()
    {
        _timer = new System.Threading.Timer(_ => Tick(), null, 500, 2000);
    }

    public static bool AnyGameRunning() => GameProcesses.Any(n =>
    {
        var ps = Process.GetProcessesByName(n);
        foreach (var p in ps) p.Dispose();
        return ps.Length > 0;
    });

    private void Tick()
    {
        bool now = AnyGameRunning();
        if (now == _running) return;
        _running = now;
        if (now) GameStarted?.Invoke(); else GameExited?.Invoke();
    }

    public void Dispose() => _timer.Dispose();
}
