//! Настройки. Формат и путь совпадают с версией на C# (%APPDATA%\ETS2SpotifyRadio\config.json),
//! так что при обновлении сохраняются вход в Spotify, станции и все переключатели.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct StationConfig {
    /// Короткий ключ в URL станции (live, liked или id плейлиста).
    pub key: String,
    pub name: String,
    /// spotify:playlist:..., spotify:collection (любимые) или пусто для «Live».
    pub uri: String,
    pub tracks: i32,
    pub enabled: bool,
}

impl Default for StationConfig {
    fn default() -> Self {
        Self { key: String::new(), name: String::new(), uri: String::new(), tracks: -1, enabled: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub client_id: String,
    pub redirect_uri: String,
    pub port: u16,
    pub bitrate: u32,
    pub start_with_windows: bool,
    pub launch_spotifast_with_game: bool,
    pub pause_on_game_exit: bool,
    pub pause_when_radio_off: bool,
    pub only_in_game: bool,
    pub shuffle: bool,
    pub hotkeys: bool,
    pub spotifast_path: String,
    pub cabin_radio_path: String,
    /// Имена процессов-плееров, чей звук идёт в эфир (по порядку приоритета).
    pub player_processes: Vec<String>,
    /// Часть имени Connect-устройства, на котором играть.
    pub device_name: String,
    pub stations: Vec<StationConfig>,
    /// Refresh-токен, зашифрованный DPAPI (CurrentUser), base64 — как в версии на C#.
    pub protected_refresh_token: String,
    /// ИИ-ведущий в эфире Spotify Live: рассказывает о городах, в которые въезжаешь.
    pub host_enabled: bool,
    /// Нейроголос Microsoft для ведущего (ru-RU-SvetlanaNeural, ru-RU-DmitryNeural, …).
    pub host_voice: String,
    /// Раз в сколько минут ведущий вспоминает ближайший город, если въездов не было (0 — никогда).
    pub host_interval_min: u32,
    /// Проверять обновления на GitHub и предлагать их в окне.
    pub check_updates: bool,
    /// Версия, которую пользователь попросил не предлагать.
    pub skipped_update: String,
    /// Демо-режим: ничего не записывать на диск.
    #[serde(skip)]
    pub no_save: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            redirect_uri: "http://127.0.0.1:8989/login".into(),
            port: 7777,
            bitrate: 320,
            start_with_windows: true,
            launch_spotifast_with_game: true,
            pause_on_game_exit: true,
            pause_when_radio_off: true,
            only_in_game: true,
            shuffle: true,
            hotkeys: true,
            spotifast_path: String::new(),
            cabin_radio_path: String::new(),
            player_processes: vec!["spotifast".into(), "Spotify".into()],
            device_name: "Spotifast".into(),
            stations: Vec::new(),
            protected_refresh_token: String::new(),
            host_enabled: true,
            host_voice: "ru-RU-SvetlanaNeural".into(),
            host_interval_min: 15,
            check_updates: true,
            skipped_update: String::new(),
            no_save: false,
        }
    }
}

pub fn config_dir() -> PathBuf {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    appdata.join("ETS2SpotifyRadio")
}

fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

impl AppConfig {
    pub fn exists() -> bool {
        config_path().exists()
    }

    pub fn load() -> Self {
        std::fs::read(config_path())
            .ok()
            .and_then(|b| {
                // .NET пишет UTF-8 без BOM, но на всякий случай срезаем BOM.
                let b = b.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&b).to_vec();
                serde_json::from_slice(&b).ok()
            })
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if self.no_save {
            return;
        }
        let dir = config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let tmp = dir.join("config.json.tmp");
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, config_path());
            }
        }
    }

    pub fn refresh_token(&self) -> Option<String> {
        if self.protected_refresh_token.is_empty() {
            return None;
        }
        use base64::Engine;
        let raw = base64::engine::general_purpose::STANDARD.decode(&self.protected_refresh_token).ok()?;
        let plain = crate::platform::dpapi_unprotect(&raw)?;
        String::from_utf8(plain).ok()
    }

    pub fn set_refresh_token(&mut self, token: Option<&str>) {
        use base64::Engine;
        self.protected_refresh_token = match token {
            Some(t) if !t.is_empty() => crate::platform::dpapi_protect(t.as_bytes())
                .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
                .unwrap_or_default(),
            _ => String::new(),
        };
    }

    pub fn enabled_stations(&self) -> impl Iterator<Item = &StationConfig> {
        self.stations.iter().filter(|s| s.enabled)
    }

    pub fn ensure_live_station(&mut self) {
        if !self.stations.iter().any(|s| s.key == "live") {
            self.stations.push(StationConfig { key: "live".into(), name: "Spotify Live".into(), ..Default::default() });
        }
    }
}
