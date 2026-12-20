//! Мини-сервер «интернет-радио» на 127.0.0.1. Игра открывает http://127.0.0.1:PORT/station/KEY,
//! сервер сообщает, какую станцию выбрали, и отдаёт общий MP3-поток слушателю.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};

use crate::logf;
use crate::platform::now_ms;

pub type Chunk = Arc<Vec<u8>>;
pub type StatusFn = Box<dyn Fn() -> Pin<Box<dyn Future<Output = String> + Send>> + Send + Sync>;
pub type KeyFn = Box<dyn Fn(String) + Send + Sync>;

struct Client {
    tx: mpsc::Sender<Chunk>,
    close: Arc<Notify>,
}

pub struct StreamServer {
    pub port: u16,
    clients: Mutex<HashMap<u64, Client>>,
    /// Запись эфира (/monitor): получает тот же MP3, но не считается слушателем и не вытесняет игру.
    monitors: Mutex<HashMap<u64, mpsc::Sender<Chunk>>>,
    next_id: AtomicU64,
    backlog: Mutex<(VecDeque<Chunk>, usize)>,
    last_disconnect: AtomicI64,
    pub on_connected: Mutex<Option<KeyFn>>,
    pub on_disconnected: Mutex<Option<KeyFn>>,
    pub status: Mutex<Option<Arc<StatusFn>>>,
    /// /host/test — проверить голос ИИ-ведущего.
    pub host_test: Mutex<Option<Box<dyn Fn() -> String + Send + Sync>>>,
}

impl StreamServer {
    pub fn new(port: u16) -> Arc<Self> {
        Arc::new(Self {
            port,
            clients: Mutex::new(HashMap::new()),
            monitors: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            backlog: Mutex::new((VecDeque::new(), 0)),
            last_disconnect: AtomicI64::new(-100_000),
            on_connected: Mutex::new(None),
            on_disconnected: Mutex::new(None),
            status: Mutex::new(None),
            host_test: Mutex::new(None),
        })
    }

    pub fn listener_count(&self) -> usize {
        self.clients.lock().unwrap().len()
    }

    /// Занять порт (синхронно, чтобы сразу узнать об ошибке) и начать принимать подключения.
    pub fn start(self: &Arc<Self>, rt: &tokio::runtime::Handle) -> std::io::Result<()> {
        let std_listener = std::net::TcpListener::bind(("127.0.0.1", self.port))?;
        std_listener.set_nonblocking(true)?;
        let me = self.clone();
        rt.spawn(async move {
            let Ok(listener) = TcpListener::from_std(std_listener) else { return };
            loop {
                let Ok((tcp, _)) = listener.accept().await else { continue };
                let me2 = me.clone();
                tokio::spawn(async move { me2.handle(tcp).await });
            }
        });
        Ok(())
    }

    /// Раздать кусок MP3 всем слушателям (вызывается из потока кодера).
    pub fn broadcast(&self, chunk: Chunk) {
        {
            let mut b = self.backlog.lock().unwrap();
            b.1 += chunk.len();
            b.0.push_back(chunk.clone());
            while b.1 > 24_000 {
                // ≈0,6 с при 320 кбит/с
                match b.0.pop_front() {
                    Some(old) => b.1 -= old.len(),
                    None => break,
                }
            }
        }
        for c in self.clients.lock().unwrap().values() {
            if c.tx.try_send(chunk.clone()).is_err() {
                c.close.notify_one(); // слушатель завис — отключаем, игра переподключится
            }
        }
        // Запись не должна тормозить эфир: отстающая запись просто отключается.
        self.monitors.lock().unwrap().retain(|_, tx| tx.try_send(chunk.clone()).is_ok());
    }

    pub fn clear_backlog(&self) {
        let mut b = self.backlog.lock().unwrap();
        b.0.clear();
        b.1 = 0;
    }

    /// Отдать эфир для записи (curl http://127.0.0.1:PORT/monitor -o air.mp3). В отличие от
    /// /station/… не переключает станцию, не вытесняет игру и не держит эфир включённым.
    async fn monitor(&self, tcp: TcpStream) {
        let headers = "HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\nCache-Control: no-cache, no-store\r\nConnection: close\r\n\r\n";
        let (mut rd, mut wr) = tcp.into_split();
        if wr.write_all(headers.as_bytes()).await.is_err() {
            return;
        }
        let (tx, mut rx) = mpsc::channel::<Chunk>(400);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.monitors.lock().unwrap().insert(id, tx);
        logf!("monitor: recording started");
        tokio::select! {
            _ = async {
                while let Some(c) = rx.recv().await {
                    if wr.write_all(&c).await.is_err() { break; }
                }
            } => {}
            _ = async {
                let mut b = [0u8; 256];
                loop {
                    match rd.read(&mut b).await { Ok(0) | Err(_) => break, _ => {} }
                }
            } => {}
        }
        self.monitors.lock().unwrap().remove(&id);
        logf!("monitor: recording stopped");
    }

    async fn handle(self: Arc<Self>, mut tcp: TcpStream) {
        let _ = tcp.set_nodelay(true);
        let Ok(Ok((method, path))) = tokio::time::timeout(std::time::Duration::from_secs(5), read_request(&mut tcp)).await else {
            return;
        };
        let lower = path.to_ascii_lowercase();

        if lower.starts_with("/status") {
            let provider = self.status.lock().unwrap().clone();
            let json = match provider {
                Some(p) => p().await,
                None => "{}".to_string(),
            };
            let head = format!(
                "HTTP/1.0 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                json.len()
            );
            let _ = tcp.write_all(head.as_bytes()).await;
            let _ = tcp.write_all(json.as_bytes()).await;
            return;
        }

        if lower.starts_with("/host/test") {
            let body = self.host_test.lock().unwrap().as_ref().map(|f| f()).unwrap_or_default() + "\n";
            let head = format!(
                "HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = tcp.write_all(head.as_bytes()).await;
            let _ = tcp.write_all(body.as_bytes()).await;
            return;
        }

        if lower.starts_with("/monitor") {
            self.monitor(tcp).await;
            return;
        }

        if !lower.starts_with("/station/") {
            let body = "ETS2 Spotify Radio работает. Станции: /station/<key>\n";
            let head = format!(
                "HTTP/1.0 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = tcp.write_all(head.as_bytes()).await;
            if method != "HEAD" {
                let _ = tcp.write_all(body.as_bytes()).await;
            }
            return;
        }

        let mut key = percent_decode(&path["/station/".len()..]);
        if let Some(q) = key.find(['?', '#']) {
            key.truncate(q);
        }
        if key.to_ascii_lowercase().ends_with(".mp3") {
            key.truncate(key.len() - 4);
        }

        let headers = "HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\nicy-name: ETS2 Spotify Radio\r\nicy-pub: 0\r\n\
                       Cache-Control: no-cache, no-store\r\nConnection: close\r\n\r\n";
        if tcp.write_all(headers.as_bytes()).await.is_err() || method == "HEAD" {
            return;
        }

        let (tx, mut rx) = mpsc::channel::<Chunk>(400);
        let close = Arc::new(Notify::new());
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut clients = self.clients.lock().unwrap();
            // Хвост эфира (≈0,6 с) ускоряет старт для нового слушателя. Но если игра просто переподключилась
            // (или открыла второй поток), этот кусок она уже проиграла — повтор звучит как «двоится».
            let reconnect = !clients.is_empty() || now_ms() - self.last_disconnect.load(Ordering::Relaxed) < 5000;
            if !reconnect {
                for b in self.backlog.lock().unwrap().0.iter() {
                    let _ = tx.try_send(b.clone());
                }
            }
            logf!("{}", if reconnect { "stream: reconnect, backlog skipped" } else { "stream: new listener, backlog sent" });
            // Игре нужен один поток. Если она открыла новый, не закрыв старый, два потока звучат
            // одновременно со сдвигом — «двоится». Новое соединение вытесняет старые.
            for old in clients.values() {
                logf!("second stream from the game — closing the older one");
                old.close.notify_one();
            }
            clients.insert(id, Client { tx, close: close.clone() });
        }
        if let Some(f) = self.on_connected.lock().unwrap().as_ref() {
            f(key.clone());
        }

        let (mut rd, mut wr) = tcp.into_split();
        tokio::select! {
            _ = async {
                while let Some(c) = rx.recv().await {
                    if wr.write_all(&c).await.is_err() { break; }
                }
            } => {}
            // Отдельное чтение: так узнаём, что игра закрыла соединение, даже если данных нет.
            _ = async {
                let mut b = [0u8; 256];
                loop {
                    match rd.read(&mut b).await { Ok(0) | Err(_) => break, _ => {} }
                }
            } => {}
            _ = close.notified() => {}
        }

        self.clients.lock().unwrap().remove(&id);
        self.last_disconnect.store(now_ms(), Ordering::Relaxed);
        if let Some(f) = self.on_disconnected.lock().unwrap().as_ref() {
            f(key);
        }
    }
}

async fn read_request(tcp: &mut TcpStream) -> std::io::Result<(String, String)> {
    let mut buf = vec![0u8; 8192];
    let mut total = 0;
    while total < buf.len() {
        let n = tcp.read(&mut buf[total..]).await?;
        if n == 0 {
            break;
        }
        total += n;
        if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf[..total]);
    let first = text.split("\r\n").next().unwrap_or("");
    let mut parts = first.split(' ');
    match (parts.next(), parts.next()) {
        (Some(m), Some(p)) => Ok((m.to_ascii_uppercase(), p.to_string())),
        _ => Err(std::io::Error::other("bad request")),
    }
}

pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for &c in s.as_bytes() {
        if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'~') {
            out.push(c as char);
        } else {
            out.push_str(&format!("%{c:02X}"));
        }
    }
    out
}
