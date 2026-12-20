//! Главное окно (egui). Живёт в трее: крестик только прячет окно.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use egui::{Align2, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, Vec2};

use crate::service::{Service, Snapshot};

// ───────────────────────── тема ─────────────────────────

const BG: Color32 = Color32::from_rgb(18, 18, 18);
const CARD: Color32 = Color32::from_rgb(27, 27, 27);
const CARD_HOVER: Color32 = Color32::from_rgb(36, 36, 36);
const BORDER: Color32 = Color32::from_rgb(44, 44, 44);
const TEXT: Color32 = Color32::from_rgb(236, 236, 236);
const MUTED: Color32 = Color32::from_rgb(150, 150, 150);
const GREEN: Color32 = Color32::from_rgb(30, 215, 96);
const GREEN_HOVER: Color32 = Color32::from_rgb(60, 230, 120);
const GREEN_DIM: Color32 = Color32::from_rgb(22, 60, 36);
const AMBER: Color32 = Color32::from_rgb(240, 180, 60);
const AMBER_DIM: Color32 = Color32::from_rgb(64, 48, 18);
const RED: Color32 = Color32::from_rgb(235, 90, 90);
const RED_DIM: Color32 = Color32::from_rgb(66, 26, 26);
const CONTROL: Color32 = Color32::from_rgb(70, 70, 70);
const ACTIVE_ROW: Color32 = Color32::from_rgb(24, 40, 30);
const INK_DARK: Color32 = Color32::from_rgb(10, 10, 10);

// Глифы Segoe Fluent Icons / Segoe MDL2 Assets
const ICO_PREV: &str = "\u{E892}";
const ICO_NEXT: &str = "\u{E893}";
const ICO_PLAY: &str = "\u{E768}";
const ICO_PAUSE: &str = "\u{E769}";
const ICO_HEART: &str = "\u{EB51}";
const ICO_SYNC: &str = "\u{E895}";
const ICO_MUSIC: &str = "\u{EC4F}";
const ICO_TRUCK: &str = "\u{E806}";
const ICO_BROADCAST: &str = "\u{E789}";
const ICO_LIST: &str = "\u{E8FD}";
const ICO_LIVE: &str = "\u{E93E}";
const ICO_SPEAKERS: &str = "\u{E7F5}";
const ICO_UPDATE: &str = "\u{E896}";

fn body() -> FontId {
    FontId::new(13.0, FontFamily::Proportional)
}
fn small() -> FontId {
    FontId::new(11.7, FontFamily::Proportional)
}
fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}
fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir = std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
    let mut load = |name: &str, files: &[&str]| -> bool {
        for f in files {
            if let Ok(bytes) = std::fs::read(dir.join(f)) {
                fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_owned(bytes)));
                return true;
            }
        }
        false
    };
    let regular = load("segoe", &["segoeui.ttf"]);
    let semibold = load("segoe-sb", &["seguisb.ttf", "segoeuib.ttf"]);
    let ico = load("segoe-icons", &["SegoeIcons.ttf", "segmdl2.ttf"]);
    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    if regular {
        prop.insert(0, "segoe".into());
    }
    let fallback = prop.clone();
    let mut sb = Vec::new();
    if semibold {
        sb.push("segoe-sb".to_string());
    }
    sb.extend(fallback.iter().cloned());
    fonts.families.insert(FontFamily::Name("semibold".into()), sb);
    let mut ic = Vec::new();
    if ico {
        ic.push("segoe-icons".to_string());
    }
    ic.extend(fallback);
    fonts.families.insert(FontFamily::Name("icons".into()), ic);
    ctx.set_fonts(fonts);
}

// ───────────────────────── окно в трее ─────────────────────────

static HWND_MAIN: AtomicIsize = AtomicIsize::new(0);
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Показать окно (из трея, второй копии программы).
static FIRST_SHOW: std::sync::Mutex<Option<std::sync::mpsc::SyncSender<()>>> = std::sync::Mutex::new(None);

/// Ждать первой просьбы показать окно (из трея или от второй копии программы).
pub fn wait_first_show() {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    *FIRST_SHOW.lock().unwrap() = Some(tx);
    let _ = rx.recv();
    *FIRST_SHOW.lock().unwrap() = None;
}

pub fn show_window(svc: &Service) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW};
    if let Some(tx) = FIRST_SHOW.lock().unwrap().as_ref() {
        let _ = tx.try_send(()); // окно ещё не создано — main создаст его
        return;
    }
    let h = HWND_MAIN.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let hwnd = HWND(h as _);
            let _ = ShowWindow(hwnd, SW_SHOW);
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
    svc.ui_visible.store(true, Ordering::Relaxed);
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

fn hide_window(svc: &Service) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
    let h = HWND_MAIN.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = ShowWindow(HWND(h as _), SW_HIDE);
        }
    }
    svc.ui_visible.store(false, Ordering::Relaxed);
}

fn window_visible() -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    let h = HWND_MAIN.load(Ordering::Relaxed);
    h != 0 && unsafe { IsWindowVisible(HWND(h as _)).as_bool() }
}

fn dark_title_bar(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let on: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(HWND(hwnd as _), DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, 4);
    }
}

pub fn run(svc: Arc<Service>, start_hidden: bool) -> anyhow::Result<()> {
    let icon = crate::icon::app_icon_rgba(64, true);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ETS2 Spotify Radio")
            .with_inner_size([836.0, 712.0])
            .with_resizable(false)
            .with_maximize_button(false)
            .with_visible(!start_hidden)
            .with_icon(Arc::new(egui::IconData { rgba: icon, width: 64, height: 64 })),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "ETS2 Spotify Radio",
        options,
        Box::new(move |cc| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = cc.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    HWND_MAIN.store(w.hwnd.get(), Ordering::Relaxed);
                    dark_title_bar(w.hwnd.get());
                }
            }
            let _ = CTX.set(cc.egui_ctx.clone());
            setup_fonts(&cc.egui_ctx);
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            let ctx = cc.egui_ctx.clone();
            *svc.on_changed.lock().unwrap() = Some(Box::new(move || {
                ctx.request_repaint();
                crate::tray::refresh();
            }));
            svc.ui_visible.store(!start_hidden, Ordering::Relaxed);
            Ok(Box::new(App::new(svc.clone(), &cc.egui_ctx)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

// ───────────────────────── приложение ─────────────────────────

struct Art {
    url: Option<String>,
    pending: Option<(String, egui::ColorImage)>,
}

struct App {
    svc: Arc<Service>,
    logo: TextureHandle,
    art_url: Option<String>,
    art_tex: Option<TextureHandle>,
    art: Arc<Mutex<Art>>,
    client_id: String,
    busy_login: Arc<std::sync::atomic::AtomicBool>,
    busy_sync: Arc<std::sync::atomic::AtomicBool>,
    show_help: bool,
}

impl App {
    fn new(svc: Arc<Service>, ctx: &egui::Context) -> Self {
        let logo_img = egui::ColorImage::from_rgba_unmultiplied([64, 64], &crate::icon::app_icon_rgba(64, true));
        let client_id = svc.cfg.lock().unwrap().client_id.clone();
        Self {
            logo: ctx.load_texture("logo", logo_img, egui::TextureOptions::LINEAR),
            svc,
            art_url: None,
            art_tex: None,
            art: Arc::new(Mutex::new(Art { url: None, pending: None })),
            client_id,
            busy_login: Default::default(),
            busy_sync: Default::default(),
            show_help: false,
        }
    }

    fn load_art(&mut self, ctx: &egui::Context, url: Option<String>) {
        if let Some((u, img)) = self.art.lock().unwrap().pending.take() {
            if Some(&u) == self.art_url.as_ref() {
                self.art_tex = Some(ctx.load_texture("art", img, egui::TextureOptions::LINEAR));
            }
        }
        if url == self.art_url {
            return;
        }
        self.art_url = url.clone();
        self.art_tex = None;
        self.art.lock().unwrap().url = url.clone();
        let Some(url) = url else { return };
        if url.starts_with("demo:") {
            self.art_tex = Some(ctx.load_texture("art", demo_cover(300), egui::TextureOptions::LINEAR));
            return;
        }
        let art = self.art.clone();
        let ctx = ctx.clone();
        let svc = self.svc.clone();
        self.svc.rt.spawn(async move {
            let Ok(bytes) = svc.api.download(&url).await else { return };
            let Ok(img) = image::load_from_memory(&bytes) else { return };
            let rgba = img.to_rgba8();
            let ci = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
            let mut a = art.lock().unwrap();
            if a.url.as_deref() == Some(url.as_str()) {
                a.pending = Some((url, ci));
                ctx.request_repaint();
            }
        });
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::from(BG).to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            hide_window(&self.svc);
            return;
        }
        let visible = window_visible();
        self.svc.ui_visible.store(visible, Ordering::Relaxed);
        if visible {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        let snap = self.svc.snapshot();
        let art_url = snap.state.now.as_ref().filter(|n| !n.title.is_empty()).and_then(|n| n.album_art_url.clone());
        self.load_art(ctx, art_url);

        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG)).show(ctx, |ui| {
            let o = ui.min_rect().min;
            let at = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(o + Vec2::new(x, y), Vec2::new(w, h));
            self.header(ui, &snap, at(0.0, 0.0, 836.0, 90.0));
            self.now_playing(ui, &snap, at(18.0, 96.0, 300.0, 352.0));
            self.stations(ui, &snap, at(332.0, 96.0, 486.0, 352.0));
            self.settings(ui, &snap, at(18.0, 462.0, 800.0, 214.0));
            let status = ellipsize(ui, &snap.state.status, small(), 800.0);
            ui.painter().text(o + Vec2::new(18.0, 694.0), Align2::LEFT_CENTER, status, small(), MUTED);
        });

        if self.show_help {
            self.help_window(ctx);
        }
        self.update_window(ctx);
    }
}

// ───────────────────────── разделы окна ─────────────────────────

impl App {
    fn header(&mut self, ui: &mut egui::Ui, snap: &Snapshot, r: Rect) {
        let p = ui.painter().clone();
        let o = r.min;
        p.image(self.logo.id(), Rect::from_min_size(o + Vec2::new(18.0, 14.0), Vec2::splat(28.0)), uv(), Color32::WHITE);
        p.text(o + Vec2::new(54.0, 28.0), Align2::LEFT_CENTER, "ETS2 Spotify Radio", bold(17.5), TEXT);

        let game = snap.game_running;
        let mut chips: Vec<(&str, String, Color32, Color32)> = Vec::new();
        chips.push(if game {
            (ICO_TRUCK, "ETS2 запущена".into(), GREEN_DIM, GREEN)
        } else {
            (ICO_TRUCK, "ETS2 не запущена".into(), CARD_HOVER, MUTED)
        });
        chips.push(if !snap.signed_in {
            (ICO_MUSIC, "Spotify: войди в аккаунт".into(), AMBER_DIM, AMBER)
        } else if snap.player_running {
            (ICO_MUSIC, "Spotifast подключён".into(), GREEN_DIM, GREEN)
        } else {
            (ICO_MUSIC, "Spotifast не запущен".into(), CARD_HOVER, MUTED)
        });
        chips.push(if !snap.server_ok {
            (ICO_BROADCAST, format!("Эфир: порт {} занят", snap.port), RED_DIM, RED)
        } else if snap.listeners > 0 {
            (ICO_BROADCAST, format!("В эфире · слушателей: {}", snap.listeners), GREEN_DIM, GREEN)
        } else {
            (ICO_BROADCAST, format!("Эфир ждёт · :{}", snap.port), CARD_HOVER, MUTED)
        });
        let (cabin_chip, _, _) = cabin_texts(snap);
        chips.push(cabin_chip);
        let update = match &crate::updater::STATE.lock().unwrap().phase {
            crate::updater::Phase::Available(r) => Some(r.version.clone()),
            _ => None,
        };
        if let Some(v) = &update {
            chips.push((ICO_UPDATE, format!("Обновление {v}"), AMBER_DIM, AMBER));
        }

        let mut x = o.x + 18.0;
        for (glyph, text, fill, ink) in chips {
            let tw = text_width(ui, &text, small());
            let rect = Rect::from_min_size(Pos2::new(x, o.y + 56.0), Vec2::new(tw + 40.0, 26.0));
            p.rect_filled(rect, CornerRadius::same(7), fill);
            p.text(Pos2::new(rect.min.x + 18.0, rect.center().y), Align2::CENTER_CENTER, glyph, icons(12.5), ink);
            p.text(Pos2::new(rect.min.x + 28.0, rect.center().y), Align2::LEFT_CENTER, &text, small(), ink);
            x = rect.max.x + 8.0;
            if glyph == ICO_UPDATE {
                // Плашка обновления кликабельна: снова открывает окно со списком изменений.
                let resp = ui.interact(rect, egui::Id::new("update-chip"), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    crate::updater::STATE.lock().unwrap().dismissed = None;
                }
            }
        }
    }

    fn now_playing(&mut self, ui: &mut egui::Ui, snap: &Snapshot, r: Rect) {
        card(ui, r);
        let p = ui.painter().clone();
        let o = r.min;
        p.text(o + Vec2::new(16.0, 20.0), Align2::LEFT_CENTER, "Сейчас в эфире", small(), MUTED);

        let art = Rect::from_min_size(o + Vec2::new(75.0, 36.0), Vec2::splat(150.0));
        match &self.art_tex {
            Some(t) => {
                ui.put(art, egui::Image::new((t.id(), art.size())).corner_radius(6));
            }
            None => {
                p.rect_filled(art, CornerRadius::same(6), GREEN_DIM);
                p.text(art.center(), Align2::CENTER_CENTER, ICO_MUSIC, icons(37.0), GREEN);
            }
        }

        let station = snap.stations.iter().find(|s| Some(&s.key) == snap.state.active_station.as_ref());
        let now = snap.state.now.as_ref().filter(|n| !n.title.is_empty());
        let (title, artist, playing) = match now {
            Some(n) => (
                n.title.clone(),
                match station {
                    Some(s) => format!("{} · {}", n.artists, s.name),
                    None => n.artists.clone(),
                },
                n.is_playing,
            ),
            None if snap.signed_in => ("Тишина в эфире".into(), "Выбери станцию «Spotify · …» в радио кабины".into(), false),
            None => ("Spotify не подключён".into(), "Вставь Client ID ниже и войди".into(), false),
        };
        p.text(o + Vec2::new(16.0, 210.0), Align2::LEFT_CENTER, ellipsize(ui, &title, bold(16.5), 268.0), bold(16.5), TEXT);
        p.text(o + Vec2::new(16.0, 235.0), Align2::LEFT_CENTER, ellipsize(ui, &artist, body(), 268.0), body(), MUTED);

        // прогресс трека
        let bar = Rect::from_min_size(o + Vec2::new(16.0, 257.0), Vec2::new(268.0, 4.0));
        p.rect_filled(bar, CornerRadius::same(2), CONTROL);
        if let Some(n) = now.filter(|n| n.duration_ms > 0) {
            let elapsed = if n.is_playing {
                snap.state.now_stamp.map(|s| s.elapsed().as_millis() as i64).unwrap_or(0)
            } else {
                0
            };
            let pos = (n.progress_ms + elapsed).min(n.duration_ms);
            let w = bar.width() * pos as f32 / n.duration_ms as f32;
            if w > 3.0 {
                p.rect_filled(Rect::from_min_size(bar.min, Vec2::new(w, 4.0)), CornerRadius::same(2), GREEN);
            }
            p.text(o + Vec2::new(16.0, 274.0), Align2::LEFT_CENTER, fmt_ms(pos), small(), MUTED);
            p.text(o + Vec2::new(284.0, 274.0), Align2::RIGHT_CENTER, fmt_ms(n.duration_ms), small(), MUTED);
        }

        let svc = self.svc.clone();
        if circle_button(ui, Rect::from_min_size(o + Vec2::new(46.0, 292.0), Vec2::splat(44.0)), ICO_PREV, false) {
            svc.previous();
        }
        let play_glyph = if playing { ICO_PAUSE } else { ICO_PLAY };
        if circle_button(ui, Rect::from_min_size(o + Vec2::new(100.0, 288.0), Vec2::splat(52.0)), play_glyph, true) {
            svc.play_pause();
        }
        if circle_button(ui, Rect::from_min_size(o + Vec2::new(162.0, 292.0), Vec2::splat(44.0)), ICO_NEXT, false) {
            svc.next();
        }
        if circle_button(ui, Rect::from_min_size(o + Vec2::new(216.0, 292.0), Vec2::splat(44.0)), ICO_HEART, false) {
            svc.like();
        }
    }

    fn stations(&mut self, ui: &mut egui::Ui, snap: &Snapshot, r: Rect) {
        card(ui, r);
        let o = r.min;
        ui.painter().text(o + Vec2::new(16.0, 26.0), Align2::LEFT_CENTER, "Станции в радио ETS2", bold(13.3), TEXT);
        let syncing = self.busy_sync.load(Ordering::Relaxed);
        let sync_rect = Rect::from_min_size(o + Vec2::new(296.0, 10.0), Vec2::new(176.0, 32.0));
        if flat_button(ui, sync_rect, Some(ICO_SYNC), "Синхронизировать", false, !syncing) {
            self.sync_stations();
        }

        let list = Rect::from_min_size(o + Vec2::new(2.0, 52.0), Vec2::new(482.0, 294.0));
        let mut toggled = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(list), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let width = ui.available_width();
                for st in &snap.stations {
                    let (row, _) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::hover());
                    let active = snap.state.active_station.as_ref() == Some(&st.key) && snap.listeners > 0;
                    let p = ui.painter();
                    if active {
                        p.rect_filled(row, CornerRadius::ZERO, ACTIVE_ROW);
                    }
                    p.line_segment(
                        [Pos2::new(row.min.x + 12.0, row.min.y + 0.5), Pos2::new(row.max.x - 12.0, row.min.y + 0.5)],
                        Stroke::new(1.0_f32, BORDER),
                    );
                    let glyph = if active {
                        ICO_BROADCAST
                    } else if st.key == "live" {
                        ICO_LIVE
                    } else if st.key == "liked" {
                        ICO_HEART
                    } else {
                        ICO_LIST
                    };
                    p.text(Pos2::new(row.min.x + 23.0, row.center().y), Align2::CENTER_CENTER, glyph, icons(14.5), if active { GREEN } else { MUTED });
                    let count = if st.tracks >= 0 {
                        st.tracks.to_string()
                    } else if st.key == "live" {
                        "что играет сейчас".into()
                    } else {
                        String::new()
                    };
                    let cw = text_width(ui, &count, small());
                    p.text(Pos2::new(row.max.x - 60.0, row.center().y), Align2::RIGHT_CENTER, &count, small(), MUTED);
                    let font = if active { bold(13.3) } else { body() };
                    let name = ellipsize(ui, &st.name, font.clone(), row.width() - 42.0 - 70.0 - cw);
                    p.text(Pos2::new(row.min.x + 42.0, row.center().y), Align2::LEFT_CENTER, name, font, if st.enabled { TEXT } else { MUTED });

                    let tr = Rect::from_min_size(Pos2::new(row.max.x - 52.0, row.center().y - 12.0), Vec2::new(40.0, 24.0));
                    let mut on = st.enabled;
                    if toggle(ui, tr, &mut on, "", ui.id().with(("st", &st.key))) {
                        let mut c = self.svc.cfg.lock().unwrap();
                        if let Some(s) = c.stations.iter_mut().find(|s| s.key == st.key) {
                            s.enabled = on;
                        }
                        c.save();
                        toggled = true;
                    }
                }
            });
        });
        if toggled {
            self.svc.sync_game_stations();
        }
    }

    fn settings(&mut self, ui: &mut egui::Ui, snap: &Snapshot, r: Rect) {
        card(ui, r);
        let o = r.min;
        let svc = self.svc.clone();
        let mut cfg = svc.cfg.lock().unwrap().clone();
        let before = cfg.clone();

        let col1: [(&str, &mut bool); 3] = [
            ("Запускаться вместе с ETS2", &mut cfg.start_with_windows),
            ("Глушить колонки Spotify (звук только в игре)", &mut cfg.only_in_game),
            ("Пауза, когда радио в кабине выключено", &mut cfg.pause_when_radio_off),
        ];
        for (i, (label, v)) in col1.into_iter().enumerate() {
            let rr = Rect::from_min_size(o + Vec2::new(16.0, 14.0 + i as f32 * 30.0), Vec2::new(380.0, 24.0));
            toggle(ui, rr, v, label, egui::Id::new(("set1", i)));
        }
        let col2: [(&str, &mut bool); 3] = [
            ("Пауза Spotify при выходе из игры", &mut cfg.pause_on_game_exit),
            ("Перемешивать треки", &mut cfg.shuffle),
            ("Горячие клавиши Ctrl+Alt+← → L P", &mut cfg.hotkeys),
        ];
        for (i, (label, v)) in col2.into_iter().enumerate() {
            let rr = Rect::from_min_size(o + Vec2::new(410.0, 14.0 + i as f32 * 30.0), Vec2::new(380.0, 24.0));
            toggle(ui, rr, v, label, egui::Id::new(("set2", i)));
        }

        let p = ui.painter().clone();
        p.hline((o.x + 16.0)..=(o.x + 784.0), o.y + 108.5, Stroke::new(1.0_f32, BORDER));

        // аккаунт Spotify
        let signed = snap.signed_in;
        p.text(
            o + Vec2::new(16.0, 135.0),
            Align2::LEFT_CENTER,
            if signed { "Spotify: вход выполнен" } else { "Spotify Client ID:" },
            body(),
            TEXT,
        );
        if !signed {
            let field = Rect::from_min_size(o + Vec2::new(140.0, 123.0), Vec2::new(300.0, 26.0));
            ui.put(
                field,
                egui::TextEdit::singleline(&mut self.client_id)
                    .hint_text("Client ID из developer.spotify.com")
                    .font(body())
                    .text_color(TEXT)
                    .background_color(CARD_HOVER)
                    .vertical_align(egui::Align::Center),
            );
            let link = Rect::from_min_size(o + Vec2::new(624.0, 126.0), Vec2::new(160.0, 18.0));
            let resp = ui.interact(link, ui.id().with("help"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let ink = if resp.hovered() { GREEN_HOVER } else { GREEN };
            p.text(link.left_center(), Align2::LEFT_CENTER, "Как получить Client ID", small(), ink);
            if resp.clicked() {
                self.show_help = true;
            }
        }
        let busy = self.busy_login.load(Ordering::Relaxed);
        let login = Rect::from_min_size(o + Vec2::new(452.0, 120.0), Vec2::new(160.0, 32.0));
        if flat_button(ui, login, None, if signed { "Выйти" } else { "Войти в Spotify" }, !signed, !busy) {
            self.login_or_logout(signed);
        }

        // битрейт
        p.text(o + Vec2::new(16.0, 160.0), Align2::LEFT_CENTER, "Битрейт:", body(), MUTED);
        ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_min_size(o + Vec2::new(80.0, 148.0), Vec2::new(70.0, 24.0))), |ui| {
            ui.style_mut().visuals.widgets.inactive.weak_bg_fill = CARD_HOVER;
            egui::ComboBox::from_id_salt("bitrate").width(62.0).selected_text(cfg.bitrate.to_string()).show_ui(ui, |ui| {
                for b in [128u32, 192, 256, 320] {
                    ui.selectable_value(&mut cfg.bitrate, b, b.to_string());
                }
            });
        });
        p.text(o + Vec2::new(156.0, 160.0), Align2::LEFT_CENTER, "кбит/с", body(), MUTED);

        // ИИ-ведущий
        let hr = Rect::from_min_size(o + Vec2::new(232.0, 148.0), Vec2::new(270.0, 24.0));
        toggle(ui, hr, &mut cfg.host_enabled, "ИИ-ведущий в Spotify Live", egui::Id::new("host"));
        if cfg.host_enabled {
            p.text(o + Vec2::new(510.0, 160.0), Align2::LEFT_CENTER, "Голос:", body(), MUTED);
            let voice_name = crate::tts::VOICES.iter().find(|v| v.0 == cfg.host_voice).map(|v| v.1).unwrap_or("—");
            ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_min_size(o + Vec2::new(560.0, 148.0), Vec2::new(120.0, 24.0))), |ui| {
                ui.style_mut().visuals.widgets.inactive.weak_bg_fill = CARD_HOVER;
                egui::ComboBox::from_id_salt("host_voice").width(110.0).selected_text(voice_name).show_ui(ui, |ui| {
                    for (id, name) in crate::tts::VOICES {
                        ui.selectable_value(&mut cfg.host_voice, id.to_string(), *name);
                    }
                });
            });
            let tr = Rect::from_min_size(o + Vec2::new(690.0, 146.0), Vec2::new(94.0, 28.0));
            if flat_button(ui, tr, None, "Проверить", false, true) {
                svc.set_status(crate::host::request_test(&svc));
            }
        }

        // Cabin Radio
        p.hline((o.x + 16.0)..=(o.x + 784.0), o.y + 176.5, Stroke::new(1.0_f32, BORDER));
        let (_, cabin_text, cabin_ink) = cabin_texts(snap);
        let galley = ui.fonts(|f| f.layout(cabin_text, small(), cabin_ink, 560.0));
        let ty = o.y + 195.0 - galley.size().y / 2.0;
        p.galley(Pos2::new(o.x + 16.0, ty), galley, cabin_ink);
        let has_launcher = snap.state.cabin.as_ref().and_then(|c| c.launcher_path.as_ref()).is_some();
        if has_launcher {
            let br = Rect::from_min_size(o + Vec2::new(600.0, 180.0), Vec2::new(184.0, 30.0));
            if flat_button(ui, br, Some(ICO_SPEAKERS), "Открыть Cabin Radio", false, true) {
                svc.open_cabin_radio();
            }
        }

        // сохранить изменения настроек
        let changed = cfg.start_with_windows != before.start_with_windows
            || cfg.only_in_game != before.only_in_game
            || cfg.pause_when_radio_off != before.pause_when_radio_off
            || cfg.pause_on_game_exit != before.pause_on_game_exit
            || cfg.shuffle != before.shuffle
            || cfg.hotkeys != before.hotkeys
            || cfg.bitrate != before.bitrate
            || cfg.host_enabled != before.host_enabled
            || cfg.host_voice != before.host_voice;
        if changed {
            {
                let mut c = svc.cfg.lock().unwrap();
                c.start_with_windows = cfg.start_with_windows;
                c.launch_spotifast_with_game = cfg.start_with_windows;
                c.only_in_game = cfg.only_in_game;
                c.pause_when_radio_off = cfg.pause_when_radio_off;
                c.pause_on_game_exit = cfg.pause_on_game_exit;
                c.shuffle = cfg.shuffle;
                c.hotkeys = cfg.hotkeys;
                c.bitrate = cfg.bitrate;
                c.host_enabled = cfg.host_enabled;
                c.host_voice = cfg.host_voice.clone();
                c.save();
            }
            if let Err(e) = crate::platform::set_autostart(cfg.start_with_windows) {
                svc.set_status(format!("Автозапуск: {e}"));
            }
            crate::tray::set_hotkeys(cfg.hotkeys);
            svc.apply_only_in_game();
            if cfg.bitrate != before.bitrate {
                svc.sync_game_stations();
                svc.set_status("Битрейт применится со следующего включения радио.");
            }
        }
    }

    /// Уведомление об обновлении: что нового, загрузка, ошибки.
    fn update_window(&mut self, ctx: &egui::Context) {
        use crate::updater::{self, NoteKind, Phase};
        let (phase, dismissed) = {
            let st = updater::STATE.lock().unwrap();
            (st.phase.clone(), st.dismissed.clone())
        };
        let (rel, key) = match &phase {
            Phase::Available(r) => (Some(r.clone()), r.version.clone()),
            Phase::Downloading { version, .. } | Phase::Restarting(version) => (None, version.clone()),
            Phase::Failed(_) => (None, "failed".to_string()),
            _ => return,
        };
        if dismissed.as_deref() == Some(key.as_str()) {
            return;
        }
        let mut open = true;
        let mut action: Option<&str> = None;
        egui::Window::new("Доступно обновление")
            .id(egui::Id::new("update-window"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(egui::Frame::window(&ctx.style()).fill(CARD).stroke(Stroke::new(1.0_f32, BORDER)).inner_margin(18))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(560.0);
                ui.style_mut().override_font_id = Some(body());
                match &phase {
                    Phase::Available(r) => {
                        ui.label(egui::RichText::new(&r.title).font(bold(16.0)).color(TEXT));
                        ui.label(egui::RichText::new(format!("Сейчас установлена {}, новая — {}.", updater::current_version(), r.version)).color(MUTED));
                        ui.add_space(8.0);
                        egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                            for (kind, text) in updater::notes_lines(&r.notes) {
                                match kind {
                                    NoteKind::Heading => {
                                        ui.add_space(4.0);
                                        ui.label(egui::RichText::new(text).font(bold(14.0)).color(GREEN));
                                    }
                                    NoteKind::Bullet => {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(egui::RichText::new("•").color(GREEN));
                                            ui.label(egui::RichText::new(text).color(TEXT));
                                        });
                                    }
                                    NoteKind::Text => {
                                        ui.label(egui::RichText::new(text).color(TEXT));
                                    }
                                }
                                ui.add_space(3.0);
                            }
                        });
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new("Программа перезапустится за пару секунд. Если радио в игре включено, после обновления выбери станцию заново.")
                                .font(small())
                                .color(MUTED),
                        );
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            let (r1, _) = ui.allocate_exact_size(Vec2::new(170.0, 32.0), Sense::hover());
                            if flat_button(ui, r1, None, "Обновить сейчас", true, true) {
                                action = Some("install");
                            }
                            let (r2, _) = ui.allocate_exact_size(Vec2::new(90.0, 32.0), Sense::hover());
                            if flat_button(ui, r2, None, "Позже", false, true) {
                                action = Some("later");
                            }
                            let (r3, _) = ui.allocate_exact_size(Vec2::new(170.0, 32.0), Sense::hover());
                            if flat_button(ui, r3, None, "Пропустить версию", false, true) {
                                action = Some("skip");
                            }
                            let (r4, _) = ui.allocate_exact_size(Vec2::new(100.0, 32.0), Sense::hover());
                            if flat_button(ui, r4, None, "На GitHub", false, !r.page.is_empty()) {
                                action = Some("page");
                            }
                        });
                    }
                    Phase::Downloading { version, got, total } => {
                        ui.label(egui::RichText::new(format!("Скачиваю версию {version}…")).color(TEXT));
                        ui.add_space(8.0);
                        let frac = if *total > 0 { *got as f32 / *total as f32 } else { 0.0 };
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .text(format!("{:.1} из {:.1} МБ", *got as f64 / 1048576.0, *total as f64 / 1048576.0))
                                .fill(GREEN_DIM),
                        );
                    }
                    Phase::Restarting(version) => {
                        ui.label(egui::RichText::new(format!("Версия {version} установлена, перезапускаюсь…")).color(TEXT));
                    }
                    Phase::Failed(msg) => {
                        ui.label(egui::RichText::new(msg).color(RED));
                        ui.add_space(8.0);
                        let (r1, _) = ui.allocate_exact_size(Vec2::new(90.0, 32.0), Sense::hover());
                        if flat_button(ui, r1, None, "Закрыть", false, true) {
                            action = Some("later");
                        }
                    }
                    _ => {}
                }
            });
        if !open {
            action = action.or(Some("later"));
        }
        match action {
            Some("install") => {
                if let Some(r) = rel {
                    updater::install(&self.svc, r);
                }
            }
            Some("skip") => {
                if let Some(r) = rel {
                    let mut cfg = self.svc.cfg.lock().unwrap();
                    cfg.skipped_update = r.version.clone();
                    cfg.save();
                    drop(cfg);
                    let mut st = updater::STATE.lock().unwrap();
                    st.phase = Phase::Idle;
                    st.dismissed = None;
                    self.svc.set_status(format!("Версия {} пропущена. Проверить снова — в меню значка в трее.", r.version));
                }
            }
            Some("page") => {
                if let Some(r) = rel {
                    crate::platform::open_url(&r.page);
                }
            }
            Some(_) => {
                let mut st = updater::STATE.lock().unwrap();
                if matches!(st.phase, Phase::Failed(_)) {
                    st.phase = Phase::Idle;
                } else {
                    st.dismissed = Some(key);
                }
            }
            None => {}
        }
    }

    fn help_window(&mut self, ctx: &egui::Context) {
        let mut open = true;
        let mut go = false;
        egui::Window::new("Как получить Client ID")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(egui::Frame::window(&ctx.style()).fill(CARD).stroke(Stroke::new(1.0_f32, BORDER)).inner_margin(16))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.style_mut().override_font_id = Some(body());
                for line in [
                    "1. Открой developer.spotify.com/dashboard и войди своим аккаунтом (нужен Premium).",
                    "2. Нажми «Create app». Название любое, например «ETS2 Radio».",
                    "3. Redirect URI: http://127.0.0.1:8989/login (тот же, что у Spotifast — один Client ID подойдёт обоим).",
                    "4. Отметь «Web API», сохрани.",
                    "5. Скопируй Client ID из настроек приложения и вставь сюда, затем «Войти в Spotify».",
                ] {
                    ui.label(egui::RichText::new(line).color(TEXT));
                    ui.add_space(4.0);
                }
                ui.add_space(8.0);
                let (r, _) = ui.allocate_exact_size(Vec2::new(260.0, 32.0), Sense::hover());
                if flat_button(ui, r, None, "Открыть Spotify Developer Dashboard", true, true) {
                    go = true;
                }
            });
        if go {
            crate::platform::open_url("https://developer.spotify.com/dashboard");
        }
        self.show_help = open && !go;
    }

    fn login_or_logout(&mut self, signed: bool) {
        let svc = self.svc.clone();
        if signed {
            self.svc.rt.spawn(async move {
                svc.api.logout().await;
                svc.set_status("Вы вышли из Spotify.");
            });
            return;
        }
        let id = self.client_id.trim().to_string();
        if id.len() < 20 {
            svc.set_status("Вставь Client ID (32 символа) из Spotify Developer Dashboard.");
            return;
        }
        {
            let mut c = svc.cfg.lock().unwrap();
            c.client_id = id;
            c.save();
        }
        svc.set_status("Открыл браузер — подтверди доступ в Spotify…");
        let busy = self.busy_login.clone();
        busy.store(true, Ordering::Relaxed);
        let busy_sync = self.busy_sync.clone();
        self.svc.rt.spawn(async move {
            match svc.api.login().await {
                Ok(()) => {
                    svc.set_status("Вход выполнен. Загружаю плейлисты…");
                    busy_sync.store(true, Ordering::Relaxed);
                    if let Err(e) = svc.refresh_stations().await {
                        svc.set_status(e.to_string());
                    }
                    busy_sync.store(false, Ordering::Relaxed);
                }
                Err(e) => svc.set_status(e.to_string()),
            }
            busy.store(false, Ordering::Relaxed);
            svc.set_status(svc.snapshot().state.status); // перерисовать окно
        });
    }

    fn sync_stations(&mut self) {
        let svc = self.svc.clone();
        if !svc.api.is_signed_in() {
            svc.sync_game_stations();
            svc.set_status("Без входа в Spotify доступна только станция «Spotify Live». Войди, чтобы добавить плейлисты.");
            return;
        }
        let busy = self.busy_sync.clone();
        busy.store(true, Ordering::Relaxed);
        self.svc.rt.spawn(async move {
            if let Err(e) = svc.refresh_stations().await {
                svc.set_status(e.to_string());
            }
            busy.store(false, Ordering::Relaxed);
        });
    }
}

/// Тексты про Cabin Radio: (плашка, строка в настройках, цвет строки).
fn cabin_texts(snap: &Snapshot) -> ((&'static str, String, Color32, Color32), String, Color32) {
    let c = snap.state.cabin.as_ref();
    let (chip, mut text, mut ink) = match c {
        None => (
            (ICO_SPEAKERS, "Cabin Radio не найден".to_string(), CARD_HOVER, MUTED),
            "Cabin Radio не установлен: станция звучит как обычное радио игры, без 3D-акустики кабины.".to_string(),
            MUTED,
        ),
        Some(c) if !c.plugin_installed => (
            (ICO_SPEAKERS, "Cabin Radio не найден".to_string(), CARD_HOVER, MUTED),
            "Cabin Radio не установлен: станция звучит как обычное радио игры, без 3D-акустики кабины.".to_string(),
            MUTED,
        ),
        Some(c) if c.dsp_active => {
            let cam = if c.camera.as_deref() == Some("exterior") { "внешняя камера" } else { "салон" };
            (
                (ICO_SPEAKERS, format!("Cabin Radio 3D · {cam}"), GREEN_DIM, GREEN),
                "Cabin Radio обрабатывает станцию: динамики кабины, поворот головы, внешняя камера, окна.".to_string(),
                TEXT,
            )
        }
        Some(_) if snap.game_running => (
            (ICO_SPEAKERS, "Cabin Radio: DSP не подключён".to_string(), AMBER_DIM, AMBER),
            "Плагин Cabin Radio есть, но в игре не активен. Открой Cabin Radio и нажми «Запуск / Подключить DSP».".to_string(),
            AMBER,
        ),
        Some(_) => (
            (ICO_SPEAKERS, "Cabin Radio готов".to_string(), CARD_HOVER, MUTED),
            "Плагин Cabin Radio установлен: 3D-звук кабины включится вместе с игрой.".to_string(),
            MUTED,
        ),
    };
    if c.map(|c| c.music_integration_on).unwrap_or(false) {
        text = "В Cabin Radio включена своя интеграция с музыкой: она приглушает радио игры и станцию Spotify. Выключи её в Cabin Radio."
            .into();
        ink = AMBER;
    }
    (chip, text, ink)
}

// ───────────────────────── элементы ─────────────────────────

fn uv() -> Rect {
    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))
}

fn card(ui: &egui::Ui, r: Rect) {
    ui.painter().rect(r, CornerRadius::same(12), CARD, Stroke::new(1.0_f32, BORDER), StrokeKind::Inside);
}

fn text_width(ui: &egui::Ui, text: &str, font: FontId) -> f32 {
    ui.fonts(|f| f.layout_no_wrap(text.to_string(), font, TEXT).size().x)
}

fn ellipsize(ui: &egui::Ui, text: &str, font: FontId, max: f32) -> String {
    if max <= 0.0 {
        return String::new();
    }
    if text_width(ui, text, font.clone()) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let s: String = chars[..mid].iter().collect::<String>() + "…";
        if text_width(ui, &s, font.clone()) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

fn fmt_ms(ms: i64) -> String {
    format!("{}:{:02}", ms / 60000, ms / 1000 % 60)
}

fn circle_button(ui: &mut egui::Ui, r: Rect, glyph: &str, primary: bool) -> bool {
    let resp = ui.interact(r, ui.id().with(("cb", r.min.x as i32, r.min.y as i32)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let p = ui.painter();
    let rad = r.width() / 2.0 - if resp.is_pointer_button_down_on() { 1.0 } else { 0.0 };
    let fill = if primary {
        if resp.hovered() { GREEN_HOVER } else { GREEN }
    } else if resp.hovered() {
        CARD_HOVER
    } else {
        CARD
    };
    p.circle(r.center(), rad, fill, if primary { Stroke::NONE } else { Stroke::new(1.0_f32, BORDER) });
    p.text(r.center(), Align2::CENTER_CENTER, glyph, icons(r.height() * 0.4), if primary { INK_DARK } else { TEXT });
    resp.clicked()
}

fn flat_button(ui: &mut egui::Ui, r: Rect, glyph: Option<&str>, text: &str, primary: bool, enabled: bool) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let mut resp = ui.interact(r, ui.id().with(("fb", text)), sense);
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let p = ui.painter();
    let hovered = enabled && resp.hovered();
    let fill = if primary {
        if hovered { GREEN_HOVER } else { GREEN }
    } else if hovered {
        CARD_HOVER
    } else {
        CARD
    };
    let rr = if resp.is_pointer_button_down_on() { r.shrink(1.0) } else { r };
    p.rect(rr, CornerRadius::same(8), fill, if primary { Stroke::NONE } else { Stroke::new(1.0_f32, BORDER) }, StrokeKind::Inside);
    let ink = if primary { INK_DARK } else if enabled { TEXT } else { MUTED };
    let mut x = r.min.x + 12.0;
    if let Some(g) = glyph {
        p.text(Pos2::new(r.min.x + 18.0, r.center().y), Align2::CENTER_CENTER, g, icons(13.3), ink);
        x = r.min.x + 30.0;
    }
    if glyph.is_none() {
        p.text(r.center(), Align2::CENTER_CENTER, text, body(), ink);
    } else {
        p.text(Pos2::new(x, r.center().y), Align2::LEFT_CENTER, text, body(), ink);
    }
    enabled && resp.clicked()
}

/// Переключатель в стиле Spotify. Возвращает true, если его щёлкнули.
fn toggle(ui: &mut egui::Ui, r: Rect, value: &mut bool, label: &str, id: egui::Id) -> bool {
    let p = ui.painter().clone();
    let (h, w) = (18.0, 34.0);
    let track = Rect::from_min_size(Pos2::new(r.min.x + 1.0, r.center().y - h / 2.0), Vec2::new(w, h));
    let label_w = if label.is_empty() { 0.0 } else { text_width(ui, label, body()) + 10.0 };
    let hit = Rect::from_min_max(r.min, Pos2::new((track.max.x + label_w).min(r.max.x), r.max.y));
    let resp = ui.interact(hit, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        *value = !*value;
    }
    let t = ui.ctx().animate_bool_with_time(id, *value, 0.12);
    let fill = lerp_color(CONTROL, GREEN, t);
    p.rect_filled(track, CornerRadius::same(9), fill);
    let k = h - 6.0;
    let x = egui::lerp((track.min.x + 3.0 + k / 2.0)..=(track.max.x - 3.0 - k / 2.0), t);
    p.circle_filled(Pos2::new(x, track.center().y), k / 2.0, lerp_color(TEXT, Color32::from_rgb(12, 12, 12), t));
    if !label.is_empty() {
        p.text(Pos2::new(track.max.x + 10.0, r.center().y), Align2::LEFT_CENTER, label, body(), TEXT);
    }
    resp.clicked()
}

/// Обложка для демо-режима: закат над ночной трассой (рисуется кодом).
fn demo_cover(size: usize) -> egui::ColorImage {
    let s = size as f32;
    let mut px = vec![Color32::BLACK; size * size];
    let horizon = s * 0.62;
    let sun = Pos2::new(s * 0.5, horizon);
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let c = if fy < horizon {
                // небо: глубокий синий → пурпур → оранжевый у горизонта
                let t = fy / horizon;
                let sky = if t < 0.6 {
                    lerp_color(Color32::from_rgb(14, 18, 48), Color32::from_rgb(92, 34, 96), t / 0.6)
                } else {
                    lerp_color(Color32::from_rgb(92, 34, 96), Color32::from_rgb(242, 120, 60), (t - 0.6) / 0.4)
                };
                let d = ((fx - sun.x).powi(2) + (fy - sun.y).powi(2)).sqrt();
                let r = s * 0.22;
                // солнце с полосами, как на ретро-обложках
                let stripe = fy > horizon - r * 0.7 && ((horizon - fy) / (s * 0.035)) as i32 % 2 == 0;
                if d < r && !stripe {
                    lerp_color(Color32::from_rgb(255, 214, 90), Color32::from_rgb(255, 92, 120), ((fy - (horizon - r)) / r).clamp(0.0, 1.0))
                } else {
                    let glow = (1.0 - (d / (s * 0.5))).clamp(0.0, 1.0) * 0.35;
                    lerp_color(sky, Color32::from_rgb(255, 170, 90), glow)
                }
            } else {
                // земля и дорога в перспективу
                let t = (fy - horizon) / (s - horizon);
                let ground = lerp_color(Color32::from_rgb(28, 12, 40), Color32::from_rgb(8, 6, 14), t);
                let half = s * 0.02 + t * s * 0.42;
                let dx = (fx - s * 0.5).abs();
                if dx < half {
                    let road = lerp_color(Color32::from_rgb(40, 36, 52), Color32::from_rgb(22, 20, 30), t);
                    let dash = dx < 1.0 + t * s * 0.012 && ((1.0 / (t + 0.05)) * 3.0) as i32 % 2 == 0;
                    if dash {
                        Color32::from_rgb(255, 214, 120)
                    } else if (half - dx) < 1.0 + t * 3.0 {
                        Color32::from_rgb(30, 215, 96)
                    } else {
                        road
                    }
                } else {
                    ground
                }
            };
            px[y * size + x] = c;
        }
    }
    egui::ColorImage { size: [size, size], pixels: px }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

