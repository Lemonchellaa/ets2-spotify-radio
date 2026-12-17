using System.Collections.Concurrent;
using System.Net;
using System.Net.Sockets;
using System.Text;

namespace Ets2SpotifyRadio.Net;

/// <summary>
/// Мини-сервер «интернет-радио» на 127.0.0.1. Игра открывает http://127.0.0.1:PORT/station/KEY,
/// сервер сообщает, какую станцию выбрали, и отдаёт общий MP3-поток всем слушателям.
/// </summary>
public sealed class StreamServer : IDisposable
{
    private readonly int _port;
    private TcpListener? _listener;
    private readonly ConcurrentDictionary<Listener, byte> _clients = new();
    private readonly object _backlogLock = new();
    private readonly LinkedList<byte[]> _backlog = new();
    private int _backlogBytes;
    private CancellationTokenSource? _cts;
    private long _lastDisconnect = -100_000;

    public int Port => _port;
    public int ListenerCount => _clients.Count;
    public string? LastStation { get; private set; }

    /// <summary>Подключился слушатель к станции (ключ станции).</summary>
    public event Action<string>? ListenerConnected;
    /// <summary>Слушатель отключился (ключ станции).</summary>
    public event Action<string>? ListenerDisconnected;

    /// <summary>Отдаёт JSON для http://127.0.0.1:PORT/status (диагностика).</summary>
    public Func<Task<string>>? StatusProvider { get; set; }

    /// <summary>Держать только одно подключение к станциям (новое вытесняет старое).</summary>
    public bool SingleListener { get; set; } = true;

    public StreamServer(int port) => _port = port;

    public void Start()
    {
        _cts = new CancellationTokenSource();
        _listener = new TcpListener(IPAddress.Loopback, _port);
        _listener.Start();
        _ = AcceptLoop(_cts.Token);
    }

    public void Dispose()
    {
        _cts?.Cancel();
        try { _listener?.Stop(); } catch { }
        foreach (var c in _clients.Keys) c.Close();
    }

    /// <summary>Раздать кусок MP3 всем слушателям.</summary>
    public void Broadcast(byte[] chunk)
    {
        lock (_backlogLock)
        {
            _backlog.AddLast(chunk);
            _backlogBytes += chunk.Length;
            while (_backlogBytes > 24_000 && _backlog.First != null) // ≈0,6 с при 320 кбит/с
            {
                _backlogBytes -= _backlog.First.Value.Length;
                _backlog.RemoveFirst();
            }
        }
        foreach (var c in _clients.Keys) c.Enqueue(chunk);
    }

    public void ClearBacklog()
    {
        lock (_backlogLock) { _backlog.Clear(); _backlogBytes = 0; }
    }

    private async Task AcceptLoop(CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            TcpClient tcp;
            try { tcp = await _listener!.AcceptTcpClientAsync(ct); }
            catch { break; }
            _ = Handle(tcp, ct);
        }
    }

    private async Task Handle(TcpClient tcp, CancellationToken ct)
    {
        tcp.NoDelay = true;
        var stream = tcp.GetStream();
        string method, path;
        try
        {
            (method, path) = await ReadRequest(stream, ct);
        }
        catch { tcp.Dispose(); return; }

        if (path.StartsWith("/status", StringComparison.OrdinalIgnoreCase) && StatusProvider != null)
        {
            string json;
            try { json = await StatusProvider(); } catch (Exception ex) { json = $"{{\"error\":\"{ex.Message.Replace("\"", "'")}\"}}"; }
            var body = Encoding.UTF8.GetBytes(json);
            var head = $"HTTP/1.0 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {body.Length}\r\nConnection: close\r\n\r\n";
            try { await stream.WriteAsync(Encoding.ASCII.GetBytes(head), ct); await stream.WriteAsync(body, ct); } catch { }
            tcp.Dispose();
            return;
        }

        if (!path.StartsWith("/station/", StringComparison.OrdinalIgnoreCase))
        {
            var body = Encoding.UTF8.GetBytes("ETS2 Spotify Radio работает. Станции: /station/<key>\n");
            var head = $"HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {body.Length}\r\nConnection: close\r\n\r\n";
            try
            {
                await stream.WriteAsync(Encoding.ASCII.GetBytes(head), ct);
                if (method != "HEAD") await stream.WriteAsync(body, ct);
            }
            catch { }
            tcp.Dispose();
            return;
        }

        var key = Uri.UnescapeDataString(path["/station/".Length..]);
        int q = key.IndexOfAny(['?', '#']);
        if (q >= 0) key = key[..q];
        if (key.EndsWith(".mp3", StringComparison.OrdinalIgnoreCase)) key = key[..^4];

        var headers = "HTTP/1.0 200 OK\r\n" +
                      "Content-Type: audio/mpeg\r\n" +
                      "icy-name: ETS2 Spotify Radio\r\n" +
                      "icy-pub: 0\r\n" +
                      "Cache-Control: no-cache, no-store\r\n" +
                      "Connection: close\r\n\r\n";
        try { await stream.WriteAsync(Encoding.ASCII.GetBytes(headers), ct); }
        catch { tcp.Dispose(); return; }
        if (method == "HEAD") { tcp.Dispose(); return; }

        var listener = new Listener(tcp, stream);
        // Хвост эфира (≈0,6 с) ускоряет старт для нового слушателя. Но если игра просто переподключилась
        // (или открыла второй поток), этот кусок она уже проиграла — повтор звучит как «двоится».
        bool reconnect = _clients.Count > 0 || Environment.TickCount64 - Interlocked.Read(ref _lastDisconnect) < 5000;
        if (!reconnect)
            lock (_backlogLock) foreach (var b in _backlog) listener.Enqueue(b);
        Diagnostics.Log.Write(reconnect ? "stream: reconnect, backlog skipped" : "stream: new listener, backlog sent");
        _clients[listener] = 0;
        LastStation = key;
        if (SingleListener)
        {
            // Игре нужен один поток. Если она открыла новый, не закрыв старый, два потока звучат
            // одновременно со сдвигом — «двоится». Новое соединение вытесняет старые.
            foreach (var old in _clients.Keys)
                if (old != listener)
                {
                    Diagnostics.Log.Write("second stream from the game — closing the older one");
                    old.Close();
                }
        }
        ListenerConnected?.Invoke(key);
        try { await listener.RunAsync(ct); }
        finally
        {
            _clients.TryRemove(listener, out _);
            listener.Close();
            Interlocked.Exchange(ref _lastDisconnect, Environment.TickCount64);
            ListenerDisconnected?.Invoke(key);
        }
    }

    private static async Task<(string method, string path)> ReadRequest(NetworkStream s, CancellationToken ct)
    {
        var buf = new byte[8192];
        int total = 0;
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(5000);
        while (total < buf.Length)
        {
            int n = await s.ReadAsync(buf.AsMemory(total), timeout.Token);
            if (n == 0) break;
            total += n;
            if (Encoding.ASCII.GetString(buf, 0, total).Contains("\r\n\r\n")) break;
        }
        var first = Encoding.ASCII.GetString(buf, 0, total).Split("\r\n")[0];
        var parts = first.Split(' ');
        if (parts.Length < 2) throw new IOException("bad request");
        return (parts[0].ToUpperInvariant(), parts[1]);
    }

    private sealed class Listener(TcpClient tcp, NetworkStream stream)
    {
        private readonly BlockingCollection<byte[]> _queue = new(new ConcurrentQueue<byte[]>(), 400);

        public void Enqueue(byte[] chunk)
        {
            if (!_queue.TryAdd(chunk)) Close(); // слушатель завис — отключаем, игра переподключится
        }

        public async Task RunAsync(CancellationToken ct)
        {
            // Отдельная задача на чтение: так узнаём, что игра закрыла соединение, даже если данных нет.
            var reader = Task.Run(async () =>
            {
                var tmp = new byte[256];
                try { while (await stream.ReadAsync(tmp, ct) > 0) { } } catch { }
                Close();
            }, ct);

            await Task.Run(() =>
            {
                try
                {
                    foreach (var chunk in _queue.GetConsumingEnumerable(ct))
                        stream.Write(chunk, 0, chunk.Length);
                }
                catch { }
            }, ct).ContinueWith(_ => { });
        }

        public void Close()
        {
            try { _queue.CompleteAdding(); } catch { }
            try { tcp.Close(); } catch { }
        }
    }
}
