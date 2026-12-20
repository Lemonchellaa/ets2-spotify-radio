//! Плагин телеметрии SCS (Euro Truck Simulator 2 / American Truck Simulator) для ETS2 Spotify Radio.
//!
//! Игра загружает его из bin\win_x64\plugins и сообщает положение грузовика. Плагин кладёт его в общую
//! память `Local\ETS2SpotifyRadio.Telemetry`, откуда программа узнаёт, в каком городе ты едешь.
//! Больше плагин ничего не делает: только читает телеметрию, в игру ничего не пишет.
//!
//! ABI — по заголовкам SCS SDK 1.14 (telemetry 1.01): все функции `__stdcall` (на x64 это обычный C ABI).

#![allow(non_camel_case_types)]

use core::ffi::{c_char, c_void};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

type scs_result_t = i32;
type scs_context_t = *mut c_void;
type scs_log_t = extern "system" fn(i32, *const c_char);
type channel_cb = extern "system" fn(*const c_char, u32, *const ScsValue, scs_context_t);
type event_cb = extern "system" fn(u32, *const c_void, scs_context_t);
type register_event_t = extern "system" fn(u32, event_cb, scs_context_t) -> scs_result_t;
type unregister_event_t = extern "system" fn(u32) -> scs_result_t;
type register_channel_t = extern "system" fn(*const c_char, u32, u32, u32, channel_cb, scs_context_t) -> scs_result_t;
type unregister_channel_t = extern "system" fn(*const c_char, u32, u32) -> scs_result_t;

const SCS_RESULT_OK: scs_result_t = 0;
const SCS_RESULT_UNSUPPORTED: scs_result_t = -1;
const SCS_RESULT_GENERIC_ERROR: scs_result_t = -7;
const TELEMETRY_1_00: u32 = 1 << 16;
const TELEMETRY_1_01: u32 = (1 << 16) | 1;
const SCS_U32_NIL: u32 = u32::MAX;
const TYPE_U32: u32 = 3;
const TYPE_DPLACEMENT: u32 = 11;
const EVENT_PAUSED: u32 = 3;
const EVENT_STARTED: u32 = 4;
const LOG_MESSAGE: i32 = 0;

#[repr(C)]
struct SdkInitParams {
    game_name: *const c_char,
    game_id: *const c_char,
    game_version: u32,
    _padding: u32,
    log: scs_log_t,
}

#[repr(C)]
pub struct TelemetryInitParams {
    common: SdkInitParams,
    register_for_event: register_event_t,
    unregister_from_event: unregister_event_t,
    register_for_channel: register_channel_t,
    unregister_from_channel: unregister_channel_t,
}

/// `scs_value_t`: тип, выравнивание и объединение на 40 байт.
#[repr(C)]
struct ScsValue {
    kind: u32,
    _padding: u32,
    data: [u64; 5],
}

/// Раскладка общей памяти. Её же читает программа (src/telemetry.rs) — менять только вместе.
#[repr(C)]
pub struct Shared {
    /// 0x52545345 — «ESTR»: признак, что память заполнена плагином.
    pub magic: u32,
    pub layout: u32,
    /// Нечётное — идёт запись (seqlock).
    pub seq: u32,
    pub paused: u32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub heading: f32,
    pub game_time: u32,
    /// GetTickCount64 последнего обновления положения.
    pub updated_ms: u64,
    /// "eut2" или "ats".
    pub game_id: [u8; 8],
}

const MAGIC: u32 = 0x5254_5345;
const MAP_NAME: &[u16] = &[
    b'L' as u16, b'o' as u16, b'c' as u16, b'a' as u16, b'l' as u16, b'\\' as u16, b'E' as u16, b'T' as u16, b'S' as u16,
    b'2' as u16, b'S' as u16, b'p' as u16, b'o' as u16, b't' as u16, b'i' as u16, b'f' as u16, b'y' as u16, b'R' as u16,
    b'a' as u16, b'd' as u16, b'i' as u16, b'o' as u16, b'.' as u16, b'T' as u16, b'e' as u16, b'l' as u16, b'e' as u16,
    b'm' as u16, b'e' as u16, b't' as u16, b'r' as u16, b'y' as u16, 0,
];

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingW(file: isize, attrs: *const c_void, protect: u32, size_hi: u32, size_lo: u32, name: *const u16) -> isize;
    fn MapViewOfFile(map: isize, access: u32, off_hi: u32, off_lo: u32, bytes: usize) -> *mut c_void;
    fn UnmapViewOfFile(addr: *const c_void) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn GetTickCount64() -> u64;
}
const INVALID_HANDLE_VALUE: isize = -1;
const PAGE_READWRITE: u32 = 0x04;
const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;

static VIEW: AtomicPtr<Shared> = AtomicPtr::new(null_mut());
static MAPPING: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GAME_TIME: AtomicU32 = AtomicU32::new(0);

fn shared() -> Option<&'static mut Shared> {
    let p = VIEW.load(Ordering::Acquire);
    // Пишет в память только поток игры, вызывающий колбэки, — один писатель.
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

/// Записать поля под seqlock, чтобы программа не прочитала половину обновления.
fn write(f: impl FnOnce(&mut Shared)) {
    if let Some(s) = shared() {
        let seq = unsafe { core::ptr::read_volatile(&s.seq) };
        unsafe { core::ptr::write_volatile(&mut s.seq, seq.wrapping_add(1) | 1) };
        core::sync::atomic::fence(Ordering::SeqCst);
        f(s);
        core::sync::atomic::fence(Ordering::SeqCst);
        unsafe { core::ptr::write_volatile(&mut s.seq, (seq | 1).wrapping_add(1)) };
    }
}

extern "system" fn on_placement(_name: *const c_char, _index: u32, value: *const ScsValue, _ctx: scs_context_t) {
    let Some(v) = (unsafe { value.as_ref() }) else { return };
    if v.kind != TYPE_DPLACEMENT {
        return;
    }
    let x = f64::from_bits(v.data[0]);
    let y = f64::from_bits(v.data[1]);
    let z = f64::from_bits(v.data[2]);
    let heading = f32::from_bits(v.data[3] as u32);
    let now = unsafe { GetTickCount64() };
    let gt = GAME_TIME.load(Ordering::Relaxed);
    write(|s| {
        s.x = x;
        s.y = y;
        s.z = z;
        s.heading = heading;
        s.game_time = gt;
        s.updated_ms = now;
    });
}

extern "system" fn on_game_time(_name: *const c_char, _index: u32, value: *const ScsValue, _ctx: scs_context_t) {
    if let Some(v) = unsafe { value.as_ref() } {
        if v.kind == TYPE_U32 {
            GAME_TIME.store(v.data[0] as u32, Ordering::Relaxed);
        }
    }
}

extern "system" fn on_pause(event: u32, _info: *const c_void, _ctx: scs_context_t) {
    let paused = (event == EVENT_PAUSED) as u32;
    write(|s| s.paused = paused);
}

/// # Safety
/// Вызывается игрой по контракту SCS SDK.
#[no_mangle]
pub unsafe extern "system" fn scs_telemetry_init(version: u32, params: *const TelemetryInitParams) -> scs_result_t {
    if version != TELEMETRY_1_01 && version != TELEMETRY_1_00 {
        return SCS_RESULT_UNSUPPORTED;
    }
    let Some(p) = params.as_ref() else { return SCS_RESULT_GENERIC_ERROR };

    let size = core::mem::size_of::<Shared>() as u32;
    let map = CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, 0, size, MAP_NAME.as_ptr());
    if map == 0 {
        return SCS_RESULT_GENERIC_ERROR;
    }
    let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size as usize) as *mut Shared;
    if view.is_null() {
        CloseHandle(map);
        return SCS_RESULT_GENERIC_ERROR;
    }
    core::ptr::write_bytes(view as *mut u8, 0, size as usize);
    let s = &mut *view;
    s.layout = 1;
    s.paused = 1;
    if !p.common.game_id.is_null() {
        for (i, b) in core::ffi::CStr::from_ptr(p.common.game_id).to_bytes().iter().take(7).enumerate() {
            s.game_id[i] = *b;
        }
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    s.magic = MAGIC;
    MAPPING.store(map as *mut c_void, Ordering::Release);
    VIEW.store(view, Ordering::Release);

    let ctx = null_mut();
    (p.register_for_channel)(c"truck.world.placement".as_ptr(), SCS_U32_NIL, TYPE_DPLACEMENT, 0, on_placement, ctx);
    (p.register_for_channel)(c"game.time".as_ptr(), SCS_U32_NIL, TYPE_U32, 0, on_game_time, ctx);
    (p.register_for_event)(EVENT_PAUSED, on_pause, ctx);
    (p.register_for_event)(EVENT_STARTED, on_pause, ctx);
    (p.common.log)(LOG_MESSAGE, c"ETS2 Spotify Radio: telemetry plugin loaded".as_ptr());
    SCS_RESULT_OK
}

/// # Safety
/// Вызывается игрой по контракту SCS SDK.
#[no_mangle]
pub unsafe extern "system" fn scs_telemetry_shutdown() {
    let view = VIEW.swap(null_mut(), Ordering::AcqRel);
    if !view.is_null() {
        (*view).magic = 0;
        UnmapViewOfFile(view as *const c_void);
    }
    let map = MAPPING.swap(null_mut(), Ordering::AcqRel);
    if !map.is_null() {
        CloseHandle(map as isize);
    }
}
