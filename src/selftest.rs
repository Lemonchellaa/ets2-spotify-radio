//! Самопроверка захвата: «--selftest» запускает копию программы с тоном и проверяет, что захват процесса
//! получает звук и продолжает получать его, когда сессия процесса приглушена в микшере.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::audio::{self, LoopbackCapture};

pub fn run() -> String {
    crate::platform::com_init();
    let mut log = String::new();
    let Ok(exe) = std::env::current_exe() else { return "no exe".into() };
    let Ok(mut child) = std::process::Command::new(exe).args(["--tone", "12"]).spawn() else { return "spawn failed".into() };
    let pid = child.id();
    std::thread::sleep(Duration::from_millis(1500));

    let measure = |label: &str, gain: f32, log: &mut String| -> f64 {
        let sum = Arc::new(AtomicU64::new(0));
        let n = Arc::new(AtomicU64::new(0));
        let (s2, n2) = (sum.clone(), n.clone());
        let err = Arc::new(std::sync::Mutex::new(String::new()));
        let e2 = err.clone();
        let cap = LoopbackCapture::start(
            pid,
            gain,
            Box::new(move |d| {
                let mut acc = 0u64;
                for s in d {
                    acc += (*s as i64 * *s as i64) as u64;
                }
                s2.fetch_add(acc, Ordering::Relaxed);
                n2.fetch_add(d.len() as u64, Ordering::Relaxed);
            }),
            Box::new(move |e| *e2.lock().unwrap() = e),
        );
        std::thread::sleep(Duration::from_secs(2));
        drop(cap);
        let (s, c) = (sum.load(Ordering::Relaxed), n.load(Ordering::Relaxed));
        let rms = if c > 0 { (s as f64 / c as f64).sqrt() } else { 0.0 };
        log.push_str(&format!("{label}: samples={c} rms={rms:.0} err={}\n", err.lock().unwrap()));
        rms
    };

    measure("unmuted", 1.0, &mut log);
    let m = audio::set_quiet(&[pid], true);
    let vol = audio::get_volume(&[pid]);
    log.push_str(&format!("quiet sessions: {m}, volume={vol}\n"));
    std::thread::sleep(Duration::from_millis(300));
    measure("quiet raw", 1.0, &mut log);
    measure("quiet compensated", audio::compensation(vol), &mut log);
    audio::set_quiet(&[pid], false);
    log.push_str(&format!("restored volume={}\n", audio::get_volume(&[pid])));
    let _ = child.kill();
    log
}
