using System.Text;
using System.Text.RegularExpressions;

namespace Ets2SpotifyRadio.Game;

/// <summary>
/// Правит список интернет-радио игры (Documents\Euro Truck Simulator 2\live_streams.sii).
/// Наши станции — это записи с адресом http://127.0.0.1:PORT/station/...; они всегда стоят в начале
/// списка и помечены как избранные. Остальные станции не трогаются.
/// Игра читает файл при запуске и перезаписывает при выходе, поэтому править можно только пока она закрыта.
/// </summary>
public static partial class LiveStreams
{
    public static readonly string[] GameFolders = ["Euro Truck Simulator 2", "American Truck Simulator"];

    public static IEnumerable<string> ExistingFiles()
    {
        var docs = Environment.GetFolderPath(Environment.SpecialFolder.MyDocuments);
        foreach (var g in GameFolders)
        {
            var p = Path.Combine(docs, g, "live_streams.sii");
            if (File.Exists(p)) yield return p;
        }
    }

    [GeneratedRegex(@"^\s*stream_data\[\d*\]\s*:\s*""(.*)""\s*$")]
    private static partial Regex EntryRx();
    [GeneratedRegex(@"^\s*stream_data\s*:\s*\d+\s*$")]
    private static partial Regex CountRx();
    [GeneratedRegex(@"^https?://127\.0\.0\.1:\d+/station/", RegexOptions.IgnoreCase)]
    private static partial Regex OursRx();

    public static string Entry(int port, StationConfig s, int bitrate)
    {
        static string Clean(string v) => v.Replace("|", "/").Replace("\"", "'").Replace("\\", "/").Trim();
        var url = $"http://127.0.0.1:{port}/station/{Uri.EscapeDataString(s.Key)}";
        return $"{url}|Spotify · {Clean(s.Name)}|Spotify|Spotify|{bitrate}|1";
    }

    /// <summary>Записать наши станции в файл. Возвращает true, если файл изменился.</summary>
    public static bool Sync(string path, IEnumerable<string> ourEntries)
    {
        var text = File.ReadAllText(path, Encoding.UTF8);
        var nl = text.Contains("\r\n") ? "\r\n" : "\n";
        var lines = text.Split(["\r\n", "\n"], StringSplitOptions.None).ToList();

        int defStart = lines.FindIndex(l => l.TrimStart().StartsWith("live_stream_def"));
        if (defStart < 0) throw new InvalidDataException("В live_streams.sii не найден блок live_stream_def");
        int defEnd = lines.FindIndex(defStart, l => l.Trim() == "}");
        if (defEnd < 0) throw new InvalidDataException("В live_streams.sii не найден конец блока live_stream_def");

        var others = new List<string>();
        for (int i = defStart + 1; i < defEnd; i++)
        {
            var m = EntryRx().Match(lines[i]);
            if (m.Success && !OursRx().IsMatch(m.Groups[1].Value)) others.Add(m.Groups[1].Value);
        }

        var all = ourEntries.Concat(others).ToList();
        var block = new List<string> { $" stream_data: {all.Count}" };
        for (int i = 0; i < all.Count; i++) block.Add($" stream_data[{i}]: \"{all[i]}\"");

        var result = lines.Take(defStart + 1).Concat(block).Concat(lines.Skip(defEnd)).ToList();
        var newText = string.Join(nl, result);
        if (newText == text) return false;

        var backup = path + ".ets2radio.bak";
        if (!File.Exists(backup)) File.Copy(path, backup);
        var tmp = path + ".tmp";
        File.WriteAllText(tmp, newText, new UTF8Encoding(false));
        File.Move(tmp, path, true);
        return true;
    }
}
