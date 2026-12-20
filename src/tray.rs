//! Значок в трее (меню, всплывающие уведомления) и глобальные горячие клавиши:
//! Ctrl+Alt+→ следующий трек, Ctrl+Alt+← предыдущий, Ctrl+Alt+L — в любимые, Ctrl+Alt+P — пауза/продолжить.
//! Всё живёт в отдельном потоке со своим скрытым окном и циклом сообщений, независимо от главного окна.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::service::Service;

const WM_TRAY: u32 = WM_APP + 1;
const WM_HOTKEYS: u32 = WM_APP + 2;
const WM_REFRESH: u32 = WM_APP + 3;
const WM_BALLOON: u32 = WM_APP + 4;

const CMD_OPEN: usize = 1;
const CMD_PLAYPAUSE: usize = 2;
const CMD_NEXT: usize = 3;
const CMD_LIKE: usize = 4;
const CMD_UPDATE: usize = 5;
const CMD_EXIT: usize = 9;

static HWND_TRAY: AtomicIsize = AtomicIsize::new(0);

struct Ctx {
    svc: Arc<Service>,
    show: Box<dyn Fn() + Send + Sync>,
    balloons: Mutex<VecDeque<String>>,
    on_air: Mutex<Option<bool>>,
    icons: [isize; 2],
    taskbar_created: u32,
}

static CTX: OnceLock<Ctx> = OnceLock::new();

fn post(msg: u32, wp: usize) {
    let h = HWND_TRAY.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as _)), msg, WPARAM(wp), LPARAM(0));
        }
    }
}

/// Обновить значок и подсказку (из любого потока).
pub fn refresh() {
    post(WM_REFRESH, 0);
}

pub fn balloon(text: String) {
    if let Some(c) = CTX.get() {
        c.balloons.lock().unwrap().push_back(text);
        post(WM_BALLOON, 0);
    }
}

/// Убрать значок перед выходом (из любого потока), чтобы в трее не остался «призрак».
pub fn remove_icon() {
    let h = HWND_TRAY.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid(HWND(h as _)));
        }
    }
}

pub fn set_hotkeys(on: bool) {
    post(WM_HOTKEYS, on as usize);
}

pub fn start(svc: Arc<Service>, show: Box<dyn Fn() + Send + Sync>) {
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || unsafe { run(svc, show) })
        .ok();
}

fn wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let w: Vec<u16> = s.encode_utf16().take(N - 1).collect();
    dst[..w.len()].copy_from_slice(&w);
    dst[w.len()] = 0;
}

unsafe fn nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

unsafe fn add_icon(hwnd: HWND, ctx: &Ctx) {
    let mut n = nid(hwnd);
    n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    n.uCallbackMessage = WM_TRAY;
    n.hIcon = HICON(ctx.icons[0] as _);
    wide(&mut n.szTip, "ETS2 Spotify Radio");
    let _ = Shell_NotifyIconW(NIM_ADD, &n);
}

unsafe fn update_icon(hwnd: HWND, ctx: &Ctx) {
    let snap = ctx.svc.snapshot();
    let on_air = snap.listeners > 0;
    let tip = match &snap.state.now {
        Some(n) if !n.title.is_empty() => format!("{} — {}", n.title, n.artists),
        _ => "ETS2 Spotify Radio".to_string(),
    };
    let tip: String = if tip.chars().count() > 63 { tip.chars().take(62).collect::<String>() + "…" } else { tip };
    let mut n = nid(hwnd);
    n.uFlags = NIF_TIP;
    wide(&mut n.szTip, &tip);
    let mut last = ctx.on_air.lock().unwrap();
    if *last != Some(on_air) {
        n.uFlags |= NIF_ICON;
        n.hIcon = HICON(ctx.icons[on_air as usize] as _);
        *last = Some(on_air);
    }
    let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
}

unsafe fn show_balloons(hwnd: HWND, ctx: &Ctx) {
    while let Some(text) = ctx.balloons.lock().unwrap().pop_front() {
        let mut n = nid(hwnd);
        n.uFlags = NIF_INFO;
        n.dwInfoFlags = NIIF_INFO;
        wide(&mut n.szInfoTitle, "ETS2 Spotify Radio");
        wide(&mut n.szInfo, &text);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
    }
}

unsafe fn enable_hotkeys(hwnd: HWND, on: bool) {
    for id in 1..=4 {
        let _ = UnregisterHotKey(Some(hwnd), id);
    }
    if !on {
        return;
    }
    let mods = HOT_KEY_MODIFIERS(0x0002 | 0x0001 | 0x4000); // Ctrl + Alt, без автоповтора
    for (id, vk) in [(1, 0x27u32), (2, 0x25), (3, b'L' as u32), (4, b'P' as u32)] {
        let _ = RegisterHotKey(Some(hwnd), id, mods, vk);
    }
}

unsafe fn show_menu(hwnd: HWND, ctx: &Ctx) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let item = |id: usize, text: &str| {
        let _ = AppendMenuW(menu, MF_STRING, id, &HSTRING::from(text));
    };
    item(CMD_OPEN, "Открыть");
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    item(CMD_PLAYPAUSE, "Пауза / продолжить");
    item(CMD_NEXT, "Следующий трек");
    item(CMD_LIKE, "В любимые");
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let update_label = match &crate::updater::STATE.lock().unwrap().phase {
        crate::updater::Phase::Available(r) => format!("Обновить до {}…", r.version),
        _ => "Проверить обновления".to_string(),
    };
    item(CMD_UPDATE, &update_label);
    item(CMD_EXIT, "Выход");
    let _ = SetMenuDefaultItem(menu, CMD_OPEN as u32, 0);
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None).0 as usize;
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    match cmd {
        CMD_OPEN => (ctx.show)(),
        CMD_PLAYPAUSE => ctx.svc.play_pause(),
        CMD_NEXT => ctx.svc.next(),
        CMD_LIKE => ctx.svc.like(),
        CMD_UPDATE => {
            // Окно покажет изменения и кнопку «Обновить»; если версии ещё нет — сначала проверим.
            let available = matches!(crate::updater::STATE.lock().unwrap().phase, crate::updater::Phase::Available(_));
            crate::updater::STATE.lock().unwrap().dismissed = None;
            if !available {
                let s = ctx.svc.clone();
                ctx.svc.rt.spawn(async move { crate::updater::check(&s, true).await });
            }
            (ctx.show)();
        }
        CMD_EXIT => exit_app(hwnd, ctx),
        _ => {}
    }
}

unsafe fn exit_app(hwnd: HWND, ctx: &Ctx) {
    let _ = Shell_NotifyIconW(NIM_DELETE, &nid(hwnd));
    ctx.svc.shutdown();
    crate::log::write("=== exit");
    std::process::exit(0);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(ctx) = CTX.get() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    match msg {
        WM_TRAY => {
            match (lp.0 & 0xFFFF) as u32 {
                // NIN_BALLOONUSERCLICK: щелчок по уведомлению (например, об обновлении) открывает окно.
                WM_LBUTTONUP | WM_LBUTTONDBLCLK | 0x0405 => (ctx.show)(),
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd, ctx),
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            match wp.0 {
                1 => ctx.svc.next(),
                2 => ctx.svc.previous(),
                3 => ctx.svc.like(),
                _ => ctx.svc.play_pause(),
            }
            LRESULT(0)
        }
        WM_HOTKEYS => {
            enable_hotkeys(hwnd, wp.0 != 0);
            LRESULT(0)
        }
        WM_REFRESH => {
            update_icon(hwnd, ctx);
            LRESULT(0)
        }
        WM_BALLOON => {
            show_balloons(hwnd, ctx);
            LRESULT(0)
        }
        m if m == ctx.taskbar_created => {
            // Проводник перезапустился — значок надо добавить заново.
            *ctx.on_air.lock().unwrap() = None;
            add_icon(hwnd, ctx);
            update_icon(hwnd, ctx);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn run(svc: Arc<Service>, show: Box<dyn Fn() + Send + Sync>) {
    let hinst = GetModuleHandleW(None).unwrap_or_default();
    let class = w!("ETS2SpotifyRadioTray");
    let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
    RegisterClassW(&wc);
    let hotkeys_on = svc.cfg.lock().unwrap().hotkeys;
    let _ = CTX.set(Ctx {
        svc,
        show,
        balloons: Mutex::new(VecDeque::new()),
        on_air: Mutex::new(None),
        icons: [crate::icon::hicon(32, false).0 as isize, crate::icon::hicon(32, true).0 as isize],
        taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
    });
    let Ok(hwnd) = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        w!("ETS2 Spotify Radio tray"),
        WINDOW_STYLE(0),
        0,
        0,
        0,
        0,
        None,
        None,
        Some(hinst.into()),
        None,
    ) else {
        return;
    };
    HWND_TRAY.store(hwnd.0 as isize, Ordering::Relaxed);
    let ctx = CTX.get().unwrap();
    add_icon(hwnd, ctx);
    update_icon(hwnd, ctx);
    enable_hotkeys(hwnd, hotkeys_on);

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}
