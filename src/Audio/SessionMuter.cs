using NAudio.CoreAudioApi;

namespace Ets2SpotifyRadio.Audio;

/// <summary>
/// Управляет громкостью аудиосессий процессов в «Микшере громкости» Windows.
///
/// Полный mute не подходит: Windows глушит и process loopback тоже. Поэтому для режима
/// «звук только в игре» ставим сессии громкость <see cref="QuietLevel"/> (≈ −80 дБ, в колонках не слышно),
/// а захват во float32 усиливает сигнал обратно в 1/QuietLevel раз — без потери качества.
/// </summary>
public static class SessionMuter
{
    public const float QuietLevel = 0.0001f;

    private static readonly Dictionary<string, float> Saved = new();

    /// <summary>Приглушить (true) или вернуть исходную громкость (false). Возвращает число изменённых сессий.</summary>
    public static int SetQuiet(ICollection<int> pids, bool quiet)
    {
        int changed = 0;
        ForEachSession(pids, (key, s) =>
        {
            var vol = s.SimpleAudioVolume;
            if (quiet)
            {
                if (vol.Volume > QuietLevel * 1.5f)
                {
                    Saved[key] = vol.Volume;
                    vol.Volume = QuietLevel;
                    changed++;
                }
                else if (!Saved.ContainsKey(key))
                {
                    // Уже приглушена (например, прошлым запуском) — исходная громкость неизвестна, вернём 100%.
                    Saved[key] = 1f;
                }
                if (vol.Mute) vol.Mute = false;
            }
            else
            {
                var restore = Saved.TryGetValue(key, out var v) ? v : 1f;
                if (vol.Volume <= QuietLevel * 1.5f) { vol.Volume = restore; changed++; }
                Saved.Remove(key);
            }
        });
        return changed;
    }

    /// <summary>Текущая громкость сессии процесса (максимум по всем устройствам), 1 если сессии нет.</summary>
    public static float GetVolume(ICollection<int> pids)
    {
        float max = -1;
        ForEachSession(pids, (_, s) =>
        {
            var v = s.SimpleAudioVolume.Mute ? 0f : s.SimpleAudioVolume.Volume;
            if (v > max) max = v;
        });
        return max < 0 ? 1f : max;
    }

    private static void ForEachSession(ICollection<int> pids, Action<string, AudioSessionControl> action)
    {
        try
        {
            using var en = new MMDeviceEnumerator();
            foreach (var dev in en.EnumerateAudioEndPoints(DataFlow.Render, DeviceState.Active))
            {
                try
                {
                    var mgr = dev.AudioSessionManager;
                    mgr.RefreshSessions();
                    var sessions = mgr.Sessions;
                    for (int i = 0; i < sessions.Count; i++)
                    {
                        var s = sessions[i];
                        if (!pids.Contains((int)s.GetProcessID)) continue;
                        action(dev.ID + "|" + s.GetSessionInstanceIdentifier, s);
                    }
                }
                catch { /* устройство могло пропасть */ }
                finally { dev.Dispose(); }
            }
        }
        catch { }
    }
}
