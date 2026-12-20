//! Эфир: принимает PCM от захвата, держит ровный темп реального времени (паузы дополняются тишиной,
//! чтобы игра не обрывала поток), кодирует в MP3 (LAME) и отдаёт готовые куски подписчику.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use mp3lame_encoder::{Bitrate, Builder, InterleavedPcm, Quality};

use crate::audio::SAMPLE_RATE;

const RATE: usize = SAMPLE_RATE as usize;
const PREBUFFER: usize = RATE / 10 * 2; // 100 мс подушка (в сэмплах, стерео)
const MAX_LATENCY: usize = RATE / 2 * 2; // больше 500 мс в очереди — отбрасываем старое

#[derive(Default)]
struct Ring {
    buf: VecDeque<i16>,
    primed: bool,
    /// Счётчики сбоев темпа (для лога): захват не успел / накопилось лишнее.
    underruns: u32,
    overflows: u32,
}

/// Длина сглаживания на стыках (мс → сэмплов стерео): резкий обрыв волны слышен как щелчок.
const FADE: usize = RATE / 200 * 2; // 5 мс

/// Плавно увести конец куска в тишину.
fn fade_out(pcm: &mut [i16]) {
    let n = (pcm.len() / 2).min(FADE / 2);
    let base = pcm.len() / 2 - n;
    for k in 0..n {
        let g = 1.0 - (k + 1) as f32 / n as f32;
        for c in 0..2 {
            let i = (base + k) * 2 + c;
            pcm[i] = (pcm[i] as f32 * g) as i16;
        }
    }
}

/// Плавно поднять начало куска из тишины.
fn fade_in(pcm: &mut [i16]) {
    let n = (pcm.len() / 2).min(FADE / 2);
    for k in 0..n {
        let g = k as f32 / n as f32;
        for c in 0..2 {
            pcm[k * 2 + c] = (pcm[k * 2 + c] as f32 * g) as i16;
        }
    }
}

/// Голос ведущего поверх музыки: очередь PCM и плавное приглушение музыки на время речи.
#[derive(Default)]
struct Voice {
    buf: VecDeque<i16>,
    /// Текущий множитель громкости музыки (1 — как есть).
    duck: f32,
    /// Сколько ещё сэмплов держать музыку приглушённой после конца речи.
    hold: usize,
}

const DUCK_LEVEL: f32 = 0.25; // музыка под голосом ≈ −12 дБ
const VOICE_GAIN: f32 = 0.8; // нейроголос приходит с пиками до 0 дБ
const DUCK_HOLD: usize = RATE / 2 * 2; // 0,5 с после фразы

pub struct Broadcaster {
    voice: Arc<Mutex<Voice>>,
    ring: Arc<Mutex<Ring>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

pub type ChunkFn = Box<dyn Fn(Arc<Vec<u8>>) + Send>;

fn bitrate(kbps: u32) -> Bitrate {
    match kbps {
        0..=128 => Bitrate::Kbps128,
        129..=192 => Bitrate::Kbps192,
        193..=256 => Bitrate::Kbps256,
        _ => Bitrate::Kbps320,
    }
}

impl Broadcaster {
    pub fn start(bitrate_kbps: u32, on_chunk: ChunkFn) -> anyhow::Result<Self> {
        let mut b = Builder::new().ok_or_else(|| anyhow::anyhow!("LAME не инициализировался"))?;
        b.set_num_channels(2).map_err(|e| anyhow::anyhow!("LAME: {e:?}"))?;
        b.set_sample_rate(SAMPLE_RATE).map_err(|e| anyhow::anyhow!("LAME: {e:?}"))?;
        b.set_brate(bitrate(bitrate_kbps)).map_err(|e| anyhow::anyhow!("LAME: {e:?}"))?;
        b.set_quality(Quality::Good).map_err(|e| anyhow::anyhow!("LAME: {e:?}"))?;
        let mut enc = b.build().map_err(|e| anyhow::anyhow!("LAME: {e:?}"))?;

        let ring = Arc::new(Mutex::new(Ring::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let voice = Arc::new(Mutex::new(Voice { duck: 1.0, ..Default::default() }));
        let (r2, s2, v2) = (ring.clone(), stop.clone(), voice.clone());
        let thread = std::thread::Builder::new().name("mp3-pump".into()).spawn(move || {
            let start = std::time::Instant::now();
            let mut frames_sent: u64 = 0;
            let mut pcm: Vec<i16> = Vec::with_capacity(RATE * 2);
            let mut out: Vec<u8> = Vec::new();
            let mut last_report = std::time::Instant::now();
            while !s2.load(Ordering::Relaxed) {
                if last_report.elapsed().as_secs() >= 60 {
                    last_report = std::time::Instant::now();
                    let mut r = r2.lock().unwrap();
                    if r.underruns + r.overflows > 0 {
                        crate::logf!("air: tempo glitches in the last minute: underruns={} overflows={}", r.underruns, r.overflows);
                        r.underruns = 0;
                        r.overflows = 0;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                let mut due = (start.elapsed().as_secs_f64() * RATE as f64) as i64 - frames_sent as i64;
                if due <= 0 {
                    continue;
                }
                if due > RATE as i64 {
                    // после «заморозки» не догоняем больше секунды
                    frames_sent += (due - RATE as i64) as u64;
                    due = RATE as i64;
                }
                take(&r2, &mut pcm, due as usize * 2);
                mix_voice(&v2, &mut pcm);
                out.clear();
                out.reserve(mp3lame_encoder::max_required_buffer_size(pcm.len() / 2));
                if let Ok(n) = enc.encode(InterleavedPcm(&pcm), out.spare_capacity_mut()) {
                    unsafe { out.set_len(n) };
                    if n > 0 {
                        on_chunk(Arc::new(out.clone()));
                    }
                }
                frames_sent += due as u64;
            }
        })?;
        Ok(Self { voice, ring, stop, thread: Some(thread) })
    }

    /// Поставить фразу ведущего в эфир (PCM 16 бит стерео 44,1 кГц). Музыка приглушится заранее:
    /// перед речью идёт 0,3 с тишины, пока громкость музыки плавно опускается.
    pub fn say(&self, speech: &[i16]) {
        let mut v = self.voice.lock().unwrap();
        v.buf.extend(std::iter::repeat_n(0, RATE * 3 / 10 * 2));
        v.buf.extend(speech.iter().copied());
    }

    /// Ведущий сейчас говорит (или фраза ещё в очереди).
    pub fn speaking(&self) -> bool {
        !self.voice.lock().unwrap().buf.is_empty()
    }

    /// Добавить PCM 16 бит стерео 44,1 кГц.
    pub fn write(&self, data: &[i16]) {
        let mut r = self.ring.lock().unwrap();
        r.buf.extend(data.iter().copied());
        if r.buf.len() > MAX_LATENCY {
            // Отстали больше чем на 0,5 с — выкидываем старое, но стык сшиваем короткой перекрёсткой,
            // иначе на разрыве волны будет щелчок.
            let mut drop = r.buf.len() - MAX_LATENCY / 2;
            drop -= drop % 2;
            let head: Vec<i16> = r.buf.iter().take(FADE).copied().collect();
            r.buf.drain(..drop);
            let n = head.len().min(r.buf.len()) / 2;
            for k in 0..n {
                let g = k as f32 / n as f32;
                for c in 0..2 {
                    let i = k * 2 + c;
                    r.buf[i] = (head[i] as f32 * (1.0 - g) + r.buf[i] as f32 * g) as i16;
                }
            }
            r.overflows += 1;
        }
    }
}

fn take(ring: &Mutex<Ring>, dst: &mut Vec<i16>, samples: usize) {
    dst.clear();
    let mut r = ring.lock().unwrap();
    if !r.primed {
        if r.buf.len() < PREBUFFER {
            dst.resize(samples, 0);
            return;
        }
        r.primed = true;
        let n = samples.min(r.buf.len());
        dst.extend(r.buf.drain(..n));
        fade_in(dst); // звук возвращается после паузы — без щелчка
        dst.resize(samples, 0);
        return;
    }
    let n = samples.min(r.buf.len());
    dst.extend(r.buf.drain(..n));
    if n < samples {
        fade_out(dst); // захват не успел — уходим в тишину плавно
        dst.resize(samples, 0);
        r.primed = false; // опустошились — снова копим подушку
        r.underruns += 1;
    }
}

impl Drop for Broadcaster {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Подмешать голос ведущего в кусок эфира. Музыка плавно уходит на DUCK_LEVEL за ~0,2 с
/// и так же плавно возвращается через полсекунды после конца фразы.
fn mix_voice(voice: &Mutex<Voice>, pcm: &mut [i16]) {
    let mut v = voice.lock().unwrap();
    if v.buf.is_empty() && v.hold == 0 && v.duck >= 1.0 {
        return;
    }
    let attack = (1.0 - DUCK_LEVEL) / (RATE as f32 * 0.2);
    let release = (1.0 - DUCK_LEVEL) / (RATE as f32 * 0.6);
    for frame in pcm.chunks_exact_mut(2) {
        let (l, r) = match (v.buf.pop_front(), v.buf.pop_front()) {
            (Some(l), Some(r)) => {
                v.hold = DUCK_HOLD / 2;
                (l as f32, r as f32)
            }
            _ => {
                v.hold = v.hold.saturating_sub(1);
                (0.0, 0.0)
            }
        };
        let target = if v.hold > 0 { DUCK_LEVEL } else { 1.0 };
        v.duck = if v.duck > target { (v.duck - attack).max(target) } else { (v.duck + release).min(target) };
        let mixed_l = frame[0] as f32 * v.duck + l * VOICE_GAIN;
        let mixed_r = frame[1] as f32 * v.duck + r * VOICE_GAIN;
        frame[0] = mixed_l.clamp(-32768.0, 32767.0) as i16;
        frame[1] = mixed_r.clamp(-32768.0, 32767.0) as i16;
    }
}

/// Моно PCM голоса (24 кГц) → стерео 44,1 кГц с линейной интерполяцией.
pub fn upsample_mono(src: &[i16], src_rate: u32) -> Vec<i16> {
    let ratio = RATE as f64 / src_rate as f64;
    let n = (src.len() as f64 * ratio) as usize;
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let pos = i as f64 / ratio;
        let i0 = pos as usize;
        let frac = (pos - i0 as f64) as f32;
        let a = src.get(i0).copied().unwrap_or(0) as f32;
        let b = src.get(i0 + 1).copied().unwrap_or(a as i16) as f32;
        let s = (a + (b - a) * frac) as i16;
        out.push(s);
        out.push(s);
    }
    out
}

#[cfg(test)]
mod seams {
    use super::*;

    /// Самый большой скачок между соседними сэмплами одного канала.
    fn max_step(pcm: &[i16]) -> i32 {
        pcm.windows(3).step_by(1).map(|w| (w[2] as i32 - w[0] as i32).abs()).max().unwrap_or(0)
    }

    #[test]
    fn underrun_and_resume_have_no_hard_edges() {
        let ring = Mutex::new(Ring::default());
        let loud = vec![12000i16; PREBUFFER + 400];
        ring.lock().unwrap().buf.extend(loud.iter().copied());
        let mut a = Vec::new();
        take(&ring, &mut a, PREBUFFER); // старт после подушки — с плавным входом
        let mut b = Vec::new();
        take(&ring, &mut b, 2000); // данных меньше, чем нужно — плавный уход в тишину
        assert_eq!(ring.lock().unwrap().underruns, 1);
        let mut all = a.clone();
        all.extend(&b);
        assert!(max_step(&all) < 1500, "скачок {}", max_step(&all));
    }

    #[test]
    fn overflow_drop_is_crossfaded() {
        let ring = Arc::new(Mutex::new(Ring::default()));
        let b = Broadcaster { voice: Arc::new(Mutex::new(Voice { duck: 1.0, ..Default::default() })), ring: ring.clone(), stop: Arc::new(AtomicBool::new(true)), thread: None };
        // старое — синус, новое — его противофаза: без сшивки на стыке будет резкий скачок
        let n = MAX_LATENCY + 2000;
        let wave: Vec<i16> = (0..n / 2).flat_map(|i| {
            let v = ((i as f32 * 0.05).sin() * 12000.0 * if i < n / 4 { 1.0 } else { -1.0 }) as i16;
            [v, v]
        }).collect();
        b.write(&wave);
        let r = ring.lock().unwrap();
        assert_eq!(r.overflows, 1);
        let head: Vec<i16> = r.buf.iter().take(FADE * 2).copied().collect();
        assert!(max_step(&head) < 2500, "скачок {}", max_step(&head));
    }
}
