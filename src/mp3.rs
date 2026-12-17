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
}

pub struct Broadcaster {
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
        let (r2, s2) = (ring.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("mp3-pump".into()).spawn(move || {
            let start = std::time::Instant::now();
            let mut frames_sent: u64 = 0;
            let mut pcm: Vec<i16> = Vec::with_capacity(RATE * 2);
            let mut out: Vec<u8> = Vec::new();
            while !s2.load(Ordering::Relaxed) {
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
        Ok(Self { ring, stop, thread: Some(thread) })
    }

    /// Добавить PCM 16 бит стерео 44,1 кГц.
    pub fn write(&self, data: &[i16]) {
        let mut r = self.ring.lock().unwrap();
        r.buf.extend(data.iter().copied());
        if r.buf.len() > MAX_LATENCY {
            let mut drop = r.buf.len() - MAX_LATENCY / 2;
            drop -= drop % 2;
            r.buf.drain(..drop);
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
    }
    let n = samples.min(r.buf.len());
    dst.extend(r.buf.drain(..n));
    if n < samples {
        dst.resize(samples, 0);
        r.primed = false; // опустошились — снова копим подушку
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
