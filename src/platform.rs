//! Обёртки над WinAPI: DPAPI, автозапуск, процессы, открытие ссылок.

use std::path::Path;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, FILETIME, HLOCAL, HWND};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW, MODULEENTRY32W,
    PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

// ───────────────────────── DPAPI (совместимо с .NET ProtectedData, CurrentUser) ─────────────────────────

pub fn dpapi_protect(data: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(v)
    }
}

pub fn dpapi_unprotect(data: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).ok()?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(v)
    }
}

// ───────────────────────── автозапуск ─────────────────────────

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "ETS2SpotifyRadio";

pub fn set_autostart(enabled: bool) -> anyhow::Result<()> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(RUN_KEY)?;
    if enabled {
        let exe = std::env::current_exe()?;
        key.set_value(RUN_NAME, &format!("\"{}\" --tray", exe.display()))?;
    } else {
        let _ = key.delete_value(RUN_NAME);
    }
    Ok(())
}

// ───────────────────────── процессы ─────────────────────────

#[derive(Clone, Debug)]
pub struct ProcInfo {
    pub pid: u32,
    #[allow(dead_code)]
    pub parent: u32,
    /// Имя без .exe
    pub name: String,
}

pub fn processes() -> Vec<ProcInfo> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let mut name = String::from_utf16_lossy(&e.szExeFile[..len]);
                if name.to_ascii_lowercase().ends_with(".exe") {
                    name.truncate(name.len() - 4);
                }
                out.push(ProcInfo { pid: e.th32ProcessID, parent: e.th32ParentProcessID, name });
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

pub fn processes_named(list: &[ProcInfo], name: &str) -> Vec<ProcInfo> {
    list.iter().filter(|p| p.name.eq_ignore_ascii_case(name)).cloned().collect()
}

/// Загружен ли в процесс модуль, имя которого содержит `needle`.
pub fn has_module(pid: u32, needle: &str) -> Option<String> {
    let needle = needle.to_ascii_lowercase();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid).ok()?;
        let mut e = MODULEENTRY32W { dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        if Module32FirstW(snap, &mut e).is_ok() {
            loop {
                let len = e.szModule.iter().position(|&c| c == 0).unwrap_or(e.szModule.len());
                let name = String::from_utf16_lossy(&e.szModule[..len]);
                if name.to_ascii_lowercase().contains(&needle) {
                    found = Some(name);
                    break;
                }
                if Module32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Время запуска процесса.
pub fn process_start_time(pid: u32) -> Option<std::time::SystemTime> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let r = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u);
        let _ = CloseHandle(h);
        r.ok()?;
        let ticks = ((c.dwHighDateTime as u64) << 32) | c.dwLowDateTime as u64; // 100 нс с 1601 года
        let unix = ticks.checked_sub(116_444_736_000_000_000)? / 10_000_000;
        Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix))
    }
}

// ───────────────────────── время, COM ─────────────────────────

/// Монотонные миллисекунды с запуска программы.
pub fn now_ms() -> i64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as i64
}

/// COM в режиме MTA для текущего потока (повторный вызов безвреден).
pub fn com_init() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
}

pub fn machine_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// Найти exe в типичных местах: корни локальных дисков, «Загрузки», «Рабочий стол», Program Files.
pub fn fixed_drive_roots() -> Vec<std::path::PathBuf> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    let mut out = Vec::new();
    for c in b'C'..=b'Z' {
        let root = format!("{}:\\", c as char);
        let t = unsafe { GetDriveTypeW(&HSTRING::from(root.as_str())) };
        if t == 3 {
            // DRIVE_FIXED
            out.push(std::path::PathBuf::from(root));
        }
    }
    out
}

// ───────────────────────── оболочка ─────────────────────────

pub fn open_url(url: &str) {
    unsafe {
        ShellExecuteW(Some(HWND::default()), &HSTRING::from("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn open_file(path: &Path) {
    unsafe {
        let dir = path.parent().map(|d| HSTRING::from(d.as_os_str())).unwrap_or_default();
        ShellExecuteW(Some(HWND::default()), &HSTRING::from("open"), &HSTRING::from(path.as_os_str()), PCWSTR::null(), &dir, SW_SHOWNORMAL);
    }
}

/// COM в режиме STA для потока окна (winit требует OleInitialize). Вызывать первым делом в main,
/// чтобы последующие com_init() на этом потоке не перевели его в MTA.
pub fn com_init_sta() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
}

/// Дождаться завершения процесса (не дольше `max`). Нужен после обновления: прошлая версия ещё выходит.
pub fn wait_process_exit(pid: u32, max: std::time::Duration) {
    use windows::Win32::System::Threading::{WaitForSingleObject, PROCESS_SYNCHRONIZE};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(h, max.as_millis() as u32);
            let _ = CloseHandle(h);
        }
    }
}
