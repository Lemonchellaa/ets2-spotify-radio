//! Обновления по воздуху: раз в несколько часов смотрим последний релиз на GitHub. Если он новее,
//! окно показывает список изменений, а по кнопке «Обновить» новый exe скачивается, проверяется
//! (размер, SHA-256 из GitHub, заголовок MZ) и подменяет текущий, после чего программа перезапускается.
//!
//! Подмена работает и для запущенного exe: Windows позволяет переименовать его, но не перезаписать.
//! Поэтому текущий файл становится `*.exe.old` (удаляется при следующем старте), а новый занимает его место.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::logf;
use crate::service::Service;

const RELEASES_URL: &str = "https://api.github.com/repos/Lemonchellaa/ets2-spotify-radio/releases/latest";
const ASSET_NAME: &str = "Ets2SpotifyRadio.exe";
const FIRST_CHECK: Duration = Duration::from_secs(20);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);

/// Адрес, где искать последний релиз (для проверки на своём сервере — переменная ETS2RADIO_UPDATE_URL).
fn releases_url() -> String {
    std::env::var("ETS2RADIO_UPDATE_URL").unwrap_or_else(|_| RELEASES_URL.into())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub title: String,
    pub notes: String,
    pub page: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    /// Есть версия новее текущей.
    Available(Release),
    Downloading { version: String, got: u64, total: u64 },
    /// Скачано и подменено — сейчас программа перезапустится.
    Restarting(String),
    Failed(String),
}

#[derive(Default)]
pub struct Updater {
    pub phase: Phase,
    /// Окно с изменениями показано (или скрыто кнопкой «Позже») для этой версии.
    pub dismissed: Option<String>,
    /// Последняя проверка ничего не нашла (для ответа на ручную проверку).
    pub up_to_date: bool,
}

pub static STATE: Mutex<Updater> = Mutex::new(Updater { phase: Phase::Idle, dismissed: None, up_to_date: false });

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// «v2.10.1» → (2, 10, 1). Нечисловые хвосты («-beta») отбрасываются.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+', ' ']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>());
    let major = it.next()?.ok()?;
    let minor = it.next().unwrap_or(Ok(0)).ok()?;
    let patch = it.next().unwrap_or(Ok(0)).ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

fn parse_release(json: &str) -> anyhow::Result<Option<Release>> {
    let r: GhRelease = serde_json::from_str(json)?;
    if r.draft || r.prerelease {
        return Ok(None);
    }
    let Some(asset) = r.assets.iter().find(|a| a.name.eq_ignore_ascii_case(ASSET_NAME)) else {
        return Ok(None);
    };
    let version = r.tag_name.trim().trim_start_matches(['v', 'V']).to_string();
    Ok(Some(Release {
        title: r.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("Версия {version}")),
        version,
        notes: r.body.unwrap_or_default().replace("\r\n", "\n"),
        page: r.html_url,
        url: asset.browser_download_url.clone(),
        size: asset.size,
        sha256: asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(|h| h.to_ascii_lowercase()),
    }))
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("ETS2SpotifyRadio/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default()
}

/// Последний релиз, если он новее запущенной версии.
pub async fn fetch_newer() -> anyhow::Result<Option<Release>> {
    let resp = client()
        .get(releases_url())
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(30))
        .send()
        .await?;
    if !resp.status().is_success() {
        anyhow::bail!("GitHub ответил {}", resp.status());
    }
    let text = resp.text().await?;
    Ok(parse_release(&text)?.filter(|r| is_newer(&r.version, current_version())))
}

/// Проверить обновления. `manual` — по просьбе пользователя: тогда показываем и «у тебя последняя версия».
pub async fn check(svc: &Service, manual: bool) {
    {
        let mut st = STATE.lock().unwrap();
        if matches!(st.phase, Phase::Downloading { .. } | Phase::Restarting(_)) {
            return;
        }
        st.phase = Phase::Checking;
        st.up_to_date = false;
        if manual {
            st.dismissed = None;
        }
    }
    let result = fetch_newer().await;
    let mut st = STATE.lock().unwrap();
    match result {
        Ok(Some(rel)) => {
            let skipped = !manual && svc.cfg.lock().unwrap().skipped_update == rel.version;
            let fresh = st.phase != Phase::Available(rel.clone());
            logf!("update: {} available (current {}){}", rel.version, current_version(), if skipped { ", skipped by user" } else { "" });
            if skipped {
                st.phase = Phase::Idle;
            } else {
                if fresh && !manual {
                    svc.notify(format!("Доступно обновление {} — открой окно, чтобы посмотреть, что нового.", rel.version));
                }
                st.phase = Phase::Available(rel);
            }
        }
        Ok(None) => {
            st.phase = Phase::Idle;
            st.up_to_date = manual;
            if manual {
                svc.set_status(format!("Установлена последняя версия ({}).", current_version()));
            }
        }
        Err(e) => {
            logf!("update check failed: {e}");
            st.phase = if manual { Phase::Failed(format!("Не удалось проверить обновления: {e}")) } else { Phase::Idle };
        }
    }
    drop(st);
    svc.changed();
}

/// Фоновая проверка: вскоре после старта и дальше раз в 6 часов.
pub fn start(svc: &Arc<Service>) {
    cleanup_old();
    let w = Arc::downgrade(svc);
    svc.rt.spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            let Some(s) = w.upgrade() else { return };
            if s.cfg.lock().unwrap().check_updates {
                check(&s, false).await;
                if crate::service::test_mode() && std::env::var("ETS2RADIO_UPDATE_AUTOINSTALL").is_ok() {
                    let rel = match &STATE.lock().unwrap().phase {
                        Phase::Available(r) => Some(r.clone()),
                        _ => None,
                    };
                    if let Some(r) = rel {
                        install(&s, r);
                    }
                }
            }
            drop(s);
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

fn old_path(exe: &Path) -> PathBuf {
    exe.with_extension("exe.old")
}

fn new_path(exe: &Path) -> PathBuf {
    exe.with_extension("exe.new")
}

/// Убрать файл прошлой версии, оставшийся после обновления.
pub fn cleanup_old() {
    let Ok(exe) = std::env::current_exe() else { return };
    let old = old_path(&exe);
    for _ in 0..20 {
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(250)); // прошлая версия ещё закрывается
    }
}

/// Скачать exe релиза в `dest`, сверяя размер и SHA-256. `progress(got, total)`.
pub async fn download(rel: &Release, dest: &Path, mut progress: impl FnMut(u64, u64)) -> anyhow::Result<()> {
    let mut resp = client().get(&rel.url).timeout(Duration::from_secs(600)).send().await?;
    if !resp.status().is_success() {
        anyhow::bail!("сервер ответил {}", resp.status());
    }
    let total = resp.content_length().unwrap_or(rel.size);
    let mut data: Vec<u8> = Vec::with_capacity(total as usize);
    while let Some(chunk) = resp.chunk().await? {
        data.extend_from_slice(&chunk);
        progress(data.len() as u64, total);
    }
    if rel.size > 0 && data.len() as u64 != rel.size {
        anyhow::bail!("файл скачался не полностью ({} из {} байт)", data.len(), rel.size);
    }
    if !data.starts_with(b"MZ") {
        anyhow::bail!("скачанный файл — не программа Windows");
    }
    if let Some(want) = &rel.sha256 {
        let got = format!("{:x}", Sha256::digest(&data));
        if &got != want {
            anyhow::bail!("контрольная сумма не совпала — файл повреждён");
        }
    }
    tokio::fs::write(dest, &data).await?;
    Ok(())
}

/// Поставить скачанный `new` на место `exe`: текущий файл уходит в `*.exe.old`.
pub fn swap_in(exe: &Path, new: &Path) -> anyhow::Result<()> {
    let old = old_path(exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|e| anyhow::anyhow!("не удалось освободить место для новой версии: {e}"))?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe); // откат: старая версия остаётся рабочей
        anyhow::bail!("не удалось поставить новую версию: {e}");
    }
    Ok(())
}

/// Скачать, подменить и перезапуститься. Окно и трей узнают о ходе дела через STATE.
pub fn install(svc: &Arc<Service>, rel: Release) {
    {
        let mut st = STATE.lock().unwrap();
        if matches!(st.phase, Phase::Downloading { .. } | Phase::Restarting(_)) {
            return;
        }
        st.phase = Phase::Downloading { version: rel.version.clone(), got: 0, total: rel.size };
    }
    svc.changed();
    let s = svc.clone();
    svc.rt.spawn(async move {
        let result = async {
            let exe = std::env::current_exe()?;
            let new = new_path(&exe);
            let s2 = s.clone();
            let mut last = std::time::Instant::now();
            download(&rel, &new, |got, total| {
                if let Phase::Downloading { got: g, total: t, .. } = &mut STATE.lock().unwrap().phase {
                    *g = got;
                    *t = total;
                }
                if last.elapsed() > Duration::from_millis(200) {
                    last = std::time::Instant::now();
                    s2.changed();
                }
            })
            .await?;
            swap_in(&exe, &new)?;
            anyhow::Ok(exe)
        }
        .await;
        match result {
            Ok(exe) => {
                logf!("update: {} installed, restarting", rel.version);
                STATE.lock().unwrap().phase = Phase::Restarting(rel.version.clone());
                s.changed();
                restart(&s, &exe);
            }
            Err(e) => {
                logf!("update failed: {e}");
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::fs::remove_file(new_path(&exe));
                }
                STATE.lock().unwrap().phase = Phase::Failed(format!("Обновление не установилось: {e}"));
                s.changed();
            }
        }
    });
}

/// Закрыть эту копию и запустить новую. Новая дождётся, пока эта выйдет (ключ --updated <pid>).
fn restart(svc: &Service, exe: &Path) {
    svc.shutdown();
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--updated").arg(std::process::id().to_string());
    if !svc.ui_visible.load(std::sync::atomic::Ordering::Relaxed) {
        cmd.arg("--tray");
    }
    if let Err(e) = cmd.spawn() {
        logf!("update: could not start the new version: {e}");
    }
    crate::tray::remove_icon();
    crate::log::write("=== exit (update)");
    std::process::exit(0);
}

/// Пример релиза для скриншота окна обновления (--demo с ETS2RADIO_DEMO_UPDATE).
pub fn demo_release() -> Release {
    Release {
        version: "9.9.9".into(),
        title: "9.9.9 — пример обновления".into(),
        notes: "## Что нового\n\n- **Обновления по воздуху.** Программа сама находит новую версию на GitHub и ставит её в один клик.\n- **Список изменений** приходит уведомлением прямо в окно и в трей.\n- Скачанный файл сверяется по SHA-256, при ошибке остаётся прежняя версия.".into(),
        page: "https://github.com/Lemonchellaa/ets2-spotify-radio/releases".into(),
        url: String::new(),
        size: 0,
        sha256: None,
    }
}

/// Список изменений из Markdown релиза в простые строки для окна.
pub fn notes_lines(md: &str) -> Vec<(NoteKind, String)> {
    let clean = |s: &str| s.replace("**", "").replace('`', "").trim().to_string();
    let mut out = Vec::new();
    for line in md.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(h) = t.strip_prefix('#') {
            out.push((NoteKind::Heading, clean(h.trim_start_matches('#'))));
        } else if let Some(b) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            out.push((NoteKind::Bullet, clean(b)));
        } else {
            out.push((NoteKind::Text, clean(t)));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NoteKind {
    Heading,
    Bullet,
    Text,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert_eq!(parse_version("v2.1.0"), Some((2, 1, 0)));
        assert_eq!(parse_version("2.10"), Some((2, 10, 0)));
        assert!(is_newer("v2.10.0", "2.9.9"));
        assert!(is_newer("2.1.1", "2.1.0"));
        assert!(!is_newer("2.1.0", "2.1.0"));
        assert!(!is_newer("2.0.9", "2.1.0"));
        assert!(!is_newer("nightly", "2.1.0"));
    }

    const SAMPLE: &str = r###"{
        "tag_name": "v9.1.0", "name": "9.1.0 — тест", "html_url": "https://example/r",
        "draft": false, "prerelease": false,
        "body": "## Что нового\r\n\r\n- **Голос.** Стало `лучше`.\r\nОбычный текст.",
        "assets": [
            {"name": "ETS2SpotifyRadio-9.1.0-win-x64.zip", "browser_download_url": "https://example/z", "size": 5},
            {"name": "Ets2SpotifyRadio.exe", "browser_download_url": "https://example/e", "size": 7,
             "digest": "sha256:ABCDEF"}
        ]}"###;

    #[test]
    fn release_json_is_read() {
        let r = parse_release(SAMPLE).unwrap().unwrap();
        assert_eq!(r.version, "9.1.0");
        assert_eq!(r.url, "https://example/e");
        assert_eq!(r.size, 7);
        assert_eq!(r.sha256.as_deref(), Some("abcdef"));
        let lines = notes_lines(&r.notes);
        assert_eq!(lines[0], (NoteKind::Heading, "Что нового".into()));
        assert_eq!(lines[1], (NoteKind::Bullet, "Голос. Стало лучше.".into()));
        assert_eq!(lines[2], (NoteKind::Text, "Обычный текст.".into()));
    }

    #[test]
    fn prerelease_and_missing_exe_are_ignored() {
        assert!(parse_release(&SAMPLE.replace("\"prerelease\": false", "\"prerelease\": true")).unwrap().is_none());
        assert!(parse_release(&SAMPLE.replace("Ets2SpotifyRadio.exe", "other.exe")).unwrap().is_none());
    }

    /// Полный путь: локальный «GitHub» отдаёт JSON и exe, скачиваем с проверкой суммы и подменяем файл.
    #[test]
    fn download_verify_and_swap() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut payload = b"MZ".to_vec();
            payload.extend(std::iter::repeat_n(7u8, 300_000));
            let sha = format!("{:x}", Sha256::digest(&payload));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let body = payload.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                while let Ok((mut tcp, _)) = listener.accept().await {
                    let mut buf = [0u8; 2048];
                    let _ = tcp.read(&mut buf).await;
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = tcp.write_all(head.as_bytes()).await;
                    let _ = tcp.write_all(&body).await;
                }
            });
            let rel = Release {
                version: "9.9.9".into(),
                title: String::new(),
                notes: String::new(),
                page: String::new(),
                url: format!("http://127.0.0.1:{port}/e"),
                size: payload.len() as u64,
                sha256: Some(sha),
            };
            let dir = std::env::temp_dir().join(format!("ets2radio-upd-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let exe = dir.join("Ets2SpotifyRadio.exe");
            std::fs::write(&exe, b"MZ old").unwrap();
            let new = new_path(&exe);
            let mut seen = 0;
            download(&rel, &new, |got, _| seen = got).await.unwrap();
            assert_eq!(seen, payload.len() as u64);
            swap_in(&exe, &new).unwrap();
            assert_eq!(std::fs::read(&exe).unwrap(), payload);
            assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"MZ old");
            assert!(!new.exists());

            // Испорченная сумма — файл не принимается.
            let bad = Release { sha256: Some("00".into()), ..rel.clone() };
            assert!(download(&bad, &new, |_, _| {}).await.is_err());
            let _ = std::fs::remove_dir_all(&dir);
        });
    }
}
