//! Звук: захват конкретного процесса (WASAPI process loopback), громкость его сессий в микшере
//! и тестовый генератор тона.
//!
//! Захват идёт во float32: даже при почти нулевой громкости сессии (−80 дБ) сигнал не теряет точности,
//! а наружу выходит PCM 44100 Гц, 16 бит, стерео, усиленный в `gain` раз.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::core::{implement, Interface, HSTRING, IUnknown, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::platform::{com_init, now_ms};

pub const SAMPLE_RATE: u32 = 44_100;
pub const CHANNELS: u16 = 2;

// ───────────────────────── захват процесса ─────────────────────────

#[derive(Default)]
struct Shared {
    gain: AtomicU32,
    hold_until: AtomicI64,
    stop: AtomicBool,
    running: AtomicBool,
    total_frames: AtomicU64,
    peak: AtomicU32,
    peak_stamp: AtomicI64,
}

pub type DataFn = Box<dyn FnMut(&[i16]) + Send>;
pub type FailFn = Box<dyn Fn(String) + Send>;

pub struct LoopbackCapture {
    pid: u32,
    sh: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl LoopbackCapture {
    pub fn start(pid: u32, gain: f32, on_data: DataFn, on_fail: FailFn) -> Self {
        let sh = Arc::new(Shared::default());
        sh.gain.store(gain.to_bits(), Ordering::Relaxed);
        sh.running.store(true, Ordering::Relaxed);
        let sh2 = sh.clone();
        let thread = std::thread::Builder::new()
            .name(format!("loopback-{pid}"))
            .spawn(move || {
                com_init();
                if let Err(e) = run(pid, &sh2, on_data) {
                    if !sh2.stop.load(Ordering::Relaxed) {
                        on_fail(e.to_string());
                    }
                }
                sh2.running.store(false, Ordering::Relaxed);
            })
            .ok();
        Self { pid, sh, thread }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }
    pub fn is_running(&self) -> bool {
        self.sh.running.load(Ordering::Relaxed)
    }
    pub fn total_frames(&self) -> u64 {
        self.sh.total_frames.load(Ordering::Relaxed)
    }
    pub fn gain(&self) -> f32 {
        f32::from_bits(self.sh.gain.load(Ordering::Relaxed))
    }

    /// Множитель громкости (компенсирует приглушённую сессию). При резкой смене 300 мс отдаём тишину:
    /// иначе звук, ещё «в пути» со старой громкостью, умножится на новый множитель и щёлкнет.
    pub fn set_gain(&self, value: f32) {
        let old = self.gain();
        if old > 0.0 && value > 0.0 && old.max(value) / old.min(value) > 1.5 {
            self.sh.hold_until.store(now_ms() + 300, Ordering::Relaxed);
        }
        self.sh.gain.store(value.to_bits(), Ordering::Relaxed);
    }

    /// Пик сигнала после усиления за последнюю секунду, 0..1.
    pub fn recent_peak(&self) -> f32 {
        if now_ms() - self.sh.peak_stamp.load(Ordering::Relaxed) < 1500 {
            f32::from_bits(self.sh.peak.load(Ordering::Relaxed))
        } else {
            0.0
        }
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivateHandler {
    done: std::sync::mpsc::SyncSender<()>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivateHandler_Impl {
    fn ActivateCompleted(
        &self,
        _op: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.done.try_send(());
        Ok(())
    }
}

/// PROPVARIANT с VT_BLOB (раскладка x64).
#[repr(C, align(8))]
struct BlobVariant {
    vt: u16,
    _r1: u16,
    _r2: u16,
    _r3: u16,
    cb: u32,
    _pad: u32,
    data: *const u8,
}

#[repr(C)]
struct ActivationParams {
    activation_type: u32, // AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK = 1
    target_pid: u32,
    mode: u32, // PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE = 0
}

fn activate_loopback(pid: u32) -> anyhow::Result<IAudioClient> {
    let params = ActivationParams { activation_type: 1, target_pid: pid, mode: 0 };
    let pv = BlobVariant {
        vt: 65, // VT_BLOB
        _r1: 0,
        _r2: 0,
        _r3: 0,
        cb: std::mem::size_of::<ActivationParams>() as u32,
        _pad: 0,
        data: &params as *const _ as *const u8,
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = ActivateHandler { done: tx }.into();
    unsafe {
        let op = ActivateAudioInterfaceAsync(
            &HSTRING::from("VAD\\Process_Loopback"),
            &IAudioClient::IID,
            Some(&pv as *const _ as *const PROPVARIANT),
            &handler,
        )?;
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| anyhow::anyhow!("активация захвата звука не завершилась за 5 с"))?;
        let mut hr = windows::core::HRESULT(0);
        let mut iface: Option<IUnknown> = None;
        op.GetActivateResult(&mut hr, &mut iface)?;
        hr.ok()?;
        Ok(iface.ok_or_else(|| anyhow::anyhow!("пустой интерфейс захвата"))?.cast()?)
    }
}

fn run(pid: u32, sh: &Shared, mut on_data: DataFn) -> anyhow::Result<()> {
    unsafe {
        let client = activate_loopback(pid)?;
        let fmt = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: CHANNELS,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &fmt, None)?;
        let evt: HANDLE = CreateEventW(None, false, false, None)?;
        let result = (|| -> anyhow::Result<()> {
            client.SetEventHandle(evt)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            let mut out: Vec<i16> = Vec::with_capacity(SAMPLE_RATE as usize * 2);
            while !sh.stop.load(Ordering::Relaxed) {
                let _ = WaitForSingleObject(evt, 100) == WAIT_OBJECT_0;
                while !sh.stop.load(Ordering::Relaxed) {
                    let packet = capture.GetNextPacketSize()?;
                    if packet == 0 {
                        break;
                    }
                    let mut data: *mut u8 = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut bflags = 0u32;
                    capture.GetBuffer(&mut data, &mut frames, &mut bflags, None, None)?;
                    let samples = frames as usize * CHANNELS as usize;
                    out.clear();
                    out.resize(samples, 0);
                    let silent = (bflags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0
                        || data.is_null()
                        || now_ms() < sh.hold_until.load(Ordering::Relaxed);
                    if !silent {
                        let src = std::slice::from_raw_parts(data as *const f32, samples);
                        let gain = f32::from_bits(sh.gain.load(Ordering::Relaxed)) * 32767.0;
                        for (d, s) in out.iter_mut().zip(src) {
                            *d = (s * gain).clamp(-32768.0, 32767.0) as i16;
                        }
                    }
                    capture.ReleaseBuffer(frames)?;
                    sh.total_frames.fetch_add(frames as u64, Ordering::Relaxed);
                    update_peak(sh, &out);
                    if !out.is_empty() {
                        on_data(&out);
                    }
                }
            }
            let _ = client.Stop();
            Ok(())
        })();
        let _ = CloseHandle(evt);
        result
    }
}

fn update_peak(sh: &Shared, buf: &[i16]) {
    // каждый второй кадр — достаточно для индикатора
    let max = buf.iter().step_by(4).map(|s| (*s as i32).unsigned_abs()).max().unwrap_or(0);
    let p = max as f32 / 32768.0;
    let now = now_ms();
    let old = f32::from_bits(sh.peak.load(Ordering::Relaxed));
    if p >= old || now - sh.peak_stamp.load(Ordering::Relaxed) > 1000 {
        sh.peak.store(p.to_bits(), Ordering::Relaxed);
        sh.peak_stamp.store(now, Ordering::Relaxed);
    }
}

// ───────────────────────── громкость сессий ─────────────────────────

/// Полный mute не подходит: Windows глушит и process loopback тоже. Поэтому в режиме
/// «звук только в игре» сессиям ставится громкость QUIET_LEVEL (≈ −80 дБ), а захват усиливает сигнал обратно.
pub const QUIET_LEVEL: f32 = 0.0001;

static SAVED: Mutex<Option<HashMap<String, f32>>> = Mutex::new(None);

unsafe fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

fn for_each_session(pids: &[u32], mut f: impl FnMut(&str, &ISimpleAudioVolume)) {
    com_init();
    unsafe {
        let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return };
        let Ok(coll) = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return };
        let count = coll.GetCount().unwrap_or(0);
        for i in 0..count {
            let r = (|| -> windows::core::Result<()> {
                let dev = coll.Item(i)?;
                let dev_id = take_pwstr(dev.GetId()?);
                let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
                let sessions = mgr.GetSessionEnumerator()?;
                for j in 0..sessions.GetCount()? {
                    let Ok(ctl) = sessions.GetSession(j) else { continue };
                    let Ok(ctl2) = ctl.cast::<IAudioSessionControl2>() else { continue };
                    let Ok(pid) = ctl2.GetProcessId() else { continue };
                    if !pids.contains(&pid) {
                        continue;
                    }
                    let inst = ctl2.GetSessionInstanceIdentifier().map(|p| take_pwstr(p)).unwrap_or_default();
                    let Ok(vol) = ctl.cast::<ISimpleAudioVolume>() else { continue };
                    f(&format!("{dev_id}|{inst}"), &vol);
                }
                Ok(())
            })();
            let _ = r; // устройство могло пропасть
        }
    }
}

/// Приглушить (true) или вернуть исходную громкость (false). Возвращает число изменённых сессий.
pub fn set_quiet(pids: &[u32], quiet: bool) -> usize {
    let mut changed = 0;
    let mut guard = SAVED.lock().unwrap();
    let saved = guard.get_or_insert_with(HashMap::new);
    for_each_session(pids, |key, vol| unsafe {
        let Ok(v) = vol.GetMasterVolume() else { return };
        if quiet {
            if v > QUIET_LEVEL * 1.5 {
                saved.insert(key.to_string(), v);
                if vol.SetMasterVolume(QUIET_LEVEL, std::ptr::null()).is_ok() {
                    changed += 1;
                }
            } else if !saved.contains_key(key) {
                // Уже приглушена (например, прошлым запуском) — исходная громкость неизвестна, вернём 100%.
                saved.insert(key.to_string(), 1.0);
            }
            if vol.GetMute().map(|m| m.as_bool()).unwrap_or(false) {
                let _ = vol.SetMute(false, std::ptr::null());
            }
        } else {
            let restore = saved.remove(key).unwrap_or(1.0);
            if v <= QUIET_LEVEL * 1.5 && vol.SetMasterVolume(restore, std::ptr::null()).is_ok() {
                changed += 1;
            }
        }
    });
    changed
}

/// Текущая громкость сессий процессов (максимум по всем устройствам), 1 если сессий нет.
pub fn get_volume(pids: &[u32]) -> f32 {
    let mut max = -1f32;
    for_each_session(pids, |_, vol| unsafe {
        let muted = vol.GetMute().map(|m| m.as_bool()).unwrap_or(false);
        let v = if muted { 0.0 } else { vol.GetMasterVolume().unwrap_or(1.0) };
        max = max.max(v);
    });
    if max < 0.0 {
        1.0
    } else {
        max
    }
}

/// Множитель компенсации для громкости сессии.
pub fn compensation(vol: f32) -> f32 {
    if vol <= 0.0 {
        0.0
    } else {
        (1.0 / vol).min(1.0 / QUIET_LEVEL)
    }
}

// ───────────────────────── тестовый тон ─────────────────────────

/// Играет синус 440 Гц на устройстве по умолчанию (для самопроверки захвата).
pub fn play_tone(seconds: u32) -> anyhow::Result<()> {
    com_init();
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let mix = client.GetMixFormat()?;
        let channels = (*mix).nChannels as usize;
        let rate = (*mix).nSamplesPerSec as f64;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, mix, None)?;
        let buffer_frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        let total = (rate * seconds as f64) as u64;
        let mut n = 0u64;
        while n < total {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let padding = client.GetCurrentPadding()?;
            let free = (buffer_frames - padding) as usize;
            if free == 0 {
                continue;
            }
            let p = render.GetBuffer(free as u32)? as *mut f32; // общий формат микшера — float32
            let out = std::slice::from_raw_parts_mut(p, free * channels);
            for f in 0..free {
                let v = (0.2 * (2.0 * std::f64::consts::PI * 440.0 * (n + f as u64) as f64 / rate).sin()) as f32;
                for c in 0..channels {
                    out[f * channels + c] = v;
                }
            }
            render.ReleaseBuffer(free as u32, 0)?;
            n += free as u64;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = client.Stop();
        CoTaskMemFree(Some(mix as *const _));
        Ok(())
    }
}

#[cfg(test)]
mod capture_probe {
    /// Записать звук процесса в файл (диагностика): CAP_PID, CAP_SECS, CAP_OUT (PCM 44.1 кГц, s16, стерео).
    #[test]
    #[ignore = "диагностика, нужен запущенный процесс"]
    fn record_process() {
        use std::io::Write;
        let pid: u32 = std::env::var("CAP_PID").unwrap().parse().unwrap();
        let secs: u64 = std::env::var("CAP_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20);
        let out = std::env::var("CAP_OUT").unwrap();
        let file = std::sync::Arc::new(std::sync::Mutex::new(std::fs::File::create(&out).unwrap()));
        let f2 = file.clone();
        let cap = super::LoopbackCapture::start(
            pid,
            1.0,
            Box::new(move |d: &[i16]| {
                let b: Vec<u8> = d.iter().flat_map(|s| s.to_le_bytes()).collect();
                let _ = f2.lock().unwrap().write_all(&b);
            }),
            Box::new(|e| eprintln!("capture failed: {e}")),
        );
        std::thread::sleep(std::time::Duration::from_secs(secs));
        println!("frames={}", cap.total_frames());
        drop(cap);
    }
}
