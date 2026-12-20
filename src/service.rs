//! Сердце приложения. Связывает игру, эфир и Spotify:
//!  • игра запустилась → тихо стартует Spotifast (--start-hidden);
//!  • в кабине выбрали станцию «Spotify · …» → включается захват звука плеера, Spotify переключается на плейлист;
//!  • радио выключили / сменили на обычную станцию → пауза; игра закрылась → пауза и обновление списка станций.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::audio::{self, LoopbackCapture};
use crate::config::{AppConfig, StationConfig};
use crate::game::{self, CabinState};
use crate::logf;
use crate::mp3::Broadcaster;
use crate::platform::{self, ProcInfo};
use crate::server::StreamServer;
use crate::spotify::{Cfg, Device, NowPlaying, SpotifyApi};

#[derive(Default)]
struct Air {
    broadcaster: Option<Arc<Broadcaster>>,
    capture: Option<LoopbackCapture>,
    player_pids: Vec<u32>,
}

#[derive(Default, Clone)]
pub struct State {
    pub now: Option<NowPlaying>,
    pub now_stamp: Option<Instant>,
    pub cabin: Option<CabinState>,
    pub active_station: Option<String>,
    pub status: String,
    device_id: Option<String>,
    good_device: Option<String>,
    /// «Любимые» запущены списком треков: контекста у плеера нет.
    liked_list: bool,
}

/// Снимок состояния для окна.
#[derive(Clone)]
pub struct Snapshot {
    pub state: State,
    pub game_running: bool,
    pub player_running: bool,
    pub signed_in: bool,
    pub server_ok: bool,
    pub listeners: usize,
    pub port: u16,
    pub stations: Vec<StationConfig>,
}

pub type Callback = Box<dyn Fn() + Send + Sync>;
pub type NotifyFn = Box<dyn Fn(String) + Send + Sync>;

pub struct Service {
    me: Weak<Service>,
    pub cfg: Cfg,
    pub api: SpotifyApi,
    pub rt: tokio::runtime::Handle,
    server: Arc<StreamServer>,
    air: Mutex<Air>,
    ops: tokio::sync::Mutex<()>,
    state: Mutex<State>,
    game_running: AtomicBool,
    player_running: AtomicBool,
    server_ok: AtomicBool,
    pub ui_visible: AtomicBool,
    idle_gen: AtomicU64,
    switch_gen: AtomicU64,
    demo: AtomicBool,
    cabin_warned: AtomicBool,
    pub on_changed: Mutex<Option<Callback>>,
    pub on_notify: Mutex<Option<NotifyFn>>,
}

impl Service {
    pub fn new(cfg: AppConfig, rt: tokio::runtime::Handle) -> Arc<Self> {
        let port = cfg.port;
        let cfg: Cfg = Arc::new(Mutex::new(cfg));
        cfg.lock().unwrap().ensure_live_station();
        let svc = Arc::new_cyclic(|me: &Weak<Service>| Service {
            me: me.clone(),
            api: SpotifyApi::new(cfg.clone()),
            cfg,
            rt,
            server: StreamServer::new(port),
            air: Mutex::new(Air::default()),
            ops: tokio::sync::Mutex::new(()),
            state: Mutex::new(State::default()),
            game_running: AtomicBool::new(false),
            player_running: AtomicBool::new(false),
            server_ok: AtomicBool::new(false),
            ui_visible: AtomicBool::new(false),
            idle_gen: AtomicU64::new(0),
            switch_gen: AtomicU64::new(0),
            demo: AtomicBool::new(false),
            cabin_warned: AtomicBool::new(false),
            on_changed: Mutex::new(None),
            on_notify: Mutex::new(None),
        });
        let w = Arc::downgrade(&svc);
        *svc.server.on_connected.lock().unwrap() = Some(Box::new(move |k| {
            if let Some(s) = w.upgrade() {
                s.on_listener_connected(k)
            }
        }));
        let w = Arc::downgrade(&svc);
        *svc.server.on_disconnected.lock().unwrap() = Some(Box::new(move |k| {
            if let Some(s) = w.upgrade() {
                s.on_listener_disconnected(k)
            }
        }));
        let w = Arc::downgrade(&svc);
        *svc.server.host_test.lock().unwrap() = Some(Box::new(move || match w.upgrade() {
            Some(s) => crate::host::request_test(&s),
            None => String::new(),
        }));
        let w = Arc::downgrade(&svc);
        *svc.server.status.lock().unwrap() = Some(Arc::new(Box::new(move || {
            let w = w.clone();
            Box::pin(async move {
                match w.upgrade() {
                    Some(s) => s.build_status().await,
                    None => "{}".into(),
                }
            })
        })));
        svc
    }

    fn arc(&self) -> Arc<Service> {
        self.me.upgrade().expect("service alive")
    }

    pub fn changed(&self) {
        if let Some(f) = self.on_changed.lock().unwrap().as_ref() {
            f();
        }
    }

    pub fn notify(&self, msg: String) {
        if let Some(f) = self.on_notify.lock().unwrap().as_ref() {
            f(msg);
        }
    }

    pub fn set_status(&self, s: impl Into<String>) {
        let s = s.into();
        logf!("status: {s}");
        self.state.lock().unwrap().status = s;
        self.changed();
    }

    /// Запустить асинхронную операцию; ошибка попадает в строку статуса.
    pub fn spawn<F>(&self, f: impl FnOnce(Arc<Service>) -> F + Send + 'static)
    where
        F: Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        let me = self.arc();
        self.rt.spawn(async move {
            let s = me.clone();
            if let Err(e) = f(me).await {
                s.set_status(e.to_string());
            }
        });
    }

    /// Демо-режим для скриншотов: настоящий трек из Spotify и твои станции, но без игры, эфира и записи настроек.
    pub fn enable_demo(&self, title: String, artist: String) {
        self.demo.store(true, Ordering::Relaxed);
        self.game_running.store(true, Ordering::Relaxed);
        self.player_running.store(true, Ordering::Relaxed);
        self.server_ok.store(true, Ordering::Relaxed);
        {
            let mut c = self.cfg.lock().unwrap();
            if !c.stations.iter().any(|s| s.key == "liked") {
                c.stations.insert(0, StationConfig { key: "liked".into(), name: "Любимые треки".into(), uri: "spotify:collection".into(), ..Default::default() });
            }
        }
        {
            let mut s = self.state.lock().unwrap();
            s.now = Some(NowPlaying { is_playing: true, track_id: None, title: title.clone(), artists: artist.clone(), album_art_url: None, progress_ms: 72_000, duration_ms: 200_000, context_uri: None, device_name: None });
            s.now_stamp = Some(Instant::now());
            s.active_station = Some("liked".into());
            s.status = "В эфире: Любимые треки".into();
        }
        self.spawn(move |s| async move {
            let mut cabin = tokio::task::spawn_blocking(|| game::detect_cabin("")).await.ok();
            if let Some(c) = cabin.as_mut().filter(|c| c.plugin_installed) {
                // в демо игра «запущена» — показываем Cabin Radio в рабочем состоянии
                c.dsp_active = true;
                c.camera = Some("interior".into());
            }
            s.state.lock().unwrap().cabin = cabin;
            if let Some((art, dur)) = demo_lookup(&title, &artist).await {
                let mut st = s.state.lock().unwrap();
                if let Some(n) = st.now.as_mut() {
                    n.album_art_url = Some(art);
                    n.duration_ms = dur;
                }
            }
            s.changed();
            Ok(())
        });
    }

    pub fn snapshot(&self) -> Snapshot {
        let cfg = self.cfg.lock().unwrap();
        Snapshot {
            state: self.state.lock().unwrap().clone(),
            game_running: self.game_running.load(Ordering::Relaxed),
            player_running: self.player_running.load(Ordering::Relaxed),
            signed_in: !cfg.protected_refresh_token.is_empty() || self.demo.load(Ordering::Relaxed),
            server_ok: self.server_ok.load(Ordering::Relaxed),
            listeners: if self.demo.load(Ordering::Relaxed) { 1 } else { self.server.listener_count() },
            port: cfg.port,
            stations: cfg.stations.clone(),
        }
    }

    fn set_now(&self, now: Option<NowPlaying>) {
        let mut st = self.state.lock().unwrap();
        st.now = now;
        st.now_stamp = Some(Instant::now());
    }

    // ───────────────────────── запуск ─────────────────────────

    pub fn start(&self) {
        let (port, players, device) = {
            let c = self.cfg.lock().unwrap();
            (c.port, c.player_processes.join(","), c.device_name.clone())
        };
        logf!(
            "=== start {} exe={} port={port} players=[{players}] device~{device}",
            env!("CARGO_PKG_VERSION"),
            std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()
        );
        match self.server.start(&self.rt) {
            Ok(()) => self.server_ok.store(true, Ordering::Relaxed),
            Err(e) => self.set_status(format!("Порт {port} занят: {e}. Смени порт в config.json.")),
        }
        // Если прошлый запуск завершился аварийно, плеер мог остаться приглушённым — возвращаем громкость.
        let procs = platform::processes();
        let leftovers = self.player_pids(&procs);
        if !leftovers.is_empty() {
            audio::set_quiet(&leftovers, false);
        }
        let game = !game::running_games(&procs).is_empty();
        if !game {
            self.sync_game_stations(); // иначе — после выхода из игры
        }
        self.player_running.store(!self.find_players(&procs).is_empty(), Ordering::Relaxed);

        // Громкость сессий плеера и компенсация — 4 раза в секунду (новая сессия на полной громкости
        // звучала бы из колонок раньше радио игры — «двоится»).
        let w = self.me.clone();
        std::thread::Builder::new()
            .name("audio-tick".into())
            .spawn(move || {
                platform::com_init();
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    let Some(s) = w.upgrade() else { break };
                    s.audio_tick();
                }
            })
            .ok();

        // Игра (раз в 2 с) и Cabin Radio (раз в 5 с).
        let w = self.me.clone();
        std::thread::Builder::new()
            .name("watch".into())
            .spawn(move || {
                platform::com_init();
                let mut n = 0u64;
                loop {
                    let Some(s) = w.upgrade() else { break };
                    if n % 4 == 0 {
                        s.game_tick();
                    }
                    if n % 10 == 0 {
                        s.cabin_tick();
                    }
                    drop(s);
                    n += 1;
                    std::thread::sleep(Duration::from_millis(500));
                }
            })
            .ok();

        // Что играет — раз в 3 с, пока окно открыто или есть слушатели.
        let w = self.me.clone();
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            loop {
                let Some(s) = w.upgrade() else { break };
                s.poll().await;
                drop(s);
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });

        if game && self.cfg.lock().unwrap().launch_spotifast_with_game {
            self.launch_player();
        }

        self.install_telemetry_plugin();
        crate::host::start(&self.arc());
        crate::updater::start(&self.arc());
    }

    /// Выход из программы: вернуть громкость плеера.
    pub fn shutdown(&self) {
        self.stop_air();
    }

    // ───────────────────────── игра ─────────────────────────

    fn game_tick(&self) {
        let procs = platform::processes();
        self.player_running.store(!self.find_players(&procs).is_empty(), Ordering::Relaxed);
        let now = !game::running_games(&procs).is_empty();
        let was = self.game_running.swap(now, Ordering::Relaxed);
        if now == was {
            return;
        }
        if now {
            self.set_status("Игра запущена — радио готово.");
            if self.cfg.lock().unwrap().launch_spotifast_with_game {
                self.launch_player();
            }
        } else {
            self.set_status("Игра закрыта.");
            self.spawn(|s| async move {
                if s.cfg.lock().unwrap().pause_on_game_exit {
                    let _ = s.pause_if_ours().await;
                }
                s.stop_air();
                tokio::time::sleep(Duration::from_secs(4)).await; // игра дописывает live_streams.sii при выходе
                s.sync_game_stations();
                Ok(())
            });
        }
    }

    /// Записать включённые станции в live_streams.sii всех установленных игр.
    pub fn sync_game_stations(&self) -> bool {
        if test_mode() {
            return false; // тестовый запуск не трогает список радио игры
        }
        if game::any_game_running() {
            self.set_status("Список станций обновится в игре после её перезапуска.");
            return false;
        }
        let entries: Vec<String> = {
            let c = self.cfg.lock().unwrap();
            c.enabled_stations().map(|s| game::station_entry(c.port, s, c.bitrate)).collect()
        };
        let mut any = false;
        for file in game::live_stream_files() {
            match game::sync_live_streams(&file, &entries) {
                Ok(ch) => any |= ch,
                Err(e) => {
                    let g = file.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    self.set_status(format!("Не удалось обновить {g}: {e}"));
                }
            }
        }
        self.changed();
        any
    }

    // ───────────────────────── слушатели ─────────────────────────

    fn on_listener_connected(&self, key: String) {
        logf!("listener+ station={key} total={}", self.server.listener_count());
        self.idle_gen.fetch_add(1, Ordering::Relaxed);
        self.start_air();
        self.changed();
        let gen = self.switch_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.spawn(move |s| async move { s.switch_station(key, gen).await });
        if self.api.is_signed_in() {
            // Список любимых — заранее, чтобы переключение на них не ждало загрузки.
            self.spawn(|s| async move {
                let _ = s.api.liked_uris_cached().await; // не вышло — загрузится при переключении
                Ok(())
            });
        }
    }

    fn on_listener_disconnected(&self, key: String) {
        logf!("listener- station={key} total={}", self.server.listener_count());
        self.changed();
        if self.server.listener_count() > 0 {
            return;
        }
        let gen = self.idle_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.spawn(move |s| async move {
            let idle = |s: &Service| s.idle_gen.load(Ordering::Relaxed) == gen && s.server.listener_count() == 0;
            tokio::time::sleep(Duration::from_secs(4)).await; // переключение станций = переподключение, не паузим
            if !idle(&s) {
                return Ok(());
            }
            s.state.lock().unwrap().active_station = None;
            if s.cfg.lock().unwrap().pause_when_radio_off {
                s.pause_if_ours().await?;
            }
            tokio::time::sleep(Duration::from_secs(11)).await;
            if idle(&s) {
                s.stop_air();
            }
            Ok(())
        });
    }

    async fn switch_station(&self, key: String, gen: u64) -> anyhow::Result<()> {
        let _ops = self.ops.lock().await;
        // Пока ждали очереди, в кабине уже выбрали другую станцию — эту пропускаем.
        if self.superseded(gen) || self.server.listener_count() == 0 {
            return Ok(());
        }
        let st = self.cfg.lock().unwrap().stations.iter().find(|s| s.key == key).cloned();
        let Some(st) = st else {
            self.set_status(format!("Неизвестная станция «{key}». Нажми «Синхронизировать»."));
            return Ok(());
        };
        self.state.lock().unwrap().active_station = Some(key.clone());
        self.changed();

        if self.find_players(&platform::processes()).is_empty() {
            self.launch_player();
            self.wait_for_player().await;
        }
        if !self.api.is_signed_in() {
            self.set_status("Войди в Spotify, чтобы станции переключали плейлисты. Сейчас в эфире то, что играет.");
            return Ok(());
        }

        let candidates = self.device_candidates().await?;
        if candidates.is_empty() {
            let dn = self.cfg.lock().unwrap().device_name.clone();
            self.set_status(format!("Spotify не видит устройство «{dn}». В Spotifast включи воспроизведение на этом компьютере."));
            return Ok(());
        }
        let good = self.state.lock().unwrap().good_device.clone();
        let mut dev = candidates[0].clone();
        let cold = !dev.is_active;
        self.start_station(&key, &st, &dev, gen).await?;
        if self.superseded(gen) {
            return Ok(());
        }
        self.set_status(format!("В эфире: {}", st.name));

        // Тишина в эфире. Если это устройство уже звучало раньше, дело не в нём, а в том, что
        // воспроизведение не стартовало, — запускаем станцию заново. Пересаживать музыку на другое
        // устройство имеет смысл, только пока рабочее ещё не найдено: «Spotifast» рядом с Soloist
        // принимает команды, но звука не выводит.
        let mut restarted = false;
        let mut next = 1;
        let mut wait = Duration::from_secs(if cold { 10 } else { 6 });
        loop {
            if self.wait_for_sound(wait, gen).await {
                self.state.lock().unwrap().good_device = Some(dev.name.clone());
                logf!("sound ok on «{}», peak={:.3}", dev.name, self.peak());
                break;
            }
            if self.superseded(gen) || self.server.listener_count() == 0 {
                return Ok(());
            }
            wait = Duration::from_secs(8);
            let known_good = good.as_deref() == Some(dev.name.as_str());
            if !restarted && (known_good || next >= candidates.len()) {
                restarted = true;
                logf!("silence on «{}» — starting the station again", dev.name);
                self.start_station(&key, &st, &dev, gen).await?;
                continue;
            }
            if known_good || next >= candidates.len() {
                logf!("no sound on «{}»", dev.name);
                self.set_status("Spotify играет, но звука от плеера нет. Проверь, что в Spotifast выбран воспроизводящий плеер.");
                break;
            }
            let to = candidates[next].clone();
            next += 1;
            logf!("silence on «{}» — transfer to «{}»", dev.name, to.name);
            self.state.lock().unwrap().device_id = Some(to.id.clone());
            self.api.transfer(&to.id, true).await?;
            dev = to;
        }

        let now = self.api.player().await?;
        self.set_now(now);
        self.changed();
        Ok(())
    }

    /// Запустить станцию на устройстве и убедиться, что Spotify действительно переключился.
    async fn start_station(&self, key: &str, st: &StationConfig, dev: &Device, gen: u64) -> anyhow::Result<()> {
        self.state.lock().unwrap().device_id = Some(dev.id.clone());
        let now = self.api.player().await?;
        self.set_now(now.clone());
        let same_device = now.as_ref().and_then(|n| n.device_name.as_deref()) == Some(dev.name.as_str());
        let playing = now.as_ref().map(|n| n.is_playing).unwrap_or(false);
        let current_ctx = now.as_ref().and_then(|n| n.context_uri.as_deref());
        logf!(
            "switch {key}: target device «{}» active={}; player on «{}» playing={playing} ctx={}",
            dev.name,
            dev.is_active,
            now.as_ref().and_then(|n| n.device_name.clone()).unwrap_or_default(),
            current_ctx.unwrap_or_default()
        );
        let liked_list = self.state.lock().unwrap().liked_list;
        let selected = st.uri.is_empty()
            || same_context(current_ctx, &st.uri)
            || (liked_list && st.uri == COLLECTION && current_ctx.is_none());
        if selected {
            // Нужный плейлист уже выбран (или «Live») — только убедиться, что играет на нашем устройстве.
            if !same_device {
                logf!("transfer to {}", dev.name);
                self.api.transfer(&dev.id, true).await?;
            } else if !playing {
                self.api.resume(Some(&dev.id)).await?;
            }
            return Ok(());
        }

        let shuffle = self.cfg.lock().unwrap().shuffle;
        if let Err(e) = self.api.set_shuffle(shuffle, Some(&dev.id)).await {
            logf!("shuffle: {e}");
        }
        if st.uri == COLLECTION && self.api.collection_broken() && self.api.play_liked_list(&dev.id).await? {
            // Коллекцию Spotify уже однажды не запустил — сразу списком, без 3 с ожидания.
            logf!("play liked tracks as a list on {}", dev.name);
            self.state.lock().unwrap().liked_list = true;
            self.server.clear_backlog();
            return Ok(());
        }
        logf!("play {} on {}", st.uri, dev.name);
        self.api.play_context(&dev.id, &st.uri).await?;
        self.state.lock().unwrap().liked_list = false;
        self.server.clear_backlog();
        if self.context_started(&st.uri, gen).await || self.superseded(gen) {
            return Ok(());
        }
        // Spotify ответил «ок», но плеер остался на старом плейлисте (так бывает с «Любимыми треками»).
        if st.uri == COLLECTION && self.api.play_liked_list(&dev.id).await? {
            logf!("liked context did not start — playing liked tracks as a list");
            self.api.mark_collection_broken();
            self.state.lock().unwrap().liked_list = true;
        } else {
            logf!("{} did not start — sending play again", st.uri);
            self.api.play_context(&dev.id, &st.uri).await?;
        }
        Ok(())
    }

    /// Дождаться, пока плеер покажет нужный контекст (до 3 с).
    async fn context_started(&self, uri: &str, gen: u64) -> bool {
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if self.superseded(gen) {
                return false;
            }
            if let Ok(now) = self.api.player().await {
                if same_context(now.as_ref().and_then(|n| n.context_uri.as_deref()), uri) {
                    self.set_now(now);
                    return true;
                }
            }
        }
        false
    }

    fn superseded(&self, gen: u64) -> bool {
        self.switch_gen.load(Ordering::Relaxed) != gen
    }

    fn peak(&self) -> f32 {
        self.air.lock().unwrap().capture.as_ref().map(|c| c.recent_peak()).unwrap_or(0.0)
    }

    async fn wait_for_sound(&self, timeout: Duration, gen: u64) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout && !self.superseded(gen) {
            tokio::time::sleep(Duration::from_millis(300)).await;
            self.ensure_capture();
            if self.peak() > 0.0005 {
                return true;
            }
        }
        false
    }

    async fn pause_if_ours(&self) -> anyhow::Result<()> {
        logf!("pause requested");
        if !self.api.is_signed_in() {
            return Ok(());
        }
        let dn = self.cfg.lock().unwrap().device_name.to_lowercase();
        if let Some(now) = self.api.player().await? {
            if now.is_playing && now.device_name.unwrap_or_default().to_lowercase().contains(&dn) {
                self.api.pause().await?;
            }
        }
        let now = self.api.player().await?;
        self.set_now(now);
        self.changed();
        Ok(())
    }

    /// Устройства этого компьютера в порядке приоритета: то, где звук уже подтверждался; Soloist (если запущен);
    /// остальные с именем из настроек; компьютер с именем машины.
    async fn device_candidates(&self) -> anyhow::Result<Vec<Device>> {
        let soloist = !platform::processes_named(&platform::processes(), "soloist").is_empty();
        let dn = self.cfg.lock().unwrap().device_name.to_lowercase();
        let machine = platform::machine_name().to_lowercase();
        let good = self.state.lock().unwrap().good_device.clone();
        for i in 0..12 {
            let devs = self.api.devices().await?;
            if i == 0 {
                let list: Vec<String> = devs
                    .iter()
                    .map(|d| format!("{} [{}{}]", d.name, d.kind, if d.is_active { ", active" } else { "" }))
                    .collect();
                logf!("devices: {}", list.join("; "));
            }
            let mut list: Vec<Device> = devs
                .into_iter()
                .filter(|d| d.name.to_lowercase().contains(&dn) || (d.kind == "Computer" && d.name.to_lowercase() == machine))
                .collect();
            list.sort_by_key(|d| {
                let n = d.name.to_lowercase();
                (
                    Some(&d.name) != good.as_ref(),
                    !(soloist && n.contains("soloist")),
                    !n.contains(&dn),
                )
            });
            if !list.is_empty() {
                return Ok(list);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(Vec::new())
    }

    // ───────────────────────── эфир ─────────────────────────

    /// Эфир, в который может говорить ведущий: он включён, в кабине играет Spotify Live и её слушают.
    pub fn host_air(&self) -> Option<Arc<Broadcaster>> {
        if !self.cfg.lock().unwrap().host_enabled {
            return None;
        }
        if self.state.lock().unwrap().active_station.as_deref() != Some("live") || self.server.listener_count() == 0 {
            return None;
        }
        self.air.lock().unwrap().broadcaster.clone()
    }

    /// Поставить плагин телеметрии в установленные игры (нужен ведущему, чтобы знать город).
    pub fn install_telemetry_plugin(&self) {
        if test_mode() {
            return;
        }
        for dir in crate::telemetry::plugin_dirs() {
            match crate::telemetry::install(&dir) {
                Ok(crate::telemetry::Install::UpToDate) => {}
                Ok(r) => logf!("telemetry plugin {r:?}: {}", dir.display()),
                Err(e) => logf!("telemetry plugin: {}: {e}", dir.display()),
            }
        }
    }


    fn start_air(&self) {
        {
            let mut air = self.air.lock().unwrap();
            if air.broadcaster.is_some() {
                return;
            }
            let server = self.server.clone();
            let bitrate = self.cfg.lock().unwrap().bitrate;
            match Broadcaster::start(bitrate, Box::new(move |chunk| server.broadcast(chunk))) {
                Ok(b) => air.broadcaster = Some(Arc::new(b)),
                Err(e) => {
                    drop(air);
                    self.set_status(format!("Не удалось запустить кодер MP3: {e}"));
                    return;
                }
            }
        }
        self.ensure_capture();
    }

    fn stop_air(&self) {
        {
            let mut air = self.air.lock().unwrap();
            air.capture = None;
            air.broadcaster = None;
            if !air.player_pids.is_empty() {
                audio::set_quiet(&air.player_pids, false);
            }
        }
        self.changed();
    }

    fn find_players(&self, procs: &[ProcInfo]) -> Vec<ProcInfo> {
        let names = self.cfg.lock().unwrap().player_processes.clone();
        for n in names {
            let found = platform::processes_named(procs, &n);
            if !found.is_empty() {
                return found;
            }
        }
        Vec::new()
    }

    /// Все процессы плеера, включая помощники Spotifast (soloist.exe), которые могут выводить звук сами.
    fn player_pids(&self, procs: &[ProcInfo]) -> Vec<u32> {
        let players = self.find_players(procs);
        let spotifast = players.iter().any(|p| p.name.to_lowercase().contains("spotifast"));
        let mut pids: Vec<u32> = players.iter().map(|p| p.pid).collect();
        // Помощники soloist — только у Spotifast: чужие процессы и их звук не трогаем.
        if spotifast {
            pids.extend(platform::processes_named(procs, "soloist").iter().map(|p| p.pid));
        }
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    fn ensure_capture(&self) {
        let started;
        {
            let mut air = self.air.lock().unwrap();
            let Some(bc) = air.broadcaster.clone() else { return };
            let procs = platform::processes();
            let players = self.find_players(&procs);
            if players.is_empty() {
                return;
            }
            // Захват идёт по дереву процессов от самого старого процесса плеера.
            let root = players
                .iter()
                .min_by_key(|p| platform::process_start_time(p.pid).unwrap_or(std::time::SystemTime::now() + Duration::from_secs(1 << 30)))
                .cloned()
                .unwrap();
            air.player_pids = self.player_pids(&procs);
            if let Some(c) = &air.capture {
                if c.is_running() && c.pid() == root.pid {
                    return;
                }
            }
            air.capture = None;
            // Сначала приглушаем колонки, потом ставим компенсацию — щелчок на переходе гасится паузой в захвате.
            if self.cfg.lock().unwrap().only_in_game {
                audio::set_quiet(&air.player_pids, true);
            }
            let gain = audio::compensation(audio::get_volume(&air.player_pids));
            let w = self.me.clone();
            let cap = LoopbackCapture::start(
                root.pid,
                gain,
                Box::new(move |d| bc.write(d)),
                Box::new(move |e| {
                    if let Some(s) = w.upgrade() {
                        s.set_status(format!("Захват звука остановился: {e}"));
                    }
                }),
            );
            logf!(
                "capture start pid={} ({}) tree=[{}] gain={gain}",
                root.pid,
                root.name,
                air.player_pids.iter().map(|p| p.to_string()).collect::<Vec<_>>().join(",")
            );
            air.capture = Some(cap);
            started = true;
        }
        if started {
            self.changed();
        }
    }

    fn audio_tick(&self) {
        if self.air.lock().unwrap().broadcaster.is_none() {
            return;
        }
        self.ensure_capture();
        let air = self.air.lock().unwrap();
        if air.player_pids.is_empty() {
            return;
        }
        if self.cfg.lock().unwrap().only_in_game {
            // Плеер может открыть новую аудиосессию (смена трека/формата) на полной громкости:
            // тогда музыка звучит из колонок раньше радио игры — «двоится». Ловим это быстро.
            let lowered = audio::set_quiet(&air.player_pids, true);
            if lowered > 0 && air.capture.as_ref().map(|c| c.total_frames() > 0).unwrap_or(false) {
                logf!("player session was audible in speakers — lowered {lowered} session(s)");
            }
        } else {
            audio::set_quiet(&air.player_pids, false);
        }
        let vol = audio::get_volume(&air.player_pids);
        if let Some(c) = &air.capture {
            c.set_gain(audio::compensation(vol));
        }
    }

    pub fn apply_only_in_game(&self) {
        let only = self.cfg.lock().unwrap().only_in_game;
        {
            let air = self.air.lock().unwrap();
            if !air.player_pids.is_empty() && !only {
                audio::set_quiet(&air.player_pids, false);
            }
        }
        self.audio_tick();
    }

    async fn poll(&self) {
        if !self.api.is_signed_in() {
            return;
        }
        let visible = self.ui_visible.load(Ordering::Relaxed);
        let listeners = self.server.listener_count();
        if !visible && listeners == 0 {
            return;
        }
        let Ok(now) = self.api.player().await else { return };
        let old = self.state.lock().unwrap().now.clone();
        let changed = now.as_ref().map(|n| (&n.track_id, n.is_playing)) != old.as_ref().map(|n| (&n.track_id, n.is_playing));
        self.set_now(now.clone());
        self.changed();
        if let (true, Some(n)) = (changed, now) {
            if n.is_playing && !visible && listeners > 0 {
                self.notify(format!("{} — {}", n.title, n.artists));
            }
        }
    }

    // ───────────────────────── Cabin Radio ─────────────────────────

    fn cabin_tick(&self) {
        let configured = self.cfg.lock().unwrap().cabin_radio_path.clone();
        let st = game::detect_cabin(&configured);
        if let Some(l) = &st.launcher_path {
            if *l != configured {
                let mut c = self.cfg.lock().unwrap();
                c.cabin_radio_path = l.clone();
                c.save();
            }
        }
        let old = self.state.lock().unwrap().cabin.replace(st.clone());
        // Камера (салон ↔ снаружи) меняется постоянно — в журнал только смена состояния плагина.
        let differs = old.as_ref().map(|o| (o.dsp_active, o.plugin_installed, o.music_integration_on))
            != Some((st.dsp_active, st.plugin_installed, st.music_integration_on));
        if differs {
            logf!(
                "cabin radio: plugin={} dsp={} ({}) camera={} musicIntegration={}",
                st.plugin_installed,
                st.dsp_active,
                st.dsp_how.clone().unwrap_or_default(),
                st.camera.clone().unwrap_or_default(),
                st.music_integration_on
            );
        }
        if st.music_integration_on && !self.cabin_warned.swap(true, Ordering::Relaxed) {
            self.notify(
                "В Cabin Radio включена своя интеграция с музыкой — она приглушает радио игры, а с ним и станцию Spotify. Выключи её в Cabin Radio."
                    .into(),
            );
        }
        if !st.music_integration_on {
            self.cabin_warned.store(false, Ordering::Relaxed);
        }
        if old.as_ref() != Some(&st) {
            self.changed();
        }
    }

    /// Открыть лаунчер Cabin Radio (настройки звука кабины, пресеты, CB-рация).
    pub fn open_cabin_radio(&self) {
        let known = self.state.lock().unwrap().cabin.as_ref().and_then(|c| c.launcher_path.clone());
        let exe = known.map(PathBuf::from).or_else(|| game::find_cabin_launcher(&self.cfg.lock().unwrap().cabin_radio_path));
        match exe {
            Some(e) => platform::open_file(&e),
            None => self.set_status("Cabin Radio.exe не найден. Укажи путь в config.json (CabinRadioPath)."),
        }
    }

    // ───────────────────────── плеер ─────────────────────────

    pub fn detect_spotifast(&self) -> Option<PathBuf> {
        let configured = self.cfg.lock().unwrap().spotifast_path.clone();
        if !configured.is_empty() && Path::new(&configured).is_file() {
            return Some(configured.into());
        }
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let Ok(un) = winreg::RegKey::predef(hive).open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall") else { continue };
            for sub in un.enum_keys().flatten() {
                let Ok(k) = un.open_subkey(&sub) else { continue };
                let dn: String = k.get_value("DisplayName").unwrap_or_default();
                if !dn.to_lowercase().contains("spotifast") {
                    continue;
                }
                if let Ok(loc) = k.get_value::<String, _>("InstallLocation") {
                    let exe = Path::new(&loc).join("spotifast.exe");
                    if exe.is_file() {
                        return Some(exe);
                    }
                }
            }
        }
        let local = PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default()).join("Programs").join("Spotifast").join("spotifast.exe");
        local.is_file().then_some(local)
    }

    pub fn launch_player(&self) {
        if !self.find_players(&platform::processes()).is_empty() {
            return;
        }
        let Some(exe) = self.detect_spotifast() else {
            self.set_status("Spotifast не найден. Укажи путь в config.json (SpotifastPath).");
            return;
        };
        let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        match std::process::Command::new(&exe).arg("--start-hidden").current_dir(dir).spawn() {
            Ok(_) => self.set_status("Spotifast запущен в фоне."),
            Err(e) => self.set_status(format!("Не удалось запустить Spotifast: {e}")),
        }
    }

    async fn wait_for_player(&self) {
        for _ in 0..20 {
            if !self.find_players(&platform::processes()).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
        self.ensure_capture();
    }

    // ───────────────────────── команды окна / клавиш / трея ─────────────────────────

    pub fn next(&self) {
        self.spawn(|s| async move {
            s.api.next().await?;
            s.refresh_soon().await
        });
    }
    pub fn previous(&self) {
        self.spawn(|s| async move {
            s.api.previous().await?;
            s.refresh_soon().await
        });
    }
    pub fn play_pause(&self) {
        self.spawn(|s| async move {
            let playing = s.api.player().await?.map(|n| n.is_playing).unwrap_or(false);
            if playing {
                s.api.pause().await?;
            } else {
                let dev = s.state.lock().unwrap().device_id.clone();
                s.api.resume(dev.as_deref()).await?;
            }
            s.refresh_soon().await
        });
    }
    pub fn like(&self) {
        self.spawn(|s| async move {
            let cached = s.state.lock().unwrap().now.clone();
            let now = match cached {
                Some(n) => Some(n),
                None => s.api.player().await?,
            };
            let Some((id, title)) = now.and_then(|n| n.track_id.map(|id| (id, n.title))) else { return Ok(()) };
            s.api.save_track(&id).await?;
            s.notify(format!("♥ {title} — в любимых"));
            s.set_status(format!("Добавлено в любимые: {title}"));
            Ok(())
        });
    }

    async fn refresh_soon(&self) -> anyhow::Result<()> {
        tokio::time::sleep(Duration::from_millis(600)).await;
        let now = self.api.player().await?;
        self.set_now(now);
        self.changed();
        Ok(())
    }

    /// Подтянуть плейлисты из Spotify и обновить список станций.
    pub async fn refresh_stations(&self) -> anyhow::Result<()> {
        let playlists = self.api.playlists().await?;
        let liked = self.api.liked_count().await.unwrap_or(-1);
        let count;
        {
            let mut c = self.cfg.lock().unwrap();
            let old = c.stations.clone();
            let keep = |key: &str, name: &str, uri: &str, tracks: i32| {
                let mut s = old.iter().find(|s| s.key == key).cloned().unwrap_or(StationConfig { key: key.into(), ..Default::default() });
                s.name = name.into();
                s.uri = uri.into();
                s.tracks = tracks;
                s
            };
            let mut list = vec![keep("liked", "Любимые треки", "spotify:collection", liked)];
            for p in playlists {
                if !list.iter().any(|s| s.key == p.id) {
                    list.push(keep(&p.id, &p.name, &p.uri, p.tracks));
                }
            }
            list.push(old.iter().find(|s| s.key == "live").cloned().unwrap_or(StationConfig {
                key: "live".into(),
                name: "Spotify Live".into(),
                ..Default::default()
            }));
            c.stations = list;
            c.save();
            count = c.enabled_stations().count();
        }
        let synced = self.sync_game_stations();
        if self.game_running.load(Ordering::Relaxed) {
            self.set_status(format!("Станций: {count}. В игре появятся после её перезапуска."));
        } else {
            self.set_status(format!("Станций в игре: {count}.{}", if synced { " Список радио ETS2 обновлён." } else { "" }));
        }
        Ok(())
    }

    // ───────────────────────── /status ─────────────────────────

    async fn build_status(&self) -> String {
        let (mut devices, mut player) = (json!(null), json!(null));
        if self.api.is_signed_in() {
            devices = match self.api.devices().await {
                Ok(d) => json!(d),
                Err(e) => json!(format!("error: {e}")),
            };
            player = match self.api.player().await {
                Ok(p) => json!(p),
                Err(e) => json!(format!("error: {e}")),
            };
        }
        let procs = platform::processes();
        let players: Vec<_> = self.find_players(&procs).iter().map(|p| json!({ "ProcessName": p.name, "Id": p.pid })).collect();
        let (capture, pids) = {
            let air = self.air.lock().unwrap();
            let cap = air.capture.as_ref().map(|c| {
                json!({
                    "pid": c.pid(),
                    "running": c.is_running(),
                    "frames": c.total_frames(),
                    "gain": c.gain(),
                    "peak": (c.recent_peak() * 1000.0).round() / 1000.0,
                })
            });
            (cap, air.player_pids.clone())
        };
        let st = self.state.lock().unwrap().clone();
        let cfg = self.cfg.lock().unwrap().clone();
        let air_on = self.air.lock().unwrap().broadcaster.is_some();
        let v = json!({
            "version": env!("CARGO_PKG_VERSION"),
            "game": self.game_running.load(Ordering::Relaxed),
            "signedIn": !cfg.protected_refresh_token.is_empty(),
            "deviceNameFilter": cfg.device_name,
            "playerProcesses": players,
            "capture": capture,
            "sessionVolume": if pids.is_empty() { None } else { Some(audio::get_volume(&pids)) },
            "onAir": air_on,
            "listeners": self.server.listener_count(),
            "activeStation": st.active_station,
            "lastDeviceId": st.device_id,
            "devices": devices,
            "player": player,
            "cabinRadio": st.cabin,
            "status": st.status,
            "log": crate::log::tail(),
        });
        serde_json::to_string_pretty(&v).unwrap_or_default()
    }
}

const COLLECTION: &str = "spotify:collection";

fn same_context(current: Option<&str>, wanted: &str) -> bool {
    match current {
        None => false,
        Some(c) if wanted == COLLECTION => c.ends_with(":collection"),
        Some(c) => c == wanted,
    }
}

/// Обложка и длительность трека для демо-режима — из открытого поиска iTunes (без входа в Spotify,
/// чтобы не обновлять токен установленной копии программы).
async fn demo_lookup(title: &str, artist: &str) -> Option<(String, i64)> {
    let term = crate::server::percent_encode(&format!("{artist} {title}"));
    let url = format!("https://itunes.apple.com/search?entity=song&limit=5&term={term}");
    let j: serde_json::Value = reqwest::get(url).await.ok()?.json().await.ok()?;
    let items = j["results"].as_array()?;
    let t = items
        .iter()
        .find(|r| r["trackName"].as_str().map(|n| n.eq_ignore_ascii_case(title)).unwrap_or(false))
        .or_else(|| items.first())?;
    let art = t["artworkUrl100"].as_str()?.replace("100x100bb", "600x600bb");
    Some((art, t["trackTimeMillis"].as_i64().unwrap_or(200_000)))
}

/// Тестовый запуск (переменная ETS2RADIO_TEST=1): без единственного экземпляра и без правки live_streams.sii.
pub fn test_mode() -> bool {
    std::env::var("ETS2RADIO_TEST").map(|v| v == "1").unwrap_or(false)
}
