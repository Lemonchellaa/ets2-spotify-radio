using Ets2SpotifyRadio.UI;

namespace Ets2SpotifyRadio;

internal static class Program
{
    private const string MutexName = "Local\\ETS2SpotifyRadio.Single";
    private const string ShowEventName = "Local\\ETS2SpotifyRadio.Show";

    [STAThread]
    private static int Main(string[] args)
    {
        if (args.Length > 0 && args[0] == "--tone")
        {
            Diagnostics.SelfTest.PlayTone(args.Length > 1 ? int.Parse(args[1]) : 10);
            return 0;
        }
        if (args.Length > 0 && args[0] == "--selftest")
        {
            var r = Diagnostics.SelfTest.Run();
            File.WriteAllText(Path.Combine(AppContext.BaseDirectory, "selftest.txt"), r);
            return 0;
        }

        using var mutex = new Mutex(true, MutexName, out bool first);
        if (!first)
        {
            // Уже запущено — просто показываем окно первой копии.
            try { using var ev = EventWaitHandle.OpenExisting(ShowEventName); ev.Set(); } catch { }
            return 0;
        }

        bool startHidden = args.Contains("--tray");
        ApplicationConfiguration.Initialize();

        var cfg = AppConfig.Load();
        bool firstRun = !File.Exists(Path.Combine(AppConfig.Dir, "config.json"));
        cfg.Save();
        if (firstRun && cfg.StartWithWindows)
        {
            try { Platform.Autostart.Set(true); } catch { }
        }

        using var svc = new RadioService(cfg);
        svc.Start();
        var form = new MainForm(svc);

        using var showEvent = new EventWaitHandle(false, EventResetMode.AutoReset, ShowEventName);
        var waiter = new Thread(() =>
        {
            while (showEvent.WaitOne())
                try { form.BeginInvoke(form.ShowWindow); } catch { }
        }) { IsBackground = true };
        waiter.Start();

        if (!startHidden) form.Show();
        else _ = form.Handle; // создаём окно скрытым, чтобы работали BeginInvoke и горячие клавиши
        Application.Run();
        return 0;
    }
}
