namespace Ets2SpotifyRadio.Diagnostics;

/// <summary>Простой журнал: logs\radio.log рядом с exe (или в %APPDATA%, если папка только для чтения).</summary>
public static class Log
{
    private static readonly object Lock = new();
    private static readonly Queue<string> Recent = new();
    private static string? _path;

    public static string? FilePath => _path ??= PickPath();

    private static string? PickPath()
    {
        foreach (var dir in new[] { Path.Combine(AppContext.BaseDirectory, "logs"), Path.Combine(AppConfig.Dir, "logs") })
        {
            try
            {
                Directory.CreateDirectory(dir);
                var p = Path.Combine(dir, "radio.log");
                File.AppendAllText(p, "");
                return p;
            }
            catch { }
        }
        return null;
    }

    public static void Write(string message)
    {
        var line = $"{DateTime.Now:yyyy-MM-dd HH:mm:ss.fff}  {message}";
        lock (Lock)
        {
            Recent.Enqueue(line);
            while (Recent.Count > 60) Recent.Dequeue();
            try
            {
                var p = FilePath;
                if (p == null) return;
                var fi = new FileInfo(p);
                if (fi.Exists && fi.Length > 2_000_000) File.Move(p, p + ".old", true);
                File.AppendAllText(p, line + Environment.NewLine);
            }
            catch { }
        }
    }

    public static string[] Tail()
    {
        lock (Lock) return Recent.ToArray();
    }
}
