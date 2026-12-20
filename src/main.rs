#![windows_subsystem = "windows"]
//! ETS2 Spotify Radio — Spotify как радиостанция в кабине Euro Truck Simulator 2 / American Truck Simulator.

mod audio;
mod config;
mod game;
mod icon;
mod log;
mod mp3;
mod platform;
mod selftest;
mod server;
mod service;
mod spotify;
mod telemetry;
mod cities;
mod host;
mod tts;
mod tray;
mod ui;

use std::sync::Arc;

use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--tone") => {
            let s = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(10);
            let _ = audio::play_tone(s);
            return;
        }
        Some("--selftest") => {
            let report = selftest::run();
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::fs::write(exe.with_file_name("selftest.txt"), report);
            }
            return;
        }
        Some("--demo") => {
            // Окно для скриншотов: заданный трек (по умолчанию Korn — Coming Undone) и станции из настроек.
            // Игра, эфир и Spotify не трогаются, настройки не записываются.
            platform::com_init_sta();
            let cfg = config::AppConfig { no_save: true, ..config::AppConfig::load() };
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("tokio");
            let svc = service::Service::new(cfg, rt.handle().clone());
            svc.enable_demo(
                args.get(1).cloned().unwrap_or_else(|| "Coming Undone".into()),
                args.get(2).cloned().unwrap_or_else(|| "Korn".into()),
            );
            let _ = ui::run(svc, false);
            std::mem::forget(rt);
            return;
        }
        _ => {}
    }

    if !service::test_mode() { unsafe {
        // Одна копия на пользователя. Вторая только показывает окно первой.
        let _mutex = CreateMutexW(None, true, w!("Local\\ETS2SpotifyRadio.Single"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, w!("Local\\ETS2SpotifyRadio.Show")) {
                let _ = SetEvent(ev);
            }
            return;
        }
        std::mem::forget(_mutex);
    } }

    platform::com_init_sta();
    let start_hidden = args.iter().any(|a| a == "--tray");
    let first_run = !config::AppConfig::exists();
    let cfg = config::AppConfig::load();
    cfg.save();
    if first_run && cfg.start_with_windows {
        let _ = platform::set_autostart(true);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .on_thread_start(platform::com_init)
        .build()
        .expect("tokio runtime");
    let svc = service::Service::new(cfg, rt.handle().clone());
    *svc.on_notify.lock().unwrap() = Some(Box::new(tray::balloon));
    svc.start();

    let s2 = svc.clone();
    tray::start(svc.clone(), Box::new(move || ui::show_window(&s2)));

    // Вторая копия программы просит показать окно.
    let s3 = svc.clone();
    std::thread::spawn(move || unsafe {
        let Ok(ev) = CreateEventW(None, false, false, w!("Local\\ETS2SpotifyRadio.Show")) else { return };
        loop {
            WaitForSingleObject(ev, INFINITE);
            ui::show_window(&s3);
        }
    });

    // В трее окно не создаётся вовсе (OpenGL-контекст держит десятки МБ), пока его не откроют впервые.
    if start_hidden {
        *svc.on_changed.lock().unwrap() = Some(Box::new(tray::refresh));
        ui::wait_first_show();
    }
    if let Err(e) = ui::run(svc.clone(), false) {
        log::write(format!("ui failed: {e}"));
        // Без окна программа продолжает работать в трее.
        loop {
            std::thread::park();
        }
    }
    svc.shutdown();
    std::mem::forget(rt);
    let _ = Arc::strong_count(&svc);
}
