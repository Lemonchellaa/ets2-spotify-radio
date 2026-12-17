//! Всё, что связано с игрой: процессы ETS2/ATS, список радио live_streams.sii и связка с Cabin Radio.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

use crate::config::StationConfig;
use crate::platform::{self, ProcInfo};
use crate::server::percent_encode;

const GAMES: [(&str, &str); 2] = [("Euro Truck Simulator 2", "eurotrucks2"), ("American Truck Simulator", "amtrucks")];

pub fn running_games(procs: &[ProcInfo]) -> Vec<ProcInfo> {
    procs
        .iter()
        .filter(|p| GAMES.iter().any(|(_, exe)| p.name.eq_ignore_ascii_case(exe)))
        .cloned()
        .collect()
}

pub fn any_game_running() -> bool {
    !running_games(&platform::processes()).is_empty()
}

// ───────────────────────── live_streams.sii ─────────────────────────
//
// Наши станции — записи с адресом http://127.0.0.1:PORT/station/...; они всегда стоят в начале списка
// и помечены как избранные. Остальные станции не трогаются. Игра читает файл при запуске и перезаписывает
// при выходе, поэтому править можно только пока она закрыта.

fn documents_dir() -> PathBuf {
    // Папка «Документы» может быть перенесена — берём её из реестра оболочки.
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    if let Ok(k) = hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders") {
        if let Ok(p) = k.get_value::<String, _>("Personal") {
            return PathBuf::from(p);
        }
    }
    PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Documents")
}

pub fn live_stream_files() -> Vec<PathBuf> {
    let docs = documents_dir();
    GAMES.iter().map(|(folder, _)| docs.join(folder).join("live_streams.sii")).filter(|p| p.exists()).collect()
}

pub fn station_entry(port: u16, s: &StationConfig, bitrate: u32) -> String {
    let clean = |v: &str| v.replace('|', "/").replace('"', "'").replace('\\', "/").trim().to_string();
    let url = format!("http://127.0.0.1:{port}/station/{}", percent_encode(&s.key));
    format!("{url}|Spotify · {}|Spotify|Spotify|{bitrate}|1", clean(&s.name))
}

fn rx(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).unwrap())
}

/// Записать наши станции в файл. Возвращает true, если файл изменился.
pub fn sync_live_streams(path: &Path, ours: &[String]) -> anyhow::Result<bool> {
    static ENTRY: OnceLock<Regex> = OnceLock::new();
    static OURS: OnceLock<Regex> = OnceLock::new();
    let entry_rx = rx(&ENTRY, r#"^\s*stream_data\[\d*\]\s*:\s*"(.*)"\s*$"#);
    let ours_rx = rx(&OURS, r"(?i)^https?://127\.0\.0\.1:\d+/station/");

    let raw = std::fs::read(path)?;
    let text = String::from_utf8_lossy(raw.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&raw)).into_owned();
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();

    let Some(def_start) = lines.iter().position(|l| l.trim_start().starts_with("live_stream_def")) else {
        anyhow::bail!("В live_streams.sii не найден блок live_stream_def");
    };
    let Some(def_end) = lines.iter().skip(def_start).position(|l| l.trim() == "}").map(|i| i + def_start) else {
        anyhow::bail!("В live_streams.sii не найден конец блока live_stream_def");
    };

    let others: Vec<String> = lines[def_start + 1..def_end]
        .iter()
        .filter_map(|l| entry_rx.captures(l).map(|c| c[1].to_string()))
        .filter(|v| !ours_rx.is_match(v))
        .collect();
    let all: Vec<&String> = ours.iter().chain(others.iter()).collect();

    let mut out: Vec<String> = lines[..=def_start].iter().map(|s| s.to_string()).collect();
    out.push(format!(" stream_data: {}", all.len()));
    for (i, e) in all.iter().enumerate() {
        out.push(format!(" stream_data[{i}]: \"{e}\""));
    }
    out.extend(lines[def_end..].iter().map(|s| s.to_string()));
    let new_text = out.join(nl);
    if new_text == text {
        return Ok(false);
    }

    let backup = PathBuf::from(format!("{}.ets2radio.bak", path.display()));
    if !backup.exists() {
        std::fs::copy(path, &backup)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    std::fs::write(&tmp, new_text.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

// ───────────────────────── Cabin Radio ─────────────────────────
//
// Cabin Radio (3D-акустика кабины, github.com/uawannacry/ets2-spatial-radio и производные) обрабатывает звук
// радио игры, а значит — и нашу станцию Spotify. Мы ничего не внедряем, только читаем его файлы:
// плагин в bin\win_x64\plugins, settings.ini и live-dsp.log.

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct CabinState {
    pub plugin_installed: bool,
    pub dsp_active: bool,
    /// "interior" / "exterior"
    pub camera: Option<String>,
    pub music_integration_on: bool,
    pub plugin_dir: Option<String>,
    pub launcher_path: Option<String>,
    /// как определили, что DSP работает (для /status)
    pub dsp_how: Option<String>,
}

pub fn steam_libraries() -> Vec<PathBuf> {
    static VDF: OnceLock<Regex> = OnceLock::new();
    let mut out: Vec<PathBuf> = Vec::new();
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    if let Ok(k) = hkcu.open_subkey(r"Software\Valve\Steam") {
        if let Ok(steam) = k.get_value::<String, _>("SteamPath") {
            let steam = PathBuf::from(steam.replace('/', "\\"));
            out.push(steam.clone());
            if let Ok(t) = std::fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf")) {
                for c in rx(&VDF, r#""path"\s+"([^"]+)""#).captures_iter(&t) {
                    out.push(PathBuf::from(c[1].replace("\\\\", "\\")));
                }
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.to_string_lossy().to_lowercase()));
    out
}

fn storage_from_registry() -> Option<PathBuf> {
    static PATH: OnceLock<Regex> = OnceLock::new();
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let k = hkcu.open_subkey(r"Software\ETS2CabinRadioStorage").ok()?;
    for (name, value) in k.enum_values().flatten() {
        let _ = name;
        let s = match value.vtype {
            winreg::enums::REG_SZ | winreg::enums::REG_EXPAND_SZ => value.to_string(),
            _ => {
                let w: Vec<u16> = value.bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&w)
            }
        };
        // В значении бывает служебный префикс — ищем в строке путь к папке.
        if let Some(m) = rx(&PATH, r"[A-Za-z]:\\[^\x00]+").find(&s) {
            let p = PathBuf::from(m.as_str().trim());
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    None
}

/// Включена ли в Cabin Radio своя интеграция с музыкой (пока она играет, Cabin Radio приглушает радио игры).
/// settings.ini: строки «Ключ|тип|hex», тип 4 — int32 LE, тип 1 — строка.
fn music_integration_enabled(ini: &Path) -> bool {
    static KEY: OnceLock<Regex> = OnceLock::new();
    let Ok(text) = std::fs::read_to_string(ini) else { return false };
    for line in text.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() != 3 || !rx(&KEY, "(?i)spotify|yandex|ymn|music").is_match(parts[0]) {
            continue;
        }
        let Some(bytes) = from_hex(parts[2].trim()) else { continue };
        if parts[1] == "4" && bytes.len() >= 4 && i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) != 0 {
            return true;
        }
        if parts[1] == "1" {
            let s = String::from_utf8_lossy(&bytes).trim_end_matches('\0').trim().to_lowercase();
            if matches!(s.as_str(), "1" | "true" | "on") {
                return true;
            }
        }
    }
    false
}

fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

fn last_camera(log: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(log).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(16384))).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let tail = String::from_utf8_lossy(&buf);
    let ins = tail.rfind("Interior camera");
    let ext = tail.rfind("Exterior camera");
    match (ins, ext) {
        (None, None) => None,
        (i, e) => Some(if e > i { "exterior" } else { "interior" }.into()),
    }
}

pub fn find_cabin_launcher(configured: &str) -> Option<PathBuf> {
    if !configured.is_empty() && Path::new(configured).is_file() {
        return Some(configured.into());
    }
    let mut roots = platform::fixed_drive_roots();
    let profile = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default());
    roots.push(profile.join("Downloads"));
    roots.push(profile.join("Desktop"));
    if let Ok(pf) = std::env::var("ProgramFiles") {
        roots.push(pf.into());
    }
    for root in roots {
        let direct = root.join("Cabin Radio.exe");
        if direct.is_file() {
            return Some(direct);
        }
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        let mut dirs: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .filter(|e| e.file_name().to_string_lossy().to_lowercase().starts_with("cabin radio"))
            .map(|e| e.path())
            .collect();
        dirs.sort();
        dirs.reverse();
        for d in dirs {
            let exe = d.join("Cabin Radio.exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

pub fn detect_cabin(configured_launcher: &str) -> CabinState {
    let procs = platform::processes();
    let games = running_games(&procs);
    let mut plugin_dir: Option<PathBuf> = None;
    let mut dll = false;
    for lib in steam_libraries() {
        for (folder, exe) in GAMES {
            let dir = lib.join("steamapps").join("common").join(folder).join("bin").join("win_x64").join("plugins");
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            let found = rd.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().to_lowercase();
                n.contains("cabindsp") && n.ends_with(".dll")
            });
            if !found {
                continue;
            }
            // Приоритет — игре, которая сейчас запущена.
            if plugin_dir.is_none() || games.iter().any(|g| g.name.eq_ignore_ascii_case(exe)) {
                plugin_dir = Some(dir);
                dll = true;
            }
        }
    }

    // Хранилище настроек может быть вынесено в свою папку (HKCU\Software\ETS2CabinRadioStorage).
    let mut data_dir = plugin_dir.clone();
    if let Some(d) = &data_dir {
        if !d.join("settings.ini").exists() {
            data_dir = storage_from_registry().or(data_dir);
        }
    }

    let mut how = None;
    let mut active = false;
    if let (Some(game), true) = (games.first(), dll) {
        if let Some(m) = platform::has_module(game.pid, "CabinDSP") {
            active = true;
            how = Some(format!("module {m}"));
        }
        if !active {
            if let Some(d) = &data_dir {
                let log = d.join("live-dsp.log");
                let written = std::fs::metadata(&log).and_then(|m| m.modified()).ok();
                let started = platform::process_start_time(game.pid);
                if let (Some(w), Some(s)) = (written, started) {
                    if w >= s {
                        active = true;
                        how = Some("live-dsp.log updated after game start".into());
                    }
                }
            }
        }
    }

    CabinState {
        plugin_installed: dll,
        dsp_active: active,
        camera: if active { data_dir.as_ref().and_then(|d| last_camera(&d.join("live-dsp.log"))) } else { None },
        music_integration_on: data_dir.as_ref().map(|d| music_integration_enabled(&d.join("settings.ini"))).unwrap_or(false),
        plugin_dir: plugin_dir.map(|p| p.display().to_string()),
        launcher_path: find_cabin_launcher(configured_launcher).map(|p| p.display().to_string()),
        dsp_how: how,
    }
}
