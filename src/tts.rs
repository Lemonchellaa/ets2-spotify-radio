//! Голос ведущего: нейроголоса Microsoft (те же, что у «Прочесть вслух» в Edge).
//! Фраза отправляется по WebSocket, приходит MP3 24 кГц; готовый звук кешируется на диске,
//! так что каждая фраза скачивается один раз, а потом звучит и без интернета.
//! Сервис неофициальный и иногда обрывает соединение — поэтому несколько попыток с паузами.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

const TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
const WSS: &str = "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1";
const GEC_VERSION: &str = "2-143.0.3650.96";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0";
const ORIGIN: &str = "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold";
/// Сервис часто рвёт соединение (замер: проходит 2–4 запроса из 10), поэтому попыток много.
const ATTEMPTS: u64 = 15;
const FORMAT: &str = "audio-24khz-48kbitrate-mono-mp3";

pub const VOICES: &[(&str, &str)] = &[("ru-RU-SvetlanaNeural", "Светлана"), ("ru-RU-DmitryNeural", "Дмитрий")];

/// Английские слова, которые русский голос читает по буквам латиницы, — заменяем русской записью.
const SAY_AS: &[(&str, &str)] = &[
    ("Spotify Live", "Спотифай Лайв"),
    ("Spotify", "Спотифай"),
    ("Spotifast", "Спотифаст"),
    ("Euro Truck Simulator", "Евро Трак Симулятор"),
    ("ETS2", "Е Тэ Эс два"),
    ("Live", "Лайв"),
];

pub fn prepare(text: &str) -> String {
    let mut s = text.to_string();
    for (from, to) in SAY_AS {
        s = s.replace(from, to);
    }
    s
}

fn cache_dir() -> PathBuf {
    crate::config::config_dir().join("voice")
}

/// Озвучить текст: моно PCM 16 бит и частота дискретизации.
pub async fn speak(text: &str, voice: &str) -> anyhow::Result<(Vec<i16>, u32)> {
    let text = prepare(text);
    let key = hex(&Sha256::digest(format!("{voice}\n{text}").as_bytes()));
    let path = cache_dir().join(format!("{}.mp3", &key[..32]));
    let mp3 = match tokio::fs::read(&path).await {
        Ok(b) if !b.is_empty() => b,
        _ => {
            let mut last = anyhow!("нет попыток");
            let mut got = None;
            for attempt in 0..ATTEMPTS {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis((700 + 300 * attempt).min(3000))).await;
                }
                match tokio::time::timeout(Duration::from_secs(30), synthesize(&text, voice)).await {
                    Ok(Ok(b)) => {
                        got = Some(b);
                        break;
                    }
                    Ok(Err(e)) => last = e,
                    Err(_) => last = anyhow!("нет ответа 30 с"),
                }
            }
            let b = got.ok_or(last)?;
            let _ = tokio::fs::create_dir_all(cache_dir()).await;
            let _ = tokio::fs::write(&path, &b).await;
            b
        }
    };
    tokio::task::spawn_blocking(move || decode_mp3(&mp3)).await?
}

async fn synthesize(text: &str, voice: &str) -> anyhow::Result<Vec<u8>> {
    let url = format!(
        "{WSS}?TrustedClientToken={TOKEN}&Sec-MS-GEC={}&Sec-MS-GEC-Version={GEC_VERSION}&ConnectionId={}",
        sec_ms_gec(),
        random_hex(16)
    );
    let mut req = url.into_client_request()?;
    let h = req.headers_mut();
    h.insert("User-Agent", HeaderValue::from_static(USER_AGENT));
    h.insert("Origin", HeaderValue::from_static(ORIGIN));
    h.insert("Pragma", HeaderValue::from_static("no-cache"));
    h.insert("Cache-Control", HeaderValue::from_static("no-cache"));
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.context("соединение с голосовым сервисом")?;

    let config = format!(
        "Content-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n\
         {{\"context\":{{\"synthesis\":{{\"audio\":{{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"false\",\"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"{FORMAT}\"}}}}}}}}"
    );
    ws.send(Message::text(config)).await?;
    let request_id = random_hex(16);
    let ssml = format!(
        "<speak version=\"1.0\" xmlns=\"http://www.w3.org/2001/10/synthesis\" xmlns:mstts=\"https://www.w3.org/2001/mstts\" xml:lang=\"ru-RU\">\
         <voice name=\"{voice}\"><prosody pitch=\"+0Hz\" rate=\"+0%\" volume=\"+0%\">{}</prosody></voice></speak>",
        xml_escape(text)
    );
    ws.send(Message::text(format!(
        "X-RequestId:{request_id}\r\nContent-Type:application/ssml+xml\r\nPath:ssml\r\n\r\n{ssml}"
    )))
    .await?;

    let mut audio = Vec::new();
    while let Some(msg) = ws.next().await {
        match msg? {
            Message::Text(t) => {
                if t.contains("Path:turn.end") {
                    let _ = ws.close(None).await;
                    if audio.is_empty() {
                        bail!("сервис не прислал звук");
                    }
                    return Ok(audio);
                }
            }
            Message::Binary(b) => {
                // 2 байта длины заголовков (big-endian), заголовки, затем MP3.
                if b.len() < 2 {
                    continue;
                }
                let hlen = u16::from_be_bytes([b[0], b[1]]) as usize;
                if b.len() < 2 + hlen {
                    continue;
                }
                let headers = String::from_utf8_lossy(&b[2..2 + hlen]);
                if headers.contains("Path:audio") {
                    audio.extend_from_slice(&b[2 + hlen..]);
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    bail!("сервис закрыл соединение, не договорив")
}

/// Токен Sec-MS-GEC v2: «<CS64>-<SHA-256>» от строки копирайта Edge и v1-входа (такты Windows, округлённые до 5 минут, + токен).
fn sec_ms_gec() -> String {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let ticks = unix + 11_644_473_600;
    let rounded = ticks - ticks % 300;
    gec_hash(&format!("{}{TOKEN}", rounded as u128 * 10_000_000))
}

fn gec_hash(ticks_and_token: &str) -> String {
    let message = format!("Copyright (C) Microsoft Corporation. All rights reserved.{ticks_and_token}").into_bytes();
    let digest = Sha256::digest(&message);
    let checksum = cs64(&message, &digest);
    format!("{}-{}", hex(&checksum).to_uppercase(), hex(&digest).to_uppercase())
}

fn swap(v: u32) -> u32 {
    v.rotate_left(16)
}

fn swap_term(word: u32, key: u32, m: [u32; 3]) -> u32 {
    let sum = word.wrapping_mul(key).wrapping_add(swap(word).wrapping_mul(m[0]));
    let product = swap(sum).wrapping_mul(m[1]);
    swap(product).wrapping_mul(m[2]).wrapping_add(product)
}

fn swap_mul(mut v: u32, m: [u32; 4]) -> u32 {
    for k in m {
        v = swap(v).wrapping_mul(k);
    }
    v
}

fn cs64(message: &[u8], digest: &[u8]) -> [u8; 8] {
    const SWAP1: [u32; 3] = [0xEF0569FB, 0x76F50F34, 0xC3EFEA97];
    const SWAP2: [u32; 3] = [0xC31713DB, 0x1881CE3C, 0x35BD1EC9];
    const MIX1: [u32; 4] = [0xCF98B111, 0x87085B9F, 0x12CEB96D, 0x257E1D83];
    const MIX2: [u32; 4] = [0xA27416F5, 0xD38396FF, 0x7C932B89, 0xBFA49F69];
    let k1 = u32::from_le_bytes(digest[0..4].try_into().unwrap()) | 1;
    let k2 = u32::from_le_bytes(digest[4..8].try_into().unwrap()) | 1;
    let mut padded = message.to_vec();
    padded.resize(message.len().div_ceil(8) * 8, 0);
    let (mut swap_sum, mut last_swap, mut mix, mut mix_sum) = (0u32, 0u32, 0u32, 0u32);
    for c in padded.chunks_exact(8) {
        let w1 = u32::from_le_bytes(c[0..4].try_into().unwrap());
        let w2 = u32::from_le_bytes(c[4..8].try_into().unwrap());
        let first = swap_term(w1, k1, SWAP1);
        last_swap = swap_term(w2, k2, SWAP2);
        swap_sum = swap_sum.wrapping_add(first).wrapping_add(last_swap);
        mix = swap_mul(mix.wrapping_add(w1).wrapping_mul(k1), MIX1);
        mix_sum = mix_sum.wrapping_add(mix);
        mix = swap_mul(mix.wrapping_add(w2).wrapping_mul(k2), MIX2);
        mix_sum = mix_sum.wrapping_add(mix);
    }
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&(last_swap ^ mix).to_le_bytes());
    out[4..].copy_from_slice(&(swap_sum ^ mix_sum).to_le_bytes());
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    let _ = getrandom::fill(&mut b);
    hex(&b)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// MP3 → моно PCM 16 бит.
pub fn decode_mp3(data: &[u8]) -> anyhow::Result<(Vec<i16>, u32)> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(data.to_vec())), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let probed = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())?;
    let mut format = probed.format;
    let track = format.default_track().ok_or_else(|| anyhow!("в MP3 нет дорожки"))?;
    let track_id = track.id;
    let rate = track.codec_params.sample_rate.unwrap_or(24_000);
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut out = Vec::new();
    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != track_id {
            continue;
        }
        let Ok(buf) = decoder.decode(&packet) else { continue };
        let spec = *buf.spec();
        let ch = spec.channels.count().max(1);
        let mut sb = SampleBuffer::<i16>::new(buf.capacity() as u64, spec);
        sb.copy_interleaved_ref(buf);
        out.extend(sb.samples().chunks(ch).map(|f| f[0]));
    }
    if out.is_empty() {
        bail!("MP3 не раскодировался");
    }
    Ok((out, rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Совпадение с эталонной реализацией msedge-tts (SecMsGec.js) на фиксированном входе.
    #[test]
    fn gec_matches_reference() {
        let got = gec_hash("133800000000000000006A5AA1D4EAFF4E9FB37E23D68491D6F4");
        assert_eq!(got, include_str!("../tools/gec_reference.txt").trim());
    }

    #[test]
    fn english_is_said_in_russian() {
        assert_eq!(prepare("Это Spotify Live!"), "Это Спотифай Лайв!");
    }

    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn speaks_russian() {
        let (pcm, rate) = speak("Проверка связи.", "ru-RU-SvetlanaNeural").await.unwrap();
        assert_eq!(rate, 24_000);
        assert!(pcm.len() > rate as usize / 2);
    }
}

#[cfg(test)]
mod probe {
    /// Сколько прямых запросов из десяти проходит (без кеша и повторов).
    #[tokio::test]
    #[ignore = "ходит в сеть"]
    async fn success_rate() {
        let mut ok = 0;
        for i in 0..10 {
            let r = super::synthesize(&format!("Проверка номер {i}."), "ru-RU-SvetlanaNeural").await;
            println!("{i}: {}", match &r { Ok(b) => format!("ok {} bytes", b.len()), Err(e) => format!("{e:#}") });
            ok += r.is_ok() as u32;
            tokio::time::sleep(std::time::Duration::from_secs(std::env::var("PROBE_GAP").ok().and_then(|v| v.parse().ok()).unwrap_or(1))).await;
        }
        println!("success {ok}/10");
    }
}
