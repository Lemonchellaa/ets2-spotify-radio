//! Минимальный клиент Spotify Web API с авторизацией PKCE (без client secret).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::AppConfig;
use crate::server::{percent_decode, percent_encode};

pub type Cfg = Arc<Mutex<AppConfig>>;

const API: &str = "https://api.spotify.com/v1";
const SCOPES: &str = "user-read-playback-state user-modify-playback-state user-read-currently-playing \
                      playlist-read-private playlist-read-collaborative user-library-read user-library-modify";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Device {
    #[serde(skip)]
    pub id: String,
    pub name: String,
    #[serde(rename = "Type")]
    pub kind: String,
    pub is_active: bool,
}

#[derive(Clone, Debug)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub uri: String,
    pub tracks: i32,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct NowPlaying {
    pub is_playing: bool,
    pub track_id: Option<String>,
    pub title: String,
    pub artists: String,
    pub album_art_url: Option<String>,
    pub progress_ms: i64,
    pub duration_ms: i64,
    pub context_uri: Option<String>,
    pub device_name: Option<String>,
}

#[derive(Debug)]
pub struct SpotifyError(pub String);
impl std::fmt::Display for SpotifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for SpotifyError {}

fn err<T>(msg: impl Into<String>) -> anyhow::Result<T> {
    Err(SpotifyError(msg.into()).into())
}

#[derive(Default)]
struct Token {
    access: Option<String>,
    expires: Option<Instant>,
    user_id: Option<String>,
}

pub struct SpotifyApi {
    cfg: Cfg,
    http: reqwest::Client,
    token: tokio::sync::Mutex<Token>,
    /// Любимые треки (uri) и когда их загрузили — чтобы не ждать 10 страниц при каждом переключении.
    liked_cache: Mutex<Option<(Instant, Vec<String>)>>,
    /// Spotify отвечает «ок» на контекст коллекции, но не запускает его — сразу играем списком.
    collection_broken: std::sync::atomic::AtomicBool,
}

impl SpotifyApi {
    pub fn new(cfg: Cfg) -> Self {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(15)).build().expect("http client");
        Self {
            cfg,
            http,
            token: tokio::sync::Mutex::new(Token::default()),
            liked_cache: Mutex::new(None),
            collection_broken: Default::default(),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.cfg.lock().unwrap().client_id.trim().is_empty()
    }
    pub fn is_signed_in(&self) -> bool {
        !self.cfg.lock().unwrap().protected_refresh_token.is_empty()
    }
    fn client_id(&self) -> String {
        self.cfg.lock().unwrap().client_id.trim().to_string()
    }

    // ───────────────────────── авторизация ─────────────────────────

    pub async fn login(&self) -> anyhow::Result<()> {
        if !self.is_configured() {
            return err("Сначала укажи Client ID в настройках.");
        }
        let redirect = self.cfg.lock().unwrap().redirect_uri.clone();
        let url = reqwest::Url::parse(&redirect)?;
        let port = url.port_or_known_default().unwrap_or(8989);
        let path = url.path().to_string();

        let verifier = b64url(&random_bytes(48));
        let challenge = b64url(&sha2::Sha256::digest(verifier.as_bytes()));
        let state = b64url(&random_bytes(12));

        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => l,
            Err(_) => {
                return err(format!(
                    "Порт {port} занят (возможно, Spotifast сейчас входит в аккаунт). Закрой окно входа Spotifast и повтори."
                ))
            }
        };
        let auth = format!(
            "https://accounts.spotify.com/authorize?{}",
            query(&[
                ("client_id", &self.client_id()),
                ("response_type", "code"),
                ("redirect_uri", &redirect),
                ("code_challenge_method", "S256"),
                ("code_challenge", &challenge),
                ("scope", SCOPES),
                ("state", &state),
            ])
        );
        crate::platform::open_url(&auth);

        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (mut s, _) = match tokio::time::timeout(left, listener.accept()).await {
                Ok(Ok(c)) => c,
                Ok(Err(_)) => continue,
                Err(_) => return err("Вход в Spotify не завершён за 5 минут."),
            };
            let mut buf = vec![0u8; 8192];
            let n = tokio::time::timeout(Duration::from_secs(10), s.read(&mut buf)).await.ok().and_then(|r| r.ok()).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let target = req.split("\r\n").next().unwrap_or("").split(' ').nth(1).unwrap_or("").to_string();
            if !target.to_ascii_lowercase().starts_with(&path.to_ascii_lowercase()) {
                respond(&mut s, 404, "Not found").await;
                continue;
            }
            let q = parse_query(&target);
            if let Some(e) = q.iter().find(|(k, _)| k == "error").map(|(_, v)| v.clone()) {
                respond(&mut s, 200, &page("Вход отменён", &format!("Spotify ответил: {}. Можно закрыть вкладку.", html(&e)))).await;
                return err(format!("Spotify отклонил вход: {e}"));
            }
            let code = q.iter().find(|(k, _)| k == "code").map(|(_, v)| v.clone());
            let st = q.iter().find(|(k, _)| k == "state").map(|(_, v)| v.clone());
            let Some(code) = code.filter(|_| st.as_deref() == Some(state.as_str())) else {
                respond(&mut s, 400, &page("Ошибка", "Некорректный ответ Spotify.")).await;
                continue;
            };
            let mut t = self.token.lock().await;
            self.exchange(
                &mut t,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("redirect_uri", &redirect),
                    ("client_id", &self.client_id()),
                    ("code_verifier", &verifier),
                ],
            )
            .await?;
            respond(&mut s, 200, &page("Готово", "ETS2 Spotify Radio подключён к Spotify. Вкладку можно закрыть.")).await;
            return Ok(());
        }
    }

    pub async fn logout(&self) {
        {
            let mut c = self.cfg.lock().unwrap();
            c.set_refresh_token(None);
            c.save();
        }
        *self.token.lock().await = Token::default();
    }

    async fn exchange(&self, t: &mut Token, form: &[(&str, &str)]) -> anyhow::Result<()> {
        let body = query(form);
        let resp = self
            .http
            .post("https://accounts.spotify.com/api/token")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            if form.iter().any(|(k, v)| *k == "grant_type" && *v == "refresh_token") && status.as_u16() == 400 {
                let mut c = self.cfg.lock().unwrap();
                c.set_refresh_token(None);
                c.save();
                return err("Сессия Spotify истекла — войди заново.");
            }
            return err(format!("Не удалось получить токен Spotify ({}): {text}", status.as_u16()));
        }
        let j: Value = serde_json::from_str(&text)?;
        t.access = j["access_token"].as_str().map(str::to_string);
        let secs = j["expires_in"].as_u64().unwrap_or(3600);
        t.expires = Some(Instant::now() + Duration::from_secs(secs.saturating_sub(120)));
        if let Some(r) = j["refresh_token"].as_str().filter(|r| !r.is_empty()) {
            let mut c = self.cfg.lock().unwrap();
            c.set_refresh_token(Some(r));
            c.save();
        }
        Ok(())
    }

    async fn access_token(&self) -> anyhow::Result<String> {
        let mut t = self.token.lock().await;
        if let (Some(a), Some(e)) = (&t.access, t.expires) {
            if Instant::now() < e {
                return Ok(a.clone());
            }
        }
        let Some(rt) = self.cfg.lock().unwrap().refresh_token() else {
            return err("Не выполнен вход в Spotify.");
        };
        let cid = self.client_id();
        self.exchange(&mut t, &[("grant_type", "refresh_token"), ("refresh_token", &rt), ("client_id", &cid)]).await?;
        t.access.clone().ok_or_else(|| SpotifyError("Spotify не выдал токен.".into()).into())
    }

    // ───────────────────────── запросы ─────────────────────────

    async fn send(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> anyhow::Result<Option<Value>> {
        for attempt in 0..3 {
            let token = self.access_token().await?;
            let url = if path.starts_with("http") { path.to_string() } else { format!("{API}{path}") };
            let mut req = self.http.request(method.clone(), &url).bearer_auth(token);
            if let Some(b) = &body {
                req = req.json(b);
            } else if method == reqwest::Method::PUT || method == reqwest::Method::POST {
                req = empty_body(req);
            }
            let resp = req.send().await?;
            let status = resp.status();
            if status.as_u16() == 429 {
                let wait = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(2)
                    .min(10);
                tokio::time::sleep(Duration::from_secs(wait)).await;
                continue;
            }
            if status.as_u16() == 401 && attempt == 0 {
                self.token.lock().await.access = None;
                continue;
            }
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                let msg = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|j| j["error"]["message"].as_str().map(str::to_string))
                    .unwrap_or(text);
                return err(format!("Spotify {}: {msg}", status.as_u16()));
            }
            if text.trim().is_empty() {
                return Ok(None);
            }
            // Команды плеера (next/previous/play…) иногда отвечают не JSON, а строкой-идентификатором.
            return Ok(serde_json::from_str(&text).ok());
        }
        err("Spotify не отвечает (слишком много запросов).")
    }

    async fn get(&self, path: &str) -> anyhow::Result<Option<Value>> {
        self.send(reqwest::Method::GET, path, None).await
    }

    pub async fn user_id(&self) -> anyhow::Result<String> {
        if let Some(u) = self.token.lock().await.user_id.clone() {
            return Ok(u);
        }
        let me = self.get("/me").await?;
        let Some(id) = me.as_ref().and_then(|m| m["id"].as_str()).map(str::to_string) else {
            return err("Не удалось получить профиль Spotify.");
        };
        self.token.lock().await.user_id = Some(id.clone());
        Ok(id)
    }

    pub async fn playlists(&self) -> anyhow::Result<Vec<Playlist>> {
        let mut list = Vec::new();
        let mut next = Some("/me/playlists?limit=50".to_string());
        while let Some(p) = next.take() {
            if list.len() >= 500 {
                break;
            }
            let page = self.get(&p).await?.unwrap_or(Value::Null);
            for it in page["items"].as_array().into_iter().flatten() {
                let (Some(id), Some(uri)) = (it["id"].as_str(), it["uri"].as_str()) else { continue };
                let total = it["tracks"]["total"].as_i64().or_else(|| it["items"]["total"].as_i64()).unwrap_or(-1);
                list.push(Playlist {
                    id: id.into(),
                    name: it["name"].as_str().unwrap_or("Плейлист").into(),
                    uri: uri.into(),
                    tracks: total as i32,
                });
            }
            next = page["next"].as_str().map(|n| n.replace(API, ""));
        }
        Ok(list)
    }

    pub async fn liked_count(&self) -> anyhow::Result<i32> {
        let page = self.get("/me/tracks?limit=1").await?;
        Ok(page.and_then(|p| p["total"].as_i64()).unwrap_or(-1) as i32)
    }

    pub async fn devices(&self) -> anyhow::Result<Vec<Device>> {
        let j = self.get("/me/player/devices").await?.unwrap_or(Value::Null);
        Ok(j["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| {
                Some(Device {
                    id: d["id"].as_str()?.to_string(),
                    name: d["name"].as_str().unwrap_or("").into(),
                    kind: d["type"].as_str().unwrap_or("").into(),
                    is_active: d["is_active"].as_bool().unwrap_or(false),
                })
            })
            .collect())
    }

    pub async fn player(&self) -> anyhow::Result<Option<NowPlaying>> {
        let Some(j) = self.get("/me/player?additional_types=episode").await? else { return Ok(None) };
        let item = &j["item"];
        let artists = match item["artists"].as_array() {
            Some(a) => a.iter().filter_map(|x| x["name"].as_str()).collect::<Vec<_>>().join(", "),
            None => item["show"]["name"].as_str().unwrap_or("").to_string(),
        };
        let images = item["album"]["images"].as_array().or_else(|| item["images"].as_array());
        let art = images.and_then(|im| {
            if im.len() > 1 {
                im[1]["url"].as_str() // средний размер (~300px)
            } else {
                im.iter().filter_map(|i| i["url"].as_str()).last()
            }
            .map(str::to_string)
        });
        Ok(Some(NowPlaying {
            is_playing: j["is_playing"].as_bool().unwrap_or(false),
            track_id: item["id"].as_str().map(str::to_string),
            title: item["name"].as_str().unwrap_or("").into(),
            artists,
            album_art_url: art,
            progress_ms: j["progress_ms"].as_i64().unwrap_or(0),
            duration_ms: item["duration_ms"].as_i64().unwrap_or(0),
            context_uri: j["context"]["uri"].as_str().map(str::to_string),
            device_name: j["device"]["name"].as_str().map(str::to_string),
        }))
    }

    pub async fn play_context(&self, device_id: &str, context_uri: &str) -> anyhow::Result<()> {
        let path = format!("/me/player/play?device_id={}", percent_encode(device_id));
        if context_uri == "spotify:collection" {
            let uid = self.user_id().await?;
            let first = self
                .send(reqwest::Method::PUT, &path, Some(json!({ "context_uri": format!("spotify:user:{uid}:collection") })))
                .await;
            if first.is_ok() {
                return Ok(());
            }
            // Запасной путь: любимые треки списком.
            if self.play_liked_list(device_id).await? {
                return Ok(());
            }
            return first.map(|_| ());
        }
        self.send(reqwest::Method::PUT, &path, Some(json!({ "context_uri": context_uri }))).await?;
        Ok(())
    }

    /// Включить любимые треки списком (без контекста коллекции). false — любимых нет.
    pub async fn play_liked_list(&self, device_id: &str) -> anyhow::Result<bool> {
        let mut uris = self.liked_uris_cached().await?;
        if uris.is_empty() {
            return Ok(false);
        }
        if self.cfg.lock().unwrap().shuffle {
            shuffle(&mut uris);
        }
        uris.truncate(300);
        let path = format!("/me/player/play?device_id={}", percent_encode(device_id));
        self.send(reqwest::Method::PUT, &path, Some(json!({ "uris": uris }))).await?;
        Ok(true)
    }

    /// Любимые треки из кэша (обновляется раз в 30 минут).
    pub async fn liked_uris_cached(&self) -> anyhow::Result<Vec<String>> {
        if let Some((at, uris)) = self.liked_cache.lock().unwrap().as_ref() {
            if at.elapsed() < Duration::from_secs(30 * 60) && !uris.is_empty() {
                return Ok(uris.clone());
            }
        }
        let uris = self.liked_uris(500).await?;
        *self.liked_cache.lock().unwrap() = Some((Instant::now(), uris.clone()));
        Ok(uris)
    }

    pub fn collection_broken(&self) -> bool {
        self.collection_broken.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn mark_collection_broken(&self) {
        self.collection_broken.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    async fn liked_uris(&self, max: usize) -> anyhow::Result<Vec<String>> {
        let mut uris = Vec::new();
        let mut next = Some("/me/tracks?limit=50".to_string());
        while let Some(p) = next.take() {
            if uris.len() >= max {
                break;
            }
            let page = self.get(&p).await?.unwrap_or(Value::Null);
            for it in page["items"].as_array().into_iter().flatten() {
                if let Some(u) = it["track"]["uri"].as_str() {
                    uris.push(u.to_string());
                }
            }
            next = page["next"].as_str().map(|n| n.replace(API, ""));
        }
        Ok(uris)
    }

    pub async fn resume(&self, device_id: Option<&str>) -> anyhow::Result<()> {
        self.send(reqwest::Method::PUT, &format!("/me/player/play{}", dev(device_id, '?')), None).await.map(|_| ())
    }
    /// Перевести воспроизведение на устройство (PUT /me/player).
    pub async fn transfer(&self, device_id: &str, play: bool) -> anyhow::Result<()> {
        self.send(reqwest::Method::PUT, "/me/player", Some(json!({ "device_ids": [device_id], "play": play }))).await.map(|_| ())
    }
    pub async fn pause(&self) -> anyhow::Result<()> {
        self.send(reqwest::Method::PUT, "/me/player/pause", None).await.map(|_| ())
    }
    pub async fn next(&self) -> anyhow::Result<()> {
        self.send(reqwest::Method::POST, "/me/player/next", None).await.map(|_| ())
    }
    pub async fn previous(&self) -> anyhow::Result<()> {
        self.send(reqwest::Method::POST, "/me/player/previous", None).await.map(|_| ())
    }
    pub async fn set_shuffle(&self, on: bool, device_id: Option<&str>) -> anyhow::Result<()> {
        let path = format!("/me/player/shuffle?state={on}{}", dev(device_id, '&'));
        self.send(reqwest::Method::PUT, &path, None).await.map(|_| ())
    }
    pub async fn save_track(&self, track_id: &str) -> anyhow::Result<()> {
        let path = format!("/me/library?uris={}", percent_encode(&format!("spotify:track:{track_id}")));
        if self.send(reqwest::Method::PUT, &path, None).await.is_err() {
            self.send(reqwest::Method::PUT, &format!("/me/tracks?ids={track_id}"), None).await?;
        }
        Ok(())
    }

    /// Обложка альбома (сырые байты JPEG).
    pub async fn download(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        Ok(self.http.get(url).send().await?.error_for_status()?.bytes().await?.to_vec())
    }
}

fn dev(device_id: Option<&str>, sep: char) -> String {
    match device_id {
        Some(d) if !d.is_empty() => format!("{sep}device_id={}", percent_encode(d)),
        _ => String::new(),
    }
}

// ───────────────────────── утилиты ─────────────────────────

fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    getrandom::fill(&mut v).expect("random");
    v
}

fn shuffle<T>(v: &mut [T]) {
    let mut r = random_bytes(v.len() * 4);
    for i in (1..v.len()).rev() {
        let x = u32::from_le_bytes([r[i * 4], r[i * 4 + 1], r[i * 4 + 2], r[i * 4 + 3]]);
        v.swap(i, x as usize % (i + 1));
    }
    r.clear();
}

fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn query(q: &[(&str, &str)]) -> String {
    q.iter().map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v))).collect::<Vec<_>>().join("&")
}

fn parse_query(target: &str) -> Vec<(String, String)> {
    let Some(i) = target.find('?') else { return Vec::new() };
    target[i + 1..]
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut kv = p.splitn(2, '=');
            let k = percent_decode(kv.next().unwrap_or(""));
            let v = percent_decode(&kv.next().unwrap_or("").replace('+', " "));
            (k, v)
        })
        .collect()
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn page(title: &str, text: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>{title}</title>\
         <body style=\"font-family:Segoe UI,sans-serif;background:#121212;color:#eee;display:flex;align-items:center;justify-content:center;height:90vh\">\
         <div style=\"text-align:center\"><h2 style=\"color:#1ed760\">{title}</h2><p>{text}</p></div>"
    )
}

async fn respond(s: &mut tokio::net::TcpStream, code: u16, body: &str) {
    let head = format!(
        "HTTP/1.1 {code} OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes()).await;
    let _ = s.write_all(body.as_bytes()).await;
}

/// Пустое тело для PUT/POST без данных. Без явного `Content-Length: 0` фронтенд Spotify отвечает
/// «411 Length Required» — так в 2.0.0 ломались пауза, следующий трек, «в любимые» и перемешивание.
fn empty_body(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    req.header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::CONTENT_LENGTH, "0")
        .body(Vec::<u8>::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Запрос без тела доходит до проверки токена (401), а не отбивается как 411.
    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn bodiless_put_is_not_411() {
        let http = reqwest::Client::new();
        for m in [reqwest::Method::PUT, reqwest::Method::POST] {
            let req = http.request(m.clone(), format!("{API}/me/player/pause")).bearer_auth("invalid");
            let status = empty_body(req).send().await.unwrap().status().as_u16();
            assert_eq!(status, 401, "{m}");
            // Так было в 2.0.0: тело "" без заголовка длины.
            let old = http.request(m.clone(), format!("{API}/me/player/pause")).bearer_auth("invalid").body("");
            assert_eq!(old.send().await.unwrap().status().as_u16(), 411, "{m} old");
        }
    }
}
