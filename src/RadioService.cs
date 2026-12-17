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
    private readonly System.Threading.Timer _cabinTimer;
    private bool _cabinWarned;
    private Mp3Broadcaster? _broadcaster;
    private ProcessLoopbackCapture? _capture;
    private HashSet<int> _playerPids = [];
    private CancellationTokenSource? _idleCts;

    private string? _deviceId;
    private bool _serverOk;

    public NowPlaying? Now { get; private set; }
    public CabinRadioState? Cabin { get; private set; }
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
        _server.StatusProvider = BuildStatusAsync;
        _cabinTimer = new System.Threading.Timer(_ => CabinTick(), null, Timeout.Infinite, Timeout.Infinite);
    }

    /// <summary>Диагностика для http://127.0.0.1:PORT/status.</summary>
    private async Task<string> BuildStatusAsync()
    {
        object? devices = null, player = null;
        if (Api.IsSignedIn)
        {
            try { devices = (await Api.GetDevicesAsync()).Select(d => new { d.Name, d.Type, d.IsActive }).ToList(); }
            catch (Exception ex) { devices = "error: " + ex.Message; }
            try { player = await Api.GetPlayerAsync(); }
            catch (Exception ex) { player = "error: " + ex.Message; }
        }
        var procs = FindPlayerProcesses();
        var status = new
        {
            version = typeof(RadioService).Assembly.GetName().Version?.ToString(),
            game = GameRunning,
            signedIn = Api.IsSignedIn,
            deviceNameFilter = Config.DeviceName,
            playerProcesses = procs.Select(p => new { p.ProcessName, p.Id }).ToList(),
            capture = _capture == null ? null : new
            {
                pid = _capture.ProcessId,
                running = _capture.IsRunning,
                frames = Interlocked.Read(ref _capture.TotalFrames),
                gain = _capture.Gain,
                peak = Math.Round(_capture.RecentPeak, 3),
            },
            sessionVolume = _playerPids.Count > 0 ? SessionMuter.GetVolume(_playerPids) : (float?)null,
            onAir = OnAir,
            listeners = Listeners,
            activeStation = ActiveStationKey,
            lastDeviceId = _deviceId,
            devices,
            player,
            cabinRadio = Cabin,
            status = Status,
            log = Diagnostics.Log.Tail(),
        };
        foreach (var p in procs) p.Dispose();
        return System.Text.Json.JsonSerializer.Serialize(status, new System.Text.Json.JsonSerializerOptions
        {
            WriteIndented = true,
            Encoder = System.Text.Encodings.Web.JavaScriptEncoder.UnsafeRelaxedJsonEscaping,
        });
    }

    public void Start()
    {
        Diagnostics.Log.Write($"=== start {typeof(RadioService).Assembly.GetName().Version} exe={Environment.ProcessPath} port={Config.Port} players=[{string.Join(",", Config.PlayerProcesses)}] device~{Config.DeviceName}");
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
        _audioTimer.Change(250, 250);
        _pollTimer.Change(1500, 3000);
        _cabinTimer.Change(300, 5000);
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
        Diagnostics.Log.Write($"listener+ station={key} total={_server.ListenerCount}");
        _idleCts?.Cancel();
        StartAir();
        Changed?.Invoke();
        _ = SafeAsync(() => SwitchStationAsync(key));
    }

    private void OnListenerDisconnected(string key)
    {
        Diagnostics.Log.Write($"listener- station={key} total={_server.ListenerCount}");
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

            var candidates = await FindDeviceCandidatesAsync();
            if (candidates.Count == 0)
            {
                SetStatus($"Spotify не видит устройство «{Config.DeviceName}». В Spotifast включи воспроизведение на этом компьютере.");
                return;
            }
            var dev = candidates[0];
            _deviceId = dev.Id;
            var now = Now = await Api.GetPlayerAsync();
            bool sameDevice = now?.DeviceName == dev.Name;
            Diagnostics.Log.Write($"switch {key}: target device «{dev.Name}» active={dev.IsActive}; player on «{now?.DeviceName}» playing={now?.IsPlaying} ctx={now?.ContextUri}");

            if (string.IsNullOrEmpty(st.Uri) || (SameContext(now?.ContextUri, st.Uri)))
            {
                // Нужный плейлист уже выбран (или «Live») — только убедиться, что играет на нашем устройстве.
                if (!sameDevice)
                {
                    Diagnostics.Log.Write($"transfer to {dev.Name}");
                    await Api.TransferAsync(dev.Id, true);
                }
                else if (now == null || !now.IsPlaying) await Api.ResumeAsync(dev.Id);
            }
            else
            {
                try { await Api.SetShuffleAsync(Config.Shuffle, dev.Id); } catch { }
                Diagnostics.Log.Write($"play {st.Uri} on {dev.Name}");
                await Api.PlayContextAsync(dev.Id, st.Uri);
                _server.ClearBacklog();
            }
            SetStatus($"В эфире: {st.Name}");

            // Spotify может «играть» на устройстве, которое не выводит звук (например, старая регистрация
            // встроенного плеера Spotifast рядом с Soloist). Если в эфире тишина — пробуем следующее устройство.
            for (int i = 0; i < candidates.Count; i++)
            {
                if (await WaitForSoundAsync(TimeSpan.FromSeconds(6)))
                {
                    _goodDevice = candidates[i].Name;
                    Diagnostics.Log.Write($"sound ok on «{candidates[i].Name}», peak={_capture?.RecentPeak:F3}");
                    break;
                }
                if (_server.ListenerCount == 0) break;
                if (i + 1 >= candidates.Count)
                {
                    Diagnostics.Log.Write("no sound on any device");
                    SetStatus("Spotify играет, но звука от плеера нет. Проверь, что в Spotifast выбран воспроизводящий плеер.");
                    break;
                }
                var next = candidates[i + 1];
                Diagnostics.Log.Write($"silence on «{candidates[i].Name}» — transfer to «{next.Name}»");
                _deviceId = next.Id;
                await Api.TransferAsync(next.Id, true);
            }

            Now = await Api.GetPlayerAsync();
            Changed?.Invoke();
        }
        finally { _ops.Release(); }
    }

    private string? _goodDevice;

    private async Task<bool> WaitForSoundAsync(TimeSpan timeout)
    {
        var sw = Stopwatch.StartNew();
        while (sw.Elapsed < timeout)
        {
            await Task.Delay(300);
            EnsureCapture();
            if (_capture is { } c && c.RecentPeak > 0.0005f) return true;
        }
        return false;
    }

    private static bool SameContext(string? current, string wanted)
    {
        if (current == null) return false;
        if (wanted == "spotify:collection") return current.EndsWith(":collection", StringComparison.Ordinal);
        return current == wanted;
    }

    private async Task PauseIfOursAsync()
    {
        Diagnostics.Log.Write("pause requested");
        if (!Api.IsSignedIn) return;
        var now = await Api.GetPlayerAsync();
        if (now is { IsPlaying: true } && (now.DeviceName ?? "").Contains(Config.DeviceName, StringComparison.OrdinalIgnoreCase))
            await Api.PauseAsync();
        Now = await Api.GetPlayerAsync();
        Changed?.Invoke();
    }

    /// <summary>
    /// Устройства этого компьютера в порядке приоритета: то, где звук уже подтверждался; Soloist (если запущен);
    /// остальные с именем из настроек; компьютер с именем машины.
    /// </summary>
    private async Task<List<SpotifyDevice>> FindDeviceCandidatesAsync()
    {
        bool soloistRunning = Process.GetProcessesByName("soloist").Length > 0;
        for (int i = 0; i < 12; i++)
        {
            var devs = await Api.GetDevicesAsync();
            if (i == 0) Diagnostics.Log.Write("devices: " + string.Join("; ", devs.Select(x => $"{x.Name} [{x.Type}{(x.IsActive ? ", active" : "")}]")));
            var list = devs
                .Where(x => x.Name.Contains(Config.DeviceName, StringComparison.OrdinalIgnoreCase)
                         || (x.Type == "Computer" && x.Name.Equals(Environment.MachineName, StringComparison.OrdinalIgnoreCase)))
                .OrderByDescending(x => x.Name == _goodDevice)
                .ThenByDescending(x => soloistRunning && x.Name.Contains("Soloist", StringComparison.OrdinalIgnoreCase))
                .ThenByDescending(x => x.Name.Contains(Config.DeviceName, StringComparison.OrdinalIgnoreCase))
                .ToList();
            if (list.Count > 0) return list;
            await Task.Delay(1000);
        }
        return [];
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
            // Захват идёт по дереву процессов, а приглушать надо сессии всех процессов плеера,
            // включая помощники Spotifast (soloist.exe), которые могут выводить звук сами.
            _playerPids = procs.Select(p => p.Id).ToHashSet();
            foreach (var helper in Process.GetProcessesByName("soloist")) { _playerPids.Add(helper.Id); helper.Dispose(); }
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
            Diagnostics.Log.Write($"capture start pid={root.Id} ({root.ProcessName}) tree=[{string.Join(",", _playerPids)}] gain={cap.Gain}");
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
            if (Config.OnlyInGame)
            {
                // Плеер может открыть новую аудиосессию (смена трека/формата) на полной громкости:
                // тогда музыка звучит из колонок на 2–4 с раньше радио игры — «двоится». Ловим это быстро.
                int lowered = SessionMuter.SetQuiet(_playerPids, true);
                if (lowered > 0 && _capture is { TotalFrames: > 0 })
                    Diagnostics.Log.Write($"player session was audible in speakers — lowered {lowered} session(s)");
            }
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

    // ───────────────────────── Cabin Radio ─────────────────────────

    private void CabinTick()
    {
        try
        {
            var st = CabinRadio.Detect(Config.CabinRadioPath);
            if (st.LauncherPath != null && st.LauncherPath != Config.CabinRadioPath)
            {
                Config.CabinRadioPath = st.LauncherPath;
                Config.Save();
            }
            var old = Cabin;
            Cabin = st;
            if (old?.DspActive != st.DspActive || old?.Camera != st.Camera || old?.PluginInstalled != st.PluginInstalled)
                Diagnostics.Log.Write($"cabin radio: plugin={st.PluginInstalled} dsp={st.DspActive} ({st.DspHow}) camera={st.Camera} musicIntegration={st.MusicIntegrationOn}");
            if (st.MusicIntegrationOn && !_cabinWarned)
            {
                _cabinWarned = true;
                Notify?.Invoke("В Cabin Radio включена своя интеграция с музыкой — она приглушает радио игры, а с ним и станцию Spotify. Выключи её в Cabin Radio.");
            }
            if (!st.MusicIntegrationOn) _cabinWarned = false;
            if (old != st) Changed?.Invoke();
        }
        catch (Exception ex) { Diagnostics.Log.Write("cabin radio check failed: " + ex.Message); }
    }

    /// <summary>Открыть лаунчер Cabin Radio (настройки звука кабины, пресеты, CB-рация).</summary>
    public void OpenCabinRadio()
    {
        var exe = Cabin?.LauncherPath ?? CabinRadio.FindLauncher(Config.CabinRadioPath);
        if (exe == null) { SetStatus("Cabin Radio.exe не найден. Укажи путь в config.json (CabinRadioPath)."); return; }
        try { Process.Start(new ProcessStartInfo(exe) { UseShellExecute = true, WorkingDirectory = Path.GetDirectoryName(exe)! }); }
        catch (Exception ex) { SetStatus("Не удалось открыть Cabin Radio: " + ex.Message); }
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
        Diagnostics.Log.Write("status: " + s);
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
        _cabinTimer.Dispose();
        _game.Dispose();
        StopAir();
        _server.Dispose();
    }
}
