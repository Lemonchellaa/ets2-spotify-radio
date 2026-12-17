using System.Runtime.InteropServices;

namespace Ets2SpotifyRadio.Audio;

/// <summary>
/// Захват звука конкретного процесса (и его дочерних процессов) через WASAPI process loopback.
/// Требует Windows 10 2004 (build 19041) или новее. Внутри захват идёт во float32 (без потерь даже
/// при почти нулевой громкости сессии), на выходе — PCM 44100 Гц, 16 бит, стерео с усилением Gain.
/// </summary>
public sealed class ProcessLoopbackCapture : IDisposable
{
    public const int SampleRate = 44100;
    public const int Channels = 2;
    public const int BytesPerFrame = 4;        // выход: 16 бит стерео
    private const int FloatFrame = 8;          // вход: float32 стерео

    private volatile float _gain = 1f;
    private long _holdUntil;

    /// <summary>
    /// Множитель громкости (компенсирует приглушённую сессию). Меняется на лету.
    /// При резкой смене (громкость сессии только что приглушили/вернули) 300 мс отдаём тишину:
    /// иначе звук, который ещё «в пути» со старой громкостью, умножится на новый множитель и щёлкнет.
    /// </summary>
    public float Gain
    {
        get => _gain;
        set
        {
            float old = _gain;
            if (old > 0 && value > 0 && Math.Max(old, value) / Math.Min(old, value) > 1.5f)
                Interlocked.Exchange(ref _holdUntil, Environment.TickCount64 + 300);
            _gain = value;
        }
    }

    private readonly int _pid;
    private Thread? _thread;
    private volatile bool _stop;

    /// <summary>Вызывается в потоке захвата. Буфер переиспользуется — копируй данные сразу.</summary>
    public event Action<byte[], int>? DataAvailable;
    public event Action<Exception>? Failed;

    /// <summary>Всего получено кадров (для диагностики).</summary>
    public long TotalFrames;
    /// <summary>Пик сигнала после усиления за последнюю секунду, 0..1.</summary>
    public float RecentPeak => Environment.TickCount64 - _peakStamp < 1500 ? _peak : 0;
    private volatile float _peak;
    private long _peakStamp;

    public int ProcessId => _pid;
    public bool IsRunning => _thread is { IsAlive: true };

    public ProcessLoopbackCapture(int pid) => _pid = pid;

    public void Start()
    {
        if (_thread != null) return;
        _thread = new Thread(Run) { IsBackground = true, Name = $"loopback-{_pid}" };
        _thread.SetApartmentState(ApartmentState.MTA);
        _thread.Start();
    }

    public void Dispose()
    {
        _stop = true;
        _thread?.Join(2000);
    }

    private void Run()
    {
        IAudioClient? client = null;
        IAudioCaptureClient? capture = null;
        using var evt = new AutoResetEvent(false);
        try
        {
            client = Activate(_pid);
            var fmt = new WAVEFORMATEX
            {
                wFormatTag = 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels = Channels,
                nSamplesPerSec = SampleRate,
                wBitsPerSample = 32,
                nBlockAlign = FloatFrame,
                nAvgBytesPerSec = SampleRate * FloatFrame,
                cbSize = 0,
            };
            const uint flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK |
                               AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            Check(client.Initialize(0, flags, 2_000_000, 0, ref fmt, IntPtr.Zero), "Initialize");
            Check(client.SetEventHandle(evt.SafeWaitHandle.DangerousGetHandle()), "SetEventHandle");
            var iid = typeof(IAudioCaptureClient).GUID;
            Check(client.GetService(ref iid, out var svc), "GetService");
            capture = (IAudioCaptureClient)svc;
            Check(client.Start(), "Start");

            var buf = new byte[SampleRate * BytesPerFrame];
            while (!_stop)
            {
                evt.WaitOne(100);
                while (!_stop)
                {
                    Check(capture.GetNextPacketSize(out uint packet), "GetNextPacketSize");
                    if (packet == 0) break;
                    Check(capture.GetBuffer(out IntPtr data, out uint frames, out uint bflags, out _, out _), "GetBuffer");
                    int bytes = (int)frames * BytesPerFrame;
                    if (buf.Length < bytes) buf = new byte[bytes];
                    if ((bflags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 || data == IntPtr.Zero ||
                        Environment.TickCount64 < Interlocked.Read(ref _holdUntil))
                        Array.Clear(buf, 0, bytes);
                    else
                        ConvertFloatTo16(data, (int)frames * Channels, buf, Gain);
                    Check(capture.ReleaseBuffer(frames), "ReleaseBuffer");
                    Interlocked.Add(ref TotalFrames, frames);
                    UpdatePeak(buf, bytes);
                    if (bytes > 0) DataAvailable?.Invoke(buf, bytes);
                }
            }
            client.Stop();
        }
        catch (Exception ex)
        {
            if (!_stop) Failed?.Invoke(ex);
        }
        finally
        {
            if (capture != null) Marshal.ReleaseComObject(capture);
            if (client != null) Marshal.ReleaseComObject(client);
        }
    }

    private void UpdatePeak(byte[] buf, int bytes)
    {
        int max = 0;
        for (int i = 0; i + 1 < bytes; i += 8) // каждый второй кадр — достаточно для индикатора
        {
            int v = Math.Abs((int)BitConverter.ToInt16(buf, i));
            if (v > max) max = v;
        }
        float p = max / 32768f;
        long now = Environment.TickCount64;
        if (p >= _peak || now - _peakStamp > 1000) { _peak = p; _peakStamp = now; }
    }

    private static unsafe void ConvertFloatTo16(IntPtr src, int samples, byte[] dst, float gain)
    {
        float* f = (float*)src;
        fixed (byte* d = dst)
        {
            short* s = (short*)d;
            for (int i = 0; i < samples; i++)
            {
                float v = f[i] * gain * 32767f;
                s[i] = v >= 32767f ? (short)32767 : v <= -32768f ? (short)-32768 : (short)v;
            }
        }
    }

    private static IAudioClient Activate(int pid)
    {
        // AUDIOCLIENT_ACTIVATION_PARAMS { ActivationType = PROCESS_LOOPBACK, TargetProcessId, Mode = INCLUDE_TREE }
        IntPtr p = Marshal.AllocHGlobal(12);
        IntPtr pv = Marshal.AllocHGlobal(24); // PROPVARIANT (x64)
        try
        {
            Marshal.WriteInt32(p, 0, 1);
            Marshal.WriteInt32(p, 4, pid);
            Marshal.WriteInt32(p, 8, 0);
            for (int i = 0; i < 24; i += 4) Marshal.WriteInt32(pv, i, 0);
            Marshal.WriteInt16(pv, 0, 65); // VT_BLOB
            Marshal.WriteInt32(pv, 8, 12); // blob.cbSize
            Marshal.WriteIntPtr(pv, IntPtr.Size == 8 ? 16 : 12, p); // blob.pBlobData

            var handler = new CompletionHandler();
            ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, typeof(IAudioClient).GUID, pv, handler, out var op);
            if (!handler.Done.Wait(5000)) throw new TimeoutException("Активация захвата звука не завершилась за 5 с");
            op.GetActivateResult(out int hr, out object iface);
            Check(hr, "ActivateAudioInterfaceAsync");
            Marshal.ReleaseComObject(op);
            return (IAudioClient)iface;
        }
        finally
        {
            Marshal.FreeHGlobal(pv);
            Marshal.FreeHGlobal(p);
        }
    }

    private static void Check(int hr, string what)
    {
        if (hr < 0) throw new InvalidOperationException($"{what}: 0x{hr:X8}", Marshal.GetExceptionForHR(hr));
    }

    private const string VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK = "VAD\\Process_Loopback";
    private const uint AUDCLNT_STREAMFLAGS_LOOPBACK = 0x00020000;
    private const uint AUDCLNT_STREAMFLAGS_EVENTCALLBACK = 0x00040000;
    private const uint AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY = 0x08000000;
    private const uint AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM = 0x80000000;
    private const uint AUDCLNT_BUFFERFLAGS_SILENT = 0x2;

    [DllImport("Mmdevapi.dll", ExactSpelling = true, PreserveSig = false)]
    private static extern void ActivateAudioInterfaceAsync(
        [MarshalAs(UnmanagedType.LPWStr)] string deviceInterfacePath,
        [MarshalAs(UnmanagedType.LPStruct)] Guid riid,
        IntPtr activationParams,
        IActivateAudioInterfaceCompletionHandler completionHandler,
        out IActivateAudioInterfaceAsyncOperation activationOperation);

    [StructLayout(LayoutKind.Sequential, Pack = 2)]
    private struct WAVEFORMATEX
    {
        public ushort wFormatTag;
        public ushort nChannels;
        public int nSamplesPerSec;
        public int nAvgBytesPerSec;
        public ushort nBlockAlign;
        public ushort wBitsPerSample;
        public ushort cbSize;
    }

    [ComImport, Guid("41D949AB-9862-444A-80F6-C261334DA5EB"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IActivateAudioInterfaceCompletionHandler
    {
        void ActivateCompleted(IActivateAudioInterfaceAsyncOperation activateOperation);
    }

    [ComImport, Guid("72A22D78-CDE4-431D-B8CC-843A71199B6D"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IActivateAudioInterfaceAsyncOperation
    {
        void GetActivateResult(out int activateResult, [MarshalAs(UnmanagedType.IUnknown)] out object activatedInterface);
    }

    [ComImport, Guid("94EA2B94-E9CC-49E0-C0FF-EE64CA8F5B90"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IAgileObject { }

    [ComVisible(true)]
    private sealed class CompletionHandler : IActivateAudioInterfaceCompletionHandler, IAgileObject
    {
        public readonly ManualResetEventSlim Done = new(false);
        public void ActivateCompleted(IActivateAudioInterfaceAsyncOperation activateOperation) => Done.Set();
    }

    [ComImport, Guid("1CB9AD4C-DBFA-4C32-B178-C2F568A703B2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IAudioClient
    {
        [PreserveSig] int Initialize(int shareMode, uint streamFlags, long hnsBufferDuration, long hnsPeriodicity, ref WAVEFORMATEX format, IntPtr audioSessionGuid);
        [PreserveSig] int GetBufferSize(out uint numBufferFrames);
        [PreserveSig] int GetStreamLatency(out long latency);
        [PreserveSig] int GetCurrentPadding(out uint numPaddingFrames);
        [PreserveSig] int IsFormatSupported(int shareMode, IntPtr format, out IntPtr closestMatch);
        [PreserveSig] int GetMixFormat(out IntPtr deviceFormat);
        [PreserveSig] int GetDevicePeriod(out long defaultPeriod, out long minimumPeriod);
        [PreserveSig] int Start();
        [PreserveSig] int Stop();
        [PreserveSig] int Reset();
        [PreserveSig] int SetEventHandle(IntPtr eventHandle);
        [PreserveSig] int GetService(ref Guid interfaceId, [MarshalAs(UnmanagedType.IUnknown)] out object service);
    }

    [ComImport, Guid("C8ADBD64-E71E-48A0-A4DE-185C395CD317"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IAudioCaptureClient
    {
        [PreserveSig] int GetBuffer(out IntPtr data, out uint numFramesToRead, out uint flags, out ulong devicePosition, out ulong qpcPosition);
        [PreserveSig] int ReleaseBuffer(uint numFramesRead);
        [PreserveSig] int GetNextPacketSize(out uint numFramesInNextPacket);
    }
}

