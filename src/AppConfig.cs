using System.Security.Cryptography;
using System.Text;
using System.Text.Json;

namespace Ets2SpotifyRadio;

public sealed class StationConfig
{
    /// <summary>Короткий ключ в URL станции (live, liked или id плейлиста).</summary>
    public string Key { get; set; } = "";
    public string Name { get; set; } = "";
    /// <summary>spotify:playlist:..., spotify:collection (любимые) или пусто для «Live».</summary>
    public string Uri { get; set; } = "";
    public int Tracks { get; set; } = -1;
    public bool Enabled { get; set; } = true;
}

public sealed class AppConfig
{
    public string ClientId { get; set; } = "";
    public string RedirectUri { get; set; } = "http://127.0.0.1:8989/login";
    public int Port { get; set; } = 7777;
    public int Bitrate { get; set; } = 320;
    public bool StartWithWindows { get; set; } = true;
    public bool LaunchSpotifastWithGame { get; set; } = true;
    public bool PauseOnGameExit { get; set; } = true;
    public bool PauseWhenRadioOff { get; set; } = true;
    public bool OnlyInGame { get; set; } = true;
    public bool Shuffle { get; set; } = true;
    public bool Hotkeys { get; set; } = true;
    public string SpotifastPath { get; set; } = "";
    /// <summary>Путь к «Cabin Radio.exe» (находится автоматически).</summary>
    public string CabinRadioPath { get; set; } = "";
    /// <summary>Имена процессов-плееров, чей звук идёт в эфир (по порядку приоритета).</summary>
    public List<string> PlayerProcesses { get; set; } = ["spotifast", "Spotify"];
    /// <summary>Часть имени Connect-устройства, на котором играть.</summary>
    public string DeviceName { get; set; } = "Spotifast";
    public List<StationConfig> Stations { get; set; } = [];
    public string ProtectedRefreshToken { get; set; } = "";

    public static string Dir => Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "ETS2SpotifyRadio");
    private static string FilePath => Path.Combine(Dir, "config.json");
    private static readonly JsonSerializerOptions Json = new() { WriteIndented = true };

    public static AppConfig Load()
    {
        try
        {
            if (File.Exists(FilePath))
                return JsonSerializer.Deserialize<AppConfig>(File.ReadAllText(FilePath), Json) ?? new AppConfig();
        }
        catch { }
        return new AppConfig();
    }

    public void Save()
    {
        Directory.CreateDirectory(Dir);
        var tmp = FilePath + ".tmp";
        File.WriteAllText(tmp, JsonSerializer.Serialize(this, Json));
        File.Move(tmp, FilePath, true);
    }

    /// <summary>Refresh-токен хранится зашифрованным через DPAPI (читается только под этой учётной записью Windows).</summary>
    public string? RefreshToken
    {
        get
        {
            if (string.IsNullOrEmpty(ProtectedRefreshToken)) return null;
            try
            {
                var raw = ProtectedData.Unprotect(Convert.FromBase64String(ProtectedRefreshToken), null, DataProtectionScope.CurrentUser);
                return Encoding.UTF8.GetString(raw);
            }
            catch { return null; }
        }
        set
        {
            ProtectedRefreshToken = string.IsNullOrEmpty(value)
                ? ""
                : Convert.ToBase64String(ProtectedData.Protect(Encoding.UTF8.GetBytes(value), null, DataProtectionScope.CurrentUser));
        }
    }

    public IEnumerable<StationConfig> EnabledStations => Stations.Where(s => s.Enabled);

    public void EnsureLiveStation()
    {
        if (Stations.All(s => s.Key != "live"))
            Stations.Add(new StationConfig { Key = "live", Name = "Spotify Live", Uri = "", Enabled = true });
    }
}
