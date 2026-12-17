using System.Diagnostics;
using Ets2SpotifyRadio.Audio;
using Ets2SpotifyRadio.Game;
using Ets2SpotifyRadio.Net;
using Ets2SpotifyRadio.Platform;
using Ets2SpotifyRadio.Spotify;
using Microsoft.Win32;

namespace Ets2SpotifyRadio;

/// <summary>
/// Сердце приложения. Связывает игру, эфир и Spotify:
///  • игра запустилась → тихо стартует Spotifast (--start-hidden);
///  • в кабине выбрали станцию «Spotify · …» → включается захват звука плеера, Spotify переключается на плейлист;
///  • радио выключили / сменили на обычную станцию → пауза; игра закрылась → пауза и обновление списка станций.
/// </summary>
public sealed class RadioService : IDisposable
{
    public AppConfig Config { get; }
    public SpotifyApi Api { get; }

    private readonly StreamServer _server;
    private readonly GameWatcher _game;
    private readonly SemaphoreSlim _ops = new(1, 1);
    private readonly object _airLock = new();
    private readonly System.Threading.Timer _audioTimer;
    private readonly System.Threading.Timer _pollTimer;
    private Mp3Broadcaster? _broadcaster;
    private ProcessLoopbackCapture? _capture;
    private HashSet<int> _playerPids = [];
    private CancellationTokenSource? _idleCts;

    private string? _deviceId;
    private bool _serverOk;

    public NowPlaying? Now { get; private set; }
    public string? ActiveStationKey { get; private set; }
    public string Status { get; private set; } = "";
    public bool GameRunning => _game.IsRunning;
    public bool PlayerRunning => FindPlayerProcesses().Count > 0;
    public bool OnAir => _broadcaster != null;
    public int Listeners => _server.ListenerCount;
    public bool ServerOk => _serverOk;
    public bool UiVisible { get; set; }

    /// <summary>Что-то поменялось — UI стоит перерисовать (вызывается из фоновых потоков).</summary>
    public event Action? Changed;
    public event Action<string>? Notify;

    public RadioService(AppConfig cfg)
    {
        Config = cfg;
        Config.EnsureLiveStation();
        Api = new SpotifyApi(cfg);
        _server = new StreamServer(cfg.Port);
        _server.ListenerConnected += OnListenerConnected;
        _server.ListenerDisconnected += OnListenerDisconnected;
        _game = new GameWatcher();
        _game.GameStarted += OnGameStarted;
        _game.GameExited += OnGameExited;
        _audioTimer = new System.Threading.Timer(_ => AudioTick(), null, Timeout.Infinite, Timeout.Infinite);
        _pollTimer = new System.Threading.Timer(_ => _ = PollAsync(), null, Timeout.Infinite, Timeout.Infinite);
    }

    public void Start()
    {
        try
        {
            _server.Start();
            _serverOk = true;
        }
        catch (Exception ex)
        {
            SetStatus($"Порт {Config.Port} занят: {ex.Message}. Смени порт в config.json.");
        }
        // Если прошлый запуск завершился аварийно, плеер мог остаться приглушённым — возвращаем громкость.
        var leftovers = FindPlayerProcesses();
        if (leftovers.Count > 0) SessionMuter.SetQuiet(leftovers.Select(p => p.Id).ToHashSet(), false);
        foreach (var p in leftovers) p.Dispose();

        if (!GameWatcher.AnyGameRunning()) SyncGameStations(); // иначе — после выхода из игры (OnGameExited)
        _audioTimer.Change(1000, 1000);
        _pollTimer.Change(1500, 3000);
        if (GameWatcher.AnyGameRunning() && Config.LaunchSpotifastWithGame) LaunchPlayer();
    }

    // ───────────────────────── игра ─────────────────────────

    private void OnGameStarted()
    {
        SetStatus("Игра запущена — радио готово.");
        if (Config.LaunchSpotifastWithGame) LaunchPlayer();
    }

    private async void OnGameExited()
    {
        SetStatus("Игра закрыта.");
        if (Config.PauseOnGameExit) await SafeAsync(PauseIfOursAsync);
        StopAir();
        await Task.Delay(4000); // игра дописывает live_streams.sii при выходе
        SyncGameStations(); // и наши правки, и повторная запись после того, как игра переписала файл
    }

    /// <summary>Записать включённые станции в live_streams.sii всех установленных игр.</summary>
    public bool SyncGameStations()
    {
        if (GameWatcher.AnyGameRunning())
        {
            // синхронизация отложена до выхода из игры
            SetStatus("Список станций обновится в игре после её перезапуска.");
            return false;
        }
        bool any = false;
        var entries = Config.EnabledStations.Select(s => LiveStreams.Entry(Config.Port, s, Config.Bitrate)).ToList();
        foreach (var file in LiveStreams.ExistingFiles())
        {
            try { any |= LiveStreams.Sync(file, entries); }
            catch (Exception ex) { SetStatus($"Не удалось обновить {Path.GetFileName(Path.GetDirectoryName(file))}: {ex.Message}"); }
        }
        Changed?.Invoke();
        return any;
    }

    // ───────────────────────── слушатели ─────────────────────────

    private void OnListenerConnected(string key)
    {
        _idleCts?.Cancel();
        StartAir();
        Changed?.Invoke();
        _ = SafeAsync(() => SwitchStationAsync(key));
    }

    private void OnListenerDisconnected(string key)
    {
        Changed?.Invoke();
        if (_server.ListenerCount > 0) return;
        _idleCts?.Cancel();
        var cts = _idleCts = new CancellationTokenSource();
        _ = Task.Run(async () =>
        {
            try
            {
                await Task.Delay(4000, cts.Token); // переключение станций = переподключение, не паузим
                if (_server.ListenerCount > 0) return;
                ActiveStationKey = null;
                if (Config.PauseWhenRadioOff) await SafeAsync(PauseIfOursAsync);
                await Task.Delay(11000, cts.Token);
                if (_server.ListenerCount == 0) StopAir();
            }
            catch (TaskCanceledException) { }
        });
    }

    private async Task SwitchStationAsync(string key)
    {
        await _ops.WaitAsync();
        try
        {
            if (_server.ListenerCount == 0) return;
            var st = Config.Stations.FirstOrDefault(s => s.Key == key);
            if (st == null) { SetStatus($"Неизвестная станция «{key}». Нажми «Синхронизировать»."); return; }
            ActiveStationKey = key;
            Changed?.Invoke();

            if (!PlayerRunning) { LaunchPlayer(); await WaitForPlayerAsync(); }
            if (!Api.IsSignedIn) { SetStatus("Войди в Spotify, чтобы станции переключали плейлисты. Сейчас в эфире то, что играет."); return; }

            var dev = await FindDeviceAsync();
            if (dev == null)
            {
                SetStatus($"Spotify не видит устройство «{Config.DeviceName}». В Spotifast включи «Set up playback here».");
                return;
            }
            _deviceId = dev.Id;
            var now = Now = await Api.GetPlayerAsync();
            bool sameDevice = now?.DeviceName == dev.Name;

            if (string.IsNullOrEmpty(st.Uri))
            {
                if (now == null || !now.IsPlaying || !sameDevice) await Api.ResumeAsync(dev.Id);
            }
            else if (sameDevice && SameContext(now?.ContextUri, st.Uri))
            {
                if (!now!.IsPlaying) await Api.ResumeAsync(dev.Id);
            }
            else
            {
                try { await Api.SetShuffleAsync(Config.Shuffle, dev.Id); } catch { }
                await Api.PlayContextAsync(dev.Id, st.Uri);
                _server.ClearBacklog();
            }
            SetStatus($"В эфире: {st.Name}");
            await Task.Delay(800);
            Now = await Api.GetPlayerAsync();
            Changed?.Invoke();
        }
        finally { _ops.Release(); }
    }

    private static bool SameContext(string? current, string wanted)
    {
        if (current == null) return false;
        if (wanted == "spotify:collection") return current.EndsWith(":collection", StringComparison.Ordinal);
        return current == wanted;
    }

    private async Task PauseIfOursAsync()
    {
        if (!Api.IsSignedIn) return;
        var now = await Api.GetPlayerAsync();
        if (now is { IsPlaying: true } && (now.DeviceName ?? "").Contains(Config.DeviceName, StringComparison.OrdinalIgnoreCase))
            await Api.PauseAsync();
        Now = await Api.GetPlayerAsync();
        Changed?.Invoke();
    }

    private async Task<SpotifyDevice?> FindDeviceAsync()
    {
        for (int i = 0; i < 12; i++)
        {
            var devs = await Api.GetDevicesAsync();
            var d = devs.FirstOrDefault(x => x.Name.Contains(Config.DeviceName, StringComparison.OrdinalIgnoreCase))
                    ?? devs.FirstOrDefault(x => x.Type == "Computer" && x.Name.Equals(Environment.MachineName, StringComparison.OrdinalIgnoreCase));
            if (d != null) return d;
            await Task.Delay(1000);
        }
        return null;
    }

    // ───────────────────────── эфир ─────────────────────────

    private void StartAir()
    {
        lock (_airLock)
        {
            if (_broadcaster != null) return;
            _broadcaster = new Mp3Broadcaster(Config.Bitrate);
            _broadcaster.Mp3Chunk += _server.Broadcast;
            _broadcaster.Start();
        }
        EnsureCapture();
    }

    private void StopAir()
    {
        lock (_airLock)
        {
            _capture?.Dispose();
            _capture = null;
            _broadcaster?.Dispose();
            _broadcaster = null;
            if (_playerPids.Count > 0) SessionMuter.SetQuiet(_playerPids, false);
        }
        Changed?.Invoke();
    }

    private void EnsureCapture()
    {
        lock (_airLock)
        {
            if (_broadcaster == null) return;
            var procs = FindPlayerProcesses();
            if (procs.Count == 0) return;
            var root = procs.OrderBy(p => SafeStart(p)).First();
            _playerPids = procs.Select(p => p.Id).ToHashSet();
            if (_capture is { IsRunning: true } && _capture.ProcessId == root.Id) return;
            _capture?.Dispose();
            // Сначала приглушаем колонки, потом ставим компенсацию — так щелчок на переходе гасится паузой в захвате.
            if (Config.OnlyInGame) SessionMuter.SetQuiet(_playerPids, true);
            float vol = SessionMuter.GetVolume(_playerPids);
            var cap = new ProcessLoopbackCapture(root.Id) { Gain = vol <= 0 ? 0 : Math.Min(1f / vol, 1f / SessionMuter.QuietLevel) };
            var bc = _broadcaster;
            cap.DataAvailable += (b, n) => bc.Write(b, n);
            cap.Failed += ex => SetStatus($"Захват звука остановился: {ex.Message}");
            cap.Start();
            _capture = cap;
            foreach (var p in procs) p.Dispose();
        }
        Changed?.Invoke();
    }

    /// <summary>Раз в секунду: следим за процессом плеера, громкостью его сессии и компенсацией.</summary>
    private void AudioTick()
    {
        if (_broadcaster == null) return;
        try
        {
            EnsureCapture();
            if (_playerPids.Count == 0) return;
            if (Config.OnlyInGame) SessionMuter.SetQuiet(_playerPids, true);
            else SessionMuter.SetQuiet(_playerPids, false);
            float vol = SessionMuter.GetVolume(_playerPids);
            if (_capture != null) _capture.Gain = vol <= 0 ? 0 : Math.Min(1f / vol, 1f / SessionMuter.QuietLevel);
        }
        catch { }
    }

    public void ApplyOnlyInGame()
    {
        if (_playerPids.Count > 0 && !Config.OnlyInGame) SessionMuter.SetQuiet(_playerPids, false);
        AudioTick();
    }

    private async Task PollAsync()
    {
        if (!Api.IsSignedIn) return;
        if (!UiVisible && _server.ListenerCount == 0) return;
        try
        {
            var now = await Api.GetPlayerAsync();
            bool changed = now?.TrackId != Now?.TrackId || now?.IsPlaying != Now?.IsPlaying;
            Now = now;
            Changed?.Invoke();
            if (changed && now is { IsPlaying: true } && !UiVisible && _server.ListenerCount > 0)
                Notify?.Invoke($"{now.Title} — {now.Artists}");
        }
        catch { }
    }

    // ───────────────────────── плеер ─────────────────────────

    private List<Process> FindPlayerProcesses()
    {
        foreach (var name in Config.PlayerProcesses)
        {
            var ps = Process.GetProcessesByName(name);
            if (ps.Length > 0) return ps.ToList();
        }
        return [];
    }

    private static DateTime SafeStart(Process p)
    {
        try { return p.StartTime; } catch { return DateTime.MaxValue; }
    }

    public string? DetectSpotifastPath()
    {
        if (File.Exists(Config.SpotifastPath)) return Config.SpotifastPath;
        foreach (var hive in new[] { Registry.CurrentUser, Registry.LocalMachine })
        {
            using var un = hive.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Uninstall");
            if (un == null) continue;
            foreach (var sub in un.GetSubKeyNames())
            {
                using var k = un.OpenSubKey(sub);
                if (k?.GetValue("DisplayName") is not string dn || !dn.Contains("Spotifast", StringComparison.OrdinalIgnoreCase)) continue;
                if (k.GetValue("InstallLocation") is string loc)
                {
                    var exe = Path.Combine(loc, "spotifast.exe");
                    if (File.Exists(exe)) return exe;
                }
            }
        }
        var local = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Programs", "Spotifast", "spotifast.exe");
        return File.Exists(local) ? local : null;
    }

    public void LaunchPlayer()
    {
        if (PlayerRunning) return;
        var exe = DetectSpotifastPath();
        if (exe == null) { SetStatus("Spotifast не найден. Укажи путь в config.json (SpotifastPath)."); return; }
        try
        {
            Process.Start(new ProcessStartInfo(exe, "--start-hidden") { UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(exe)! });
            SetStatus("Spotifast запущен в фоне.");
        }
        catch (Exception ex) { SetStatus($"Не удалось запустить Spotifast: {ex.Message}"); }
    }

    private async Task WaitForPlayerAsync()
    {
        for (int i = 0; i < 20 && !PlayerRunning; i++) await Task.Delay(500);
        await Task.Delay(1500);
        EnsureCapture();
    }

    // ───────────────────────── команды UI / клавиш ─────────────────────────

    public Task NextAsync() => SafeAsync(async () => { await Api.NextAsync(); await RefreshSoonAsync(); });
    public Task PreviousAsync() => SafeAsync(async () => { await Api.PreviousAsync(); await RefreshSoonAsync(); });

    public Task PlayPauseAsync() => SafeAsync(async () =>
    {
        var now = await Api.GetPlayerAsync();
        if (now is { IsPlaying: true }) await Api.PauseAsync();
        else await Api.ResumeAsync(_deviceId);
        await RefreshSoonAsync();
    });

    public Task LikeAsync() => SafeAsync(async () =>
    {
        var now = Now ?? await Api.GetPlayerAsync();
        if (now?.TrackId == null) return;
        await Api.SaveTrackAsync(now.TrackId);
        Notify?.Invoke($"♥ {now.Title} — в любимых");
        SetStatus($"Добавлено в любимые: {now.Title}");
    });

    private async Task RefreshSoonAsync()
    {
        await Task.Delay(600);
        Now = await Api.GetPlayerAsync();
        Changed?.Invoke();
    }

    /// <summary>Подтянуть плейлисты из Spotify и обновить список станций.</summary>
    public async Task RefreshStationsAsync()
    {
        var playlists = await Api.GetPlaylistsAsync();
        int liked = -1;
        try { liked = await Api.GetLikedCountAsync(); } catch { }

        var old = Config.Stations.ToDictionary(s => s.Key);
        var list = new List<StationConfig>();
        StationConfig Keep(string key, string name, string uri, int tracks)
        {
            var s = old.TryGetValue(key, out var o) ? o : new StationConfig { Key = key, Enabled = true };
            s.Name = name; s.Uri = uri; s.Tracks = tracks;
            return s;
        }
        list.Add(Keep("liked", "Любимые треки", "spotify:collection", liked));
        foreach (var p in playlists)
            if (list.All(s => s.Key != p.Id)) list.Add(Keep(p.Id, p.Name, p.Uri, p.Tracks));
        list.Add(old.TryGetValue("live", out var live) ? live : new StationConfig { Key = "live", Name = "Spotify Live", Enabled = true });

        Config.Stations = list;
        Config.Save();
        bool synced = SyncGameStations();
        SetStatus(GameRunning
            ? $"Станций: {Config.EnabledStations.Count()}. В игре появятся после её перезапуска."
            : $"Станций в игре: {Config.EnabledStations.Count()}." + (synced ? " Список радио ETS2 обновлён." : ""));
    }

    public void SetStatus(string s)
    {
        Status = s;
        Changed?.Invoke();
    }

    private async Task SafeAsync(Func<Task> f)
    {
        try { await f(); }
        catch (Exception ex) { SetStatus(ex.Message); }
    }

    public void Dispose()
    {
        _audioTimer.Dispose();
        _pollTimer.Dispose();
        _game.Dispose();
        StopAir();
        _server.Dispose();
    }
}
