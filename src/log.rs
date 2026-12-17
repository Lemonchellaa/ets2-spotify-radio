//! Журнал: logs\radio.log рядом с exe (или в %APPDATA%, если папка только для чтения) + последние строки в памяти.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static RECENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

fn path() -> Option<&'static PathBuf> {
    PATH.get_or_init(|| {
        let mut dirs = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(d) = exe.parent() {
                dirs.push(d.join("logs"));
            }
        }
        dirs.push(crate::config::config_dir().join("logs"));
        for d in dirs {
            if std::fs::create_dir_all(&d).is_ok() {
                let p = d.join("radio.log");
                if OpenOptions::new().create(true).append(true).open(&p).is_ok() {
                    return Some(p);
                }
            }
        }
        None
    })
    .as_ref()
}

pub fn write(msg: impl AsRef<str>) {
    let line = format!("{}  {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"), msg.as_ref());
    let mut recent = RECENT.lock().unwrap();
    recent.push_back(line.clone());
    while recent.len() > 60 {
        recent.pop_front();
    }
    if let Some(p) = path() {
        if std::fs::metadata(p).map(|m| m.len() > 2_000_000).unwrap_or(false) {
            let _ = std::fs::rename(p, p.with_extension("log.old"));
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{line}");
        }
    }
}

pub fn tail() -> Vec<String> {
    RECENT.lock().unwrap().iter().cloned().collect()
}

#[macro_export]
macro_rules! logf {
    ($($arg:tt)*) => { $crate::log::write(format!($($arg)*)) };
}
