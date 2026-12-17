using System.Diagnostics;
using Ets2SpotifyRadio.Audio;
using NAudio.Wave;
using NAudio.Wave.SampleProviders;

namespace Ets2SpotifyRadio.Diagnostics;

/// <summary>
/// Диагностика: «--tone» играет синус, «--selftest» проверяет, что захват процесса работает
/// и продолжает получать звук, когда сессия процесса заглушена в микшере.
/// </summary>
public static class SelfTest
{
    public static void PlayTone(int seconds)
    {
        var gen = new SignalGenerator(44100, 2) { Frequency = 440, Gain = 0.2, Type = SignalGeneratorType.Sin };
        using var output = new WasapiOut();
        output.Init(gen.Take(TimeSpan.FromSeconds(seconds)));
        output.Play();
        while (output.PlaybackState == PlaybackState.Playing) Thread.Sleep(100);
    }

    public static string Run()
    {
        var log = new System.Text.StringBuilder();
        var exe = Environment.ProcessPath!;
        using var child = Process.Start(new ProcessStartInfo(exe, "--tone 12") { UseShellExecute = false })!;
        Thread.Sleep(1500);

        double Measure(string label, float gain = 1f)
        {
            long sum = 0, n = 0, bytes = 0;
            using var cap = new ProcessLoopbackCapture(child.Id) { Gain = gain };
            Exception? err = null;
            cap.Failed += e => err = e;
            cap.DataAvailable += (b, len) =>
            {
                bytes += len;
                for (int i = 0; i + 1 < len; i += 2) { short s = BitConverter.ToInt16(b, i); sum += (long)s * s; n++; }
            };
            cap.Start();
            Thread.Sleep(2000);
            cap.Dispose();
            double rms = n > 0 ? Math.Sqrt((double)sum / n) : 0;
            log.AppendLine($"{label}: bytes={bytes} rms={rms:F0} err={err?.Message}");
            return rms;
        }

        Measure("unmuted");
        int m = SessionMuter.SetQuiet(new[] { child.Id }, true);
        var vol = SessionMuter.GetVolume(new[] { child.Id });
        log.AppendLine($"quiet sessions: {m}, volume={vol}");
        Thread.Sleep(300);
        Measure("quiet raw");
        Measure("quiet compensated", 1f / vol);
        SessionMuter.SetQuiet(new[] { child.Id }, false);
        log.AppendLine($"restored volume={SessionMuter.GetVolume(new[] { child.Id })}");
        try { child.Kill(); } catch { }
        return log.ToString();
    }
}

