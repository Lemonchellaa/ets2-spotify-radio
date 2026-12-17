using System.Diagnostics;
using System.Net;
using System.Net.Http.Headers;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Ets2SpotifyRadio.Spotify;

public sealed record SpotifyDevice(string Id, string Name, string Type, bool IsActive);
public sealed record SpotifyPlaylist(string Id, string Name, string Uri, int Tracks);
public sealed record NowPlaying(
    bool IsPlaying, string? TrackId, string Title, string Artists, string? AlbumArtUrl,
    int ProgressMs, int DurationMs, string? ContextUri, string? DeviceName);

public sealed class SpotifyException(string message, HttpStatusCode? status = null) : Exception(message)
{
    public HttpStatusCode? Status { get; } = status;
}

/// <summary>Минимальный клиент Spotify Web API с авторизацией PKCE (без client secret).</summary>
public sealed class SpotifyApi
{
    private const string Scopes =
        "user-read-playback-state user-modify-playback-state user-read-currently-playing " +
        "playlist-read-private playlist-read-collaborative user-library-read user-library-modify";

    private readonly AppConfig _cfg;
    private readonly HttpClient _http = new() { Timeout = TimeSpan.FromSeconds(15) };
    private string? _accessToken;
    private DateTime _expires;
    private string? _userId;
    private readonly SemaphoreSlim _tokenLock = new(1, 1);

    public SpotifyApi(AppConfig cfg) => _cfg = cfg;

    public bool IsConfigured => !string.IsNullOrWhiteSpace(_cfg.ClientId);
    public bool IsSignedIn => _cfg.RefreshToken != null;

    // ───────────────────────── авторизация ─────────────────────────

    public async Task LoginAsync(CancellationToken ct)
    {
        if (!IsConfigured) throw new SpotifyException("Сначала укажи Client ID в настройках.");
        var redirect = new Uri(_cfg.RedirectUri);
        var verifier = Base64Url(RandomNumberGenerator.GetBytes(48));
        var challenge = Base64Url(SHA256.HashData(Encoding.ASCII.GetBytes(verifier)));
        var state = Base64Url(RandomNumberGenerator.GetBytes(12));

        var listener = new TcpListener(IPAddress.Loopback, redirect.Port);
        try { listener.Start(); }
        catch (SocketException)
        {
            throw new SpotifyException($"Порт {redirect.Port} занят (возможно, Spotifast сейчас входит в аккаунт). Закрой окно входа Spotifast и повтори.");
        }

        try
        {
            var url = "https://accounts.spotify.com/authorize?" + Query(new()
            {
                ["client_id"] = _cfg.ClientId.Trim(),
                ["response_type"] = "code",
                ["redirect_uri"] = _cfg.RedirectUri,
                ["code_challenge_method"] = "S256",
                ["code_challenge"] = challenge,
                ["scope"] = Scopes,
                ["state"] = state,
            });
            Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });

            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            timeout.CancelAfter(TimeSpan.FromMinutes(5));
            while (true)
            {
                using var tcp = await listener.AcceptTcpClientAsync(timeout.Token);
                var s = tcp.GetStream();
                var buf = new byte[8192];
                int n = await s.ReadAsync(buf, timeout.Token);
                var line = Encoding.ASCII.GetString(buf, 0, n).Split("\r\n")[0];
                var target = line.Split(' ').ElementAtOrDefault(1) ?? "";
                if (!target.StartsWith(redirect.AbsolutePath, StringComparison.OrdinalIgnoreCase))
                {
                    await Respond(s, 404, "Not found");
                    continue;
                }
                var q = ParseQuery(target);
                if (q.TryGetValue("error", out var err))
                {
                    await Respond(s, 200, Page("Вход отменён", $"Spotify ответил: {WebUtility.HtmlEncode(err)}. Можно закрыть вкладку."));
                    throw new SpotifyException($"Spotify отклонил вход: {err}");
                }
                if (!q.TryGetValue("code", out var code) || q.GetValueOrDefault("state") != state)
                {
                    await Respond(s, 400, Page("Ошибка", "Некорректный ответ Spotify."));
                    continue;
                }
                await ExchangeAsync(new()
                {
                    ["grant_type"] = "authorization_code",
                    ["code"] = code,
                    ["redirect_uri"] = _cfg.RedirectUri,
                    ["client_id"] = _cfg.ClientId.Trim(),
                    ["code_verifier"] = verifier,
                }, ct);
                await Respond(s, 200, Page("Готово", "ETS2 Spotify Radio подключён к Spotify. Вкладку можно закрыть."));
                return;
            }
        }
        finally { listener.Stop(); }
    }

    public void Logout()
    {
        _cfg.RefreshToken = null;
        _cfg.Save();
        _accessToken = null;
        _userId = null;
    }

    private async Task ExchangeAsync(Dictionary<string, string> form, CancellationToken ct)
    {
        using var resp = await _http.PostAsync("https://accounts.spotify.com/api/token", new FormUrlEncodedContent(form), ct);
        var text = await resp.Content.ReadAsStringAsync(ct);
        if (!resp.IsSuccessStatusCode)
        {
            if (form["grant_type"] == "refresh_token" && (int)resp.StatusCode == 400)
            {
                _cfg.RefreshToken = null;
                _cfg.Save();
                throw new SpotifyException("Сессия Spotify истекла — войди заново.", resp.StatusCode);
            }
            throw new SpotifyException($"Не удалось получить токен Spotify ({(int)resp.StatusCode}): {text}", resp.StatusCode);
        }
        var j = JsonNode.Parse(text)!;
        _accessToken = (string)j["access_token"]!;
        _expires = DateTime.UtcNow.AddSeconds((int?)j["expires_in"] ?? 3600).AddMinutes(-2);
        var refresh = (string?)j["refresh_token"];
        if (!string.IsNullOrEmpty(refresh))
        {
            _cfg.RefreshToken = refresh;
            _cfg.Save();
        }
    }

    private async Task<string> TokenAsync(CancellationToken ct)
    {
        await _tokenLock.WaitAsync(ct);
        try
        {
            if (_accessToken != null && DateTime.UtcNow < _expires) return _accessToken;
            var rt = _cfg.RefreshToken ?? throw new SpotifyException("Не выполнен вход в Spotify.");
            await ExchangeAsync(new()
            {
                ["grant_type"] = "refresh_token",
                ["refresh_token"] = rt,
                ["client_id"] = _cfg.ClientId.Trim(),
            }, ct);
            return _accessToken!;
        }
        finally { _tokenLock.Release(); }
    }

    // ───────────────────────── запросы ─────────────────────────

    private async Task<JsonNode?> SendAsync(HttpMethod method, string path, object? body = null, CancellationToken ct = default)
    {
        for (int attempt = 0; attempt < 3; attempt++)
        {
            using var req = new HttpRequestMessage(method, "https://api.spotify.com/v1" + path);
            req.Headers.Authorization = new AuthenticationHeaderValue("Bearer", await TokenAsync(ct));
            if (body != null)
                req.Content = new StringContent(JsonSerializer.Serialize(body), Encoding.UTF8, "application/json");
            else if (method == HttpMethod.Put || method == HttpMethod.Post)
                req.Content = new StringContent("", Encoding.UTF8, "application/json");

            using var resp = await _http.SendAsync(req, ct);
            if (resp.StatusCode == HttpStatusCode.TooManyRequests)
            {
                var wait = resp.Headers.RetryAfter?.Delta ?? TimeSpan.FromSeconds(2);
                await Task.Delay(wait > TimeSpan.FromSeconds(10) ? TimeSpan.FromSeconds(10) : wait, ct);
                continue;
            }
            if (resp.StatusCode == HttpStatusCode.Unauthorized && attempt == 0)
            {
                _accessToken = null;
                continue;
            }
            var text = await resp.Content.ReadAsStringAsync(ct);
            if (!resp.IsSuccessStatusCode)
            {
                string msg = text;
                try { msg = (string?)JsonNode.Parse(text)?["error"]?["message"] ?? text; } catch { }
                throw new SpotifyException($"Spotify {(int)resp.StatusCode}: {msg}", resp.StatusCode);
            }
            if (string.IsNullOrWhiteSpace(text)) return null;
            // Команды плеера (next/previous/play…) иногда отвечают не JSON, а строкой-идентификатором.
            // Это успешный ответ — не считаем его ошибкой.
            try { return JsonNode.Parse(text); }
            catch (JsonException) { return null; }
        }
        throw new SpotifyException("Spotify не отвечает (слишком много запросов).");
    }

    public async Task<string> GetUserIdAsync(CancellationToken ct = default)
    {
        if (_userId != null) return _userId;
        var me = await SendAsync(HttpMethod.Get, "/me", ct: ct);
        _userId = (string?)me?["id"] ?? throw new SpotifyException("Не удалось получить профиль Spotify.");
        return _userId;
    }

    public async Task<List<SpotifyPlaylist>> GetPlaylistsAsync(CancellationToken ct = default)
    {
        var list = new List<SpotifyPlaylist>();
        string? next = "/me/playlists?limit=50";
        while (next != null && list.Count < 500)
        {
            var page = await SendAsync(HttpMethod.Get, next, ct: ct);
            foreach (var it in page?["items"]?.AsArray() ?? [])
            {
                if (it == null) continue;
                var total = (int?)it["tracks"]?["total"] ?? (int?)it["items"]?["total"] ?? -1;
                list.Add(new SpotifyPlaylist((string)it["id"]!, (string?)it["name"] ?? "Плейлист", (string)it["uri"]!, total));
            }
            var n = (string?)page?["next"];
            next = n?.Replace("https://api.spotify.com/v1", "");
        }
        return list;
    }

    public async Task<int> GetLikedCountAsync(CancellationToken ct = default)
    {
        var page = await SendAsync(HttpMethod.Get, "/me/tracks?limit=1", ct: ct);
        return (int?)page?["total"] ?? -1;
    }

    public async Task<List<SpotifyDevice>> GetDevicesAsync(CancellationToken ct = default)
    {
        var j = await SendAsync(HttpMethod.Get, "/me/player/devices", ct: ct);
        return (j?["devices"]?.AsArray() ?? [])
            .Where(d => d?["id"] != null)
            .Select(d => new SpotifyDevice((string)d!["id"]!, (string?)d["name"] ?? "", (string?)d["type"] ?? "", (bool?)d["is_active"] ?? false))
            .ToList();
    }

    public async Task<NowPlaying?> GetPlayerAsync(CancellationToken ct = default)
    {
        var j = await SendAsync(HttpMethod.Get, "/me/player?additional_types=episode", ct: ct);
        if (j == null) return null;
        var item = j["item"];
        string title = (string?)item?["name"] ?? "";
        string artists = item?["artists"] is JsonArray arr
            ? string.Join(", ", arr.Select(a => (string?)a?["name"]).Where(a => a != null))
            : (string?)item?["show"]?["name"] ?? "";
        var images = item?["album"]?["images"] as JsonArray ?? item?["images"] as JsonArray;
        string? art = images?.Select(i => (string?)i?["url"]).LastOrDefault(u => u != null);
        if (images is { Count: > 1 }) art = (string?)images[1]?["url"] ?? art; // средний размер (~300px)
        return new NowPlaying(
            (bool?)j["is_playing"] ?? false,
            (string?)item?["id"],
            title, artists, art,
            (int?)j["progress_ms"] ?? 0,
            (int?)item?["duration_ms"] ?? 0,
            (string?)j["context"]?["uri"],
            (string?)j["device"]?["name"]);
    }

    public async Task PlayContextAsync(string deviceId, string contextUri, CancellationToken ct = default)
    {
        var dev = "?device_id=" + Uri.EscapeDataString(deviceId);
        if (contextUri == "spotify:collection")
        {
            var uid = await GetUserIdAsync(ct);
            try
            {
                await SendAsync(HttpMethod.Put, "/me/player/play" + dev, new { context_uri = $"spotify:user:{uid}:collection" }, ct);
                return;
            }
            catch (SpotifyException)
            {
                // Запасной путь: собираем любимые треки списком.
                var uris = await GetLikedUrisAsync(200, ct);
                if (uris.Count == 0) throw;
                if (_cfg.Shuffle) uris = uris.OrderBy(_ => Random.Shared.Next()).ToList();
                await SendAsync(HttpMethod.Put, "/me/player/play" + dev, new { uris }, ct);
                return;
            }
        }
        await SendAsync(HttpMethod.Put, "/me/player/play" + dev, new { context_uri = contextUri }, ct);
    }

    private async Task<List<string>> GetLikedUrisAsync(int max, CancellationToken ct)
    {
        var uris = new List<string>();
        string? next = "/me/tracks?limit=50";
        while (next != null && uris.Count < max)
        {
            var page = await SendAsync(HttpMethod.Get, next, ct: ct);
            foreach (var it in page?["items"]?.AsArray() ?? [])
                if ((string?)it?["track"]?["uri"] is { } u) uris.Add(u);
            next = ((string?)page?["next"])?.Replace("https://api.spotify.com/v1", "");
        }
        return uris;
    }

    public Task ResumeAsync(string? deviceId, CancellationToken ct = default) =>
        SendAsync(HttpMethod.Put, "/me/player/play" + Dev(deviceId), ct: ct);

    /// <summary>Перевести воспроизведение на устройство (PUT /me/player).</summary>
    public Task TransferAsync(string deviceId, bool play, CancellationToken ct = default) =>
        SendAsync(HttpMethod.Put, "/me/player", new { device_ids = new[] { deviceId }, play }, ct);

    public Task PauseAsync(CancellationToken ct = default) => SendAsync(HttpMethod.Put, "/me/player/pause", ct: ct);
    public Task NextAsync(CancellationToken ct = default) => SendAsync(HttpMethod.Post, "/me/player/next", ct: ct);
    public Task PreviousAsync(CancellationToken ct = default) => SendAsync(HttpMethod.Post, "/me/player/previous", ct: ct);

    public Task SetShuffleAsync(bool on, string? deviceId, CancellationToken ct = default) =>
        SendAsync(HttpMethod.Put, $"/me/player/shuffle?state={(on ? "true" : "false")}" + Dev(deviceId, '&'), ct: ct);

    public async Task SaveTrackAsync(string trackId, CancellationToken ct = default)
    {
        try { await SendAsync(HttpMethod.Put, "/me/library?uris=" + Uri.EscapeDataString("spotify:track:" + trackId), ct: ct); }
        catch (SpotifyException) { await SendAsync(HttpMethod.Put, "/me/tracks?ids=" + trackId, ct: ct); }
    }

    private static string Dev(string? deviceId, char sep = '?') =>
        string.IsNullOrEmpty(deviceId) ? "" : $"{sep}device_id={Uri.EscapeDataString(deviceId)}";

    // ───────────────────────── утилиты ─────────────────────────

    private static string Base64Url(byte[] b) => Convert.ToBase64String(b).TrimEnd('=').Replace('+', '-').Replace('/', '_');

    private static string Query(Dictionary<string, string> q) =>
        string.Join("&", q.Select(kv => $"{Uri.EscapeDataString(kv.Key)}={Uri.EscapeDataString(kv.Value)}"));

    private static Dictionary<string, string> ParseQuery(string target)
    {
        var d = new Dictionary<string, string>();
        int i = target.IndexOf('?');
        if (i < 0) return d;
        foreach (var part in target[(i + 1)..].Split('&', StringSplitOptions.RemoveEmptyEntries))
        {
            var kv = part.Split('=', 2);
            d[Uri.UnescapeDataString(kv[0])] = kv.Length > 1 ? Uri.UnescapeDataString(kv[1].Replace('+', ' ')) : "";
        }
        return d;
    }

    private static string Page(string title, string text) =>
        $"<!doctype html><meta charset=utf-8><title>{title}</title>" +
        "<body style=\"font-family:Segoe UI,sans-serif;background:#121212;color:#eee;display:flex;align-items:center;justify-content:center;height:90vh\">" +
        $"<div style=\"text-align:center\"><h2 style=\"color:#1ed760\">{title}</h2><p>{text}</p></div>";

    private static async Task Respond(NetworkStream s, int code, string html)
    {
        var body = Encoding.UTF8.GetBytes(html);
        var head = $"HTTP/1.1 {code} OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {body.Length}\r\nConnection: close\r\n\r\n";
        await s.WriteAsync(Encoding.ASCII.GetBytes(head));
        await s.WriteAsync(body);
    }
}
