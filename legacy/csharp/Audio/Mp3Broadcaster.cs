using System.Diagnostics;
using NAudio.Lame;
using NAudio.Wave;

namespace Ets2SpotifyRadio.Audio;

/// <summary>
/// Принимает PCM от захвата, держит ровный темп «реального времени» (дополняя паузы тишиной,
/// чтобы игра не обрывала поток), кодирует в MP3 и раздаёт байты подписчикам.
/// </summary>
public sealed class Mp3Broadcaster : IDisposable
{
    private const int Rate = ProcessLoopbackCapture.SampleRate;
    private const int Frame = ProcessLoopbackCapture.BytesPerFrame;
    private const int PrebufferFrames = Rate / 10;     // 100 мс подушка от рывков захвата
    private const int MaxLatencyFrames = Rate / 2;     // больше 500 мс в очереди — отбрасываем старое

    private readonly int _bitrate;
    private readonly object _lock = new();
    private readonly byte[] _ring = new byte[Rate * Frame * 4];
    private int _read, _count;
    private bool _primed;
    private Thread? _thread;
    private volatile bool _stop;

    /// <summary>Готовый кусок MP3 (вызывается в потоке кодера).</summary>
    public event Action<byte[]>? Mp3Chunk;

    public Mp3Broadcaster(int bitrateKbps) => _bitrate = bitrateKbps;

    public void Start()
    {
        if (_thread != null) return;
        _thread = new Thread(Pump) { IsBackground = true, Name = "mp3-pump", Priority = ThreadPriority.AboveNormal };
        _thread.Start();
    }

    public void Dispose()
    {
        _stop = true;
        _thread?.Join(2000);
    }

    /// <summary>Добавить PCM 16 бит стерео 44,1 кГц.</summary>
    public void Write(byte[] data, int length)
    {
        lock (_lock)
        {
            int cap = _ring.Length;
            if (length > cap) { data = data[(length - cap)..length]; length = cap; }
            int write = (_read + _count) % cap;
            int first = Math.Min(length, cap - write);
            Buffer.BlockCopy(data, 0, _ring, write, first);
            if (first < length) Buffer.BlockCopy(data, first, _ring, 0, length - first);
            _count += length;
            if (_count > cap) { _read = (_read + _count - cap) % cap; _count = cap; }

            int maxBytes = MaxLatencyFrames * Frame;
            if (_count > maxBytes)
            {
                int drop = _count - maxBytes / 2;
                drop -= drop % Frame;
                _read = (_read + drop) % cap; _count -= drop;
            }
        }
    }

    private int Take(byte[] dst, int bytes)
    {
        lock (_lock)
        {
            if (!_primed)
            {
                if (_count < PrebufferFrames * Frame) { Array.Clear(dst, 0, bytes); return 0; }
                _primed = true;
            }
            int n = Math.Min(bytes, _count);
            int cap = _ring.Length;
            int first = Math.Min(n, cap - _read);
            Buffer.BlockCopy(_ring, _read, dst, 0, first);
            if (first < n) Buffer.BlockCopy(_ring, 0, dst, first, n - first);
            _read = (_read + n) % cap; _count -= n;
            if (n < bytes)
            {
                Array.Clear(dst, n, bytes - n);
                _primed = false; // опустошились — снова копим подушку
            }
            return n;
        }
    }

    private void Pump()
    {
        var sink = new ChunkStream(b => Mp3Chunk?.Invoke(b));
        using var writer = new LameMP3FileWriter(sink, new WaveFormat(Rate, 16, 2), _bitrate);
        var sw = Stopwatch.StartNew();
        long framesSent = 0;
        var buf = new byte[Rate * Frame];
        while (!_stop)
        {
            Thread.Sleep(20);
            long due = (long)(sw.Elapsed.TotalSeconds * Rate) - framesSent;
            if (due <= 0) continue;
            if (due > Rate) { framesSent += due - Rate; due = Rate; } // после «заморозки» не догоняем больше секунды
            int bytes = (int)due * Frame;
            Take(buf, bytes);
            writer.Write(buf, 0, bytes);
            framesSent += due;
        }
    }

    /// <summary>Поток-приёмник для LAME: каждый Write превращается в событие с копией данных.</summary>
    private sealed class ChunkStream(Action<byte[]> onChunk) : Stream
    {
        public override void Write(byte[] buffer, int offset, int count)
        {
            if (count <= 0) return;
            onChunk(buffer.AsSpan(offset, count).ToArray());
        }
        public override bool CanRead => false;
        public override bool CanSeek => false;
        public override bool CanWrite => true;
        public override long Length => 0;
        public override long Position { get => 0; set { } }
        public override void Flush() { }
        public override int Read(byte[] buffer, int offset, int count) => throw new NotSupportedException();
        public override long Seek(long offset, SeekOrigin origin) => throw new NotSupportedException();
        public override void SetLength(long value) => throw new NotSupportedException();
    }
}
