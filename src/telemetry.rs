//! Плагин телеметрии игры: вшит в exe, ставится в bin\win_x64\plugins, а положение грузовика
//! читается из общей памяти, которую он заполняет (раскладка — plugin/src/lib.rs, `Shared`).

use std::path::{Path, PathBuf};

use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS};

/// DLL плагина, собранная build.rs.
pub static PLUGIN_DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ets2radio_telemetry.dll"));
pub const PLUGIN_FILE: &str = "ets2radio_telemetry.dll";

const MAGIC: u32 = 0x5254_5345;

#[repr(C)]
#[derive(Clone, Copy)]
struct Shared {
    magic: u32,
    layout: u32,
    seq: u32,
    paused: u32,
    x: f64,
    y: f64,
    z: f64,
    heading: f32,
    game_time: u32,
    updated_ms: u64,
    game_id: [u8; 8],
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Position {
    pub x: f64,
    pub z: f64,
    pub paused: bool,
    /// Сколько миллисекунд назад игра обновляла положение.
    pub age_ms: u64,
    pub game: String,
    /// Игровое время, минуты от начала игры.
    pub game_time: u32,
}

/// Почему телеметрия недоступна (для диагностики).
pub fn diag() -> String {
    unsafe {
        let map = match OpenFileMappingW(FILE_MAP_READ.0, false, w!("Local\\ETS2SpotifyRadio.Telemetry")) {
            Ok(m) => m,
            Err(e) => return format!("общей памяти нет: {e}"),
        };
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, std::mem::size_of::<Shared>());
        if view.Value.is_null() {
            let _ = CloseHandle(map);
            return "общая память не открылась".into();
        }
        let s = std::ptr::read_volatile(view.Value as *const Shared);
        let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
        let _ = CloseHandle(map);
        let now = windows::Win32::System::SystemInformation::GetTickCount64();
        format!("magic={:#x} paused={} x={:.0} z={:.0} обновлено {} мс назад", s.magic, s.paused, s.x, s.z, now.saturating_sub(s.updated_ms))
    }
}

/// Прочитать положение грузовика. None — игра без плагина или не запущена.
pub fn read() -> Option<Position> {
    unsafe {
        let map: HANDLE = OpenFileMappingW(FILE_MAP_READ.0, false, w!("Local\\ETS2SpotifyRadio.Telemetry")).ok()?;
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, std::mem::size_of::<Shared>());
        let result = if view.Value.is_null() {
            None
        } else {
            let p = view.Value as *const Shared;
            let mut snap = None;
            // seqlock: читаем, пока запись не закончена и не совпадёт номер до и после.
            for _ in 0..50 {
                let s1 = std::ptr::read_volatile(&(*p).seq);
                if s1 % 2 == 1 {
                    std::thread::yield_now();
                    continue;
                }
                std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                let v = std::ptr::read_volatile(p);
                std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
                if std::ptr::read_volatile(&(*p).seq) == s1 {
                    snap = Some(v);
                    break;
                }
            }
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
            snap
        };
        let _ = CloseHandle(map);
        let s = result?;
        if s.magic != MAGIC || s.updated_ms == 0 {
            return None;
        }
        let now = windows::Win32::System::SystemInformation::GetTickCount64();
        let game = String::from_utf8_lossy(&s.game_id).trim_end_matches('\0').to_string();
        Some(Position { x: s.x, z: s.z, paused: s.paused != 0, age_ms: now.saturating_sub(s.updated_ms), game, game_time: s.game_time })
    }
}

/// Папки plugins установленных игр (ETS2 и ATS) в библиотеках Steam.
pub fn plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for lib in crate::game::steam_libraries() {
        for folder in ["Euro Truck Simulator 2", "American Truck Simulator"] {
            let bin = lib.join("steamapps").join("common").join(folder).join("bin").join("win_x64");
            if bin.is_dir() {
                dirs.push(bin.join("plugins"));
            }
        }
    }
    dirs
}

#[derive(Debug, PartialEq)]
pub enum Install {
    UpToDate,
    Installed,
    /// Файл занят игрой — обновится после её закрытия.
    Busy,
}

/// Положить плагин в папку plugins, если его там нет или он устарел.
pub fn install(dir: &Path) -> std::io::Result<Install> {
    let path = dir.join(PLUGIN_FILE);
    if std::fs::read(&path).map(|b| b == PLUGIN_DLL).unwrap_or(false) {
        return Ok(Install::UpToDate);
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{PLUGIN_FILE}.new"));
    std::fs::write(&tmp, PLUGIN_DLL)?;
    match std::fs::rename(&tmp, &path) {
        Ok(()) => Ok(Install::Installed),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            Ok(Install::Busy)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{c_char, c_void};
    use std::sync::Mutex;

    type ChannelCb = extern "system" fn(*const c_char, u32, *const Value, *mut c_void);
    type EventCb = extern "system" fn(u32, *const c_void, *mut c_void);

    #[repr(C)]
    struct Value {
        kind: u32,
        _pad: u32,
        data: [u64; 5],
    }

    #[repr(C)]
    struct Params {
        game_name: *const c_char,
        game_id: *const c_char,
        game_version: u32,
        _pad: u32,
        log: extern "system" fn(i32, *const c_char),
        reg_event: extern "system" fn(u32, EventCb, *mut c_void) -> i32,
        unreg_event: extern "system" fn(u32) -> i32,
        reg_channel: extern "system" fn(*const c_char, u32, u32, u32, ChannelCb, *mut c_void) -> i32,
        unreg_channel: extern "system" fn(*const c_char, u32, u32) -> i32,
    }

    static CHANNELS: Mutex<Vec<(String, u32, usize)>> = Mutex::new(Vec::new());
    static EVENTS: Mutex<Vec<(u32, usize)>> = Mutex::new(Vec::new());

    extern "system" fn log(_t: i32, _m: *const c_char) {}
    extern "system" fn reg_event(e: u32, cb: EventCb, _c: *mut c_void) -> i32 {
        EVENTS.lock().unwrap().push((e, cb as usize));
        0
    }
    extern "system" fn unreg_event(_e: u32) -> i32 {
        0
    }
    extern "system" fn reg_channel(n: *const c_char, idx: u32, ty: u32, _f: u32, cb: ChannelCb, _c: *mut c_void) -> i32 {
        let name = unsafe { std::ffi::CStr::from_ptr(n) }.to_string_lossy().to_string();
        assert_eq!(idx, u32::MAX);
        CHANNELS.lock().unwrap().push((name, ty, cb as usize));
        0
    }
    extern "system" fn unreg_channel(_n: *const c_char, _i: u32, _t: u32) -> i32 {
        0
    }

    /// Плагин, загруженный как игрой, отдаёт программе положение грузовика.
    #[test]
    fn plugin_reports_position() {
        use windows::core::PCWSTR;
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let path = std::env::temp_dir().join(format!("ets2radio_telemetry_test_{}.dll", std::process::id()));
        std::fs::write(&path, PLUGIN_DLL).unwrap();
        let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
        unsafe {
            let lib = LoadLibraryW(PCWSTR(wide.as_ptr())).unwrap();
            let init: extern "system" fn(u32, *const Params) -> i32 =
                std::mem::transmute(GetProcAddress(lib, windows::core::s!("scs_telemetry_init")).unwrap());
            let shutdown: extern "system" fn() =
                std::mem::transmute(GetProcAddress(lib, windows::core::s!("scs_telemetry_shutdown")).unwrap());
            let p = Params {
                game_name: c"Euro Truck Simulator 2".as_ptr(),
                game_id: c"eut2".as_ptr(),
                game_version: 0x0001_0012,
                _pad: 0,
                log,
                reg_event,
                unreg_event,
                reg_channel,
                unreg_channel,
            };
            assert_eq!(init(0x0001_0001, &p), 0);
            let ch = CHANNELS.lock().unwrap().clone();
            let place = ch.iter().find(|c| c.0 == "truck.world.placement").expect("нет подписки на положение");
            assert_eq!(place.1, 11);
            let time = ch.iter().find(|c| c.0 == "game.time").expect("нет подписки на время");
            let started = EVENTS.lock().unwrap().iter().find(|e| e.0 == 4).unwrap().1;

            let ev: EventCb = std::mem::transmute(started);
            ev(4, std::ptr::null(), std::ptr::null_mut());
            let tcb: ChannelCb = std::mem::transmute(time.2);
            tcb(c"game.time".as_ptr(), u32::MAX, &Value { kind: 3, _pad: 0, data: [600, 0, 0, 0, 0] }, std::ptr::null_mut());
            let pcb: ChannelCb = std::mem::transmute(place.2);
            let v = Value {
                kind: 11,
                _pad: 0,
                data: [8897.5f64.to_bits(), 30.0f64.to_bits(), (-11127.25f64).to_bits(), 0.25f32.to_bits() as u64, 0],
            };
            pcb(c"truck.world.placement".as_ptr(), u32::MAX, &v, std::ptr::null_mut());

            let pos = read().expect("программа не видит телеметрию");
            assert_eq!((pos.x, pos.z), (8897.5, -11127.25));
            assert!(!pos.paused);
            assert_eq!(pos.game, "eut2");
            assert_eq!(pos.game_time, 600);
            assert_eq!(crate::cities::city_at(pos.x, pos.z).map(|c| c.token.as_str()), Some("berlin"));

            shutdown();
            assert!(read().is_none(), "после выключения игры данных быть не должно");
        }
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod live {
    /// Прочитать телеметрию запущенной игры (диагностика).
    #[test]
    #[ignore = "нужна запущенная игра"]
    fn read_running_game() {
        println!("{:?} / {}", super::read(), super::diag());
    }
}
