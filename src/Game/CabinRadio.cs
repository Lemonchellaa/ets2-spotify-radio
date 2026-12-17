using System.Diagnostics;
using System.Text;
using System.Text.RegularExpressions;
using Microsoft.Win32;

namespace Ets2SpotifyRadio.Game;

public sealed record CabinRadioState(
    bool PluginInstalled,
    bool DspActive,
    string? Camera,          // "interior" / "exterior" / null
    bool MusicIntegrationOn,
    string? PluginDir,
    string? LauncherPath,
    string? DspHow);         // как определили, что DSP работает (для /status)

/// <summary>
/// Связка с Cabin Radio (3D-акустика кабины, github.com/uawannacry/ets2-spatial-radio и производные).
/// Cabin Radio обрабатывает звук радио игры, а значит — и нашу станцию Spotify. Мы ничего не внедряем,
/// только читаем его файлы: плагин в bin\win_x64\plugins, settings.ini и live-dsp.log.
/// </summary>
public static partial class CabinRadio
{
    private static readonly (string Folder, string Exe)[] Games =
    [
        ("Euro Truck Simulator 2", "eurotrucks2"),
        ("American Truck Simulator", "amtrucks"),
    ];

    public static CabinRadioState Detect(string? configuredLauncher)
    {
        string? pluginDir = null, dll = null;
        foreach (var lib in SteamLibraries())
            foreach (var g in Games)
            {
                var dir = Path.Combine(lib, "steamapps", "common", g.Folder, "bin", "win_x64", "plugins");
                if (!Directory.Exists(dir)) continue;
                var found = SafeFiles(dir, "*CabinDSP*.dll").FirstOrDefault();
                if (found == null) continue;
                // Приоритет — игре, которая сейчас запущена.
                if (pluginDir == null || Process.GetProcessesByName(g.Exe).Length > 0)
                {
                    pluginDir = dir;
                    dll = found;
                }
            }

        // Хранилище настроек может быть вынесено в свою папку (HKCU\Software\ETS2CabinRadioStorage).
        var dataDir = pluginDir;
        if (dataDir != null && !File.Exists(Path.Combine(dataDir, "settings.ini")))
            dataDir = StorageFromRegistry() ?? dataDir;

        string? how = null;
        bool active = false;
        var game = Games.SelectMany(g => Process.GetProcessesByName(g.Exe)).FirstOrDefault();
        if (game != null && dll != null)
        {
            try
            {
                foreach (ProcessModule m in game.Modules)
                    if (m.ModuleName.Contains("CabinDSP", StringComparison.OrdinalIgnoreCase)) { active = true; how = "module " + m.ModuleName; break; }
            }
            catch { }
            if (!active && dataDir != null)
            {
                var log = Path.Combine(dataDir, "live-dsp.log");
                if (File.Exists(log) && File.GetLastWriteTime(log) >= game.StartTime)
                {
                    active = true;
                    how = "live-dsp.log updated after game start";
                }
            }
        }
        foreach (var p in Games.SelectMany(g => Process.GetProcessesByName(g.Exe))) p.Dispose();

        return new CabinRadioState(
            dll != null,
            active,
            active && dataDir != null ? LastCamera(Path.Combine(dataDir, "live-dsp.log")) : null,
            dataDir != null && MusicIntegrationEnabled(Path.Combine(dataDir, "settings.ini")),
            pluginDir,
            FindLauncher(configuredLauncher),
            how);
    }

    public static IEnumerable<string> SteamLibraries()
    {
        var result = new List<string>();
        try
        {
            using var k = Registry.CurrentUser.OpenSubKey(@"Software\Valve\Steam");
            if (k?.GetValue("SteamPath") is string steam)
            {
                steam = steam.Replace('/', '\\');
                result.Add(steam);
                var vdf = Path.Combine(steam, "steamapps", "libraryfolders.vdf");
                if (File.Exists(vdf))
                    foreach (Match m in VdfPathRx().Matches(File.ReadAllText(vdf)))
                        result.Add(m.Groups[1].Value.Replace(@"\\", @"\"));
            }
        }
        catch { }
        return result.Distinct(StringComparer.OrdinalIgnoreCase);
    }

    [GeneratedRegex("\"path\"\\s+\"([^\"]+)\"")]
    private static partial Regex VdfPathRx();

    private static string? StorageFromRegistry()
    {
        try
        {
            using var k = Registry.CurrentUser.OpenSubKey(@"Software\ETS2CabinRadioStorage");
            if (k == null) return null;
            foreach (var name in k.GetValueNames())
            {
                var v = k.GetValue(name);
                string? s = v as string;
                if (v is byte[] b) s = Encoding.Unicode.GetString(b);
                if (s == null) continue;
                // В значении бывает служебный префикс — ищем в строке путь к папке.
                var m = Regex.Match(s, @"[A-Za-z]:\\[^\0]+");
                if (m.Success && Directory.Exists(m.Value.Trim())) return m.Value.Trim();
            }
        }
        catch { }
        return null;
    }

    /// <summary>
    /// Включена ли в Cabin Radio своя интеграция с музыкальными приложениями. Пока она играет,
    /// Cabin Radio приглушает радио игры — то есть и нашу станцию.
    /// settings.ini: строки «Ключ|тип|hex», тип 4 — int32 LE, тип 1 — строка.
    /// </summary>
    private static bool MusicIntegrationEnabled(string ini)
    {
        try
        {
            if (!File.Exists(ini)) return false;
            foreach (var line in File.ReadLines(ini))
            {
                var parts = line.Split('|');
                if (parts.Length != 3) continue;
                if (!Regex.IsMatch(parts[0], "spotify|yandex|ymn|music", RegexOptions.IgnoreCase)) continue;
                var bytes = Convert.FromHexString(parts[2]);
                if (parts[1] == "4" && bytes.Length >= 4 && BitConverter.ToInt32(bytes) != 0) return true;
                if (parts[1] == "1")
                {
                    var s = Encoding.UTF8.GetString(bytes).TrimEnd('\0').Trim().ToLowerInvariant();
                    if (s is "1" or "true" or "on") return true;
                }
            }
        }
        catch { }
        return false;
    }

    private static string? LastCamera(string log)
    {
        try
        {
            using var fs = new FileStream(log, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            long start = Math.Max(0, fs.Length - 16384);
            fs.Seek(start, SeekOrigin.Begin);
            using var r = new StreamReader(fs, Encoding.UTF8);
            var tail = r.ReadToEnd();
            int ins = tail.LastIndexOf("Interior camera", StringComparison.Ordinal);
            int ext = tail.LastIndexOf("Exterior camera", StringComparison.Ordinal);
            if (ins < 0 && ext < 0) return null;
            return ext > ins ? "exterior" : "interior";
        }
        catch { return null; }
    }

    public static string? FindLauncher(string? configured)
    {
        if (!string.IsNullOrEmpty(configured) && File.Exists(configured)) return configured;
        var roots = new List<string>();
        foreach (var d in DriveInfo.GetDrives())
            if (d.DriveType == DriveType.Fixed && d.IsReady) roots.Add(d.RootDirectory.FullName);
        var profile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        roots.Add(Path.Combine(profile, "Downloads"));
        roots.Add(Path.Combine(profile, "Desktop"));
        roots.Add(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
        foreach (var root in roots)
        {
            var direct = Path.Combine(root, "Cabin Radio.exe");
            if (File.Exists(direct)) return direct;
            foreach (var dir in SafeDirs(root, "Cabin Radio*").OrderByDescending(d => d))
            {
                var exe = Path.Combine(dir, "Cabin Radio.exe");
                if (File.Exists(exe)) return exe;
            }
        }
        return null;
    }

    private static IEnumerable<string> SafeFiles(string dir, string pattern)
    {
        try { return Directory.GetFiles(dir, pattern); } catch { return []; }
    }

    private static IEnumerable<string> SafeDirs(string dir, string pattern)
    {
        try { return Directory.GetDirectories(dir, pattern); } catch { return []; }
    }
}
