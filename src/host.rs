//! ИИ-ведущий Spotify Live: следит по телеметрии, в каком городе грузовик, и в эфире станции
//! «Spotify Live» рассказывает о нём факт — при въезде в город и изредка по дороге.
//! Голос подмешивается только в поток игры: в колонках компьютера его нет.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::cities;
use crate::logf;
use crate::service::Service;
use crate::telemetry;

/// Не чаще одной фразы за столько времени.
const MIN_GAP: Duration = Duration::from_secs(150);
/// Один и тот же город объявляем при въезде не чаще.
const CITY_REPEAT: Duration = Duration::from_secs(45 * 60);
/// Для фразы «по дороге» — город не дальше (метры игры).
const NEARBY: f64 = 25_000.0;

/// Проверка голоса: следующий опрос сразу скажет фразу о ближайшем городе.
static TEST: AtomicBool = AtomicBool::new(false);

/// Попросить ведущего сказать фразу сейчас. Возвращает, что мешает (или что всё готово).
pub fn request_test(s: &Service) -> String {
    let Some(pos) = telemetry::read() else {
        let why = telemetry::diag();
        return if why.contains("paused=1") || why.contains("мс назад") {
            "Игра на паузе или в меню — поезжай, и ведущий скажет фразу.".into()
        } else {
            format!("Нет телеметрии: игра не запущена или плагин ещё не загружен (нужен перезапуск игры). {why}")
        };
    };
    let near = cities::nearest(pos.x, pos.z)
        .and_then(|(c, d)| c.info().map(|i| format!("{} ({:.0} км)", i.place, d / 1000.0)))
        .unwrap_or_else(|| "—".into());
    if s.host_air().is_none() {
        return format!("Ближайший: {near}. Но ведущий молчит: включи в кабине Spotify Live (и ИИ-ведущего в настройках).");
    }
    TEST.store(true, Ordering::Relaxed);
    format!("Ведущий сейчас скажет о месте: {near}. Голос появится в эфире Spotify Live через несколько секунд.")
}

#[derive(Default)]
struct Memory {
    current: Option<String>,
    candidate: Option<(String, u32)>,
    announced: HashMap<String, Instant>,
    next_fact: HashMap<String, usize>,
    last_speech: Option<Instant>,
    phrase_n: usize,
}

pub fn start(svc: &Arc<Service>) {
    let w: Weak<Service> = Arc::downgrade(svc);
    svc.rt.spawn(async move {
        let mut mem = Memory::default();
        let started = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(s) = w.upgrade() else { break };
            if let Some(text) = mem.tick(&s, started) {
                let voice = s.cfg.lock().unwrap().host_voice.clone();
                logf!("host: {text}");
                let t0 = Instant::now();
                match crate::tts::speak(&text, &voice).await {
                    Ok((pcm, rate)) => match s.host_air() {
                        Some(b) => {
                            b.say(&crate::mp3::upsample_mono(&pcm, rate));
                            logf!("host: в эфире ({:.1} с речи, голос готов за {:.1} с)", pcm.len() as f32 / rate as f32, t0.elapsed().as_secs_f32());
                        }
                        None => logf!("host: пока готовили голос, Spotify Live выключили — фраза пропущена"),
                    },
                    Err(e) => logf!("host: голос недоступен: {e:#}"),
                }
            }
        }
    });
}

impl Memory {
    fn tick(&mut self, s: &Service, started: Instant) -> Option<String> {
        let pos = telemetry::read().filter(|p| !p.paused && p.age_ms < 5_000)?;
        let here = cities::city_at(pos.x, pos.z).map(|c| c.token.clone());

        // Въезд засчитываем, когда город держится два опроса подряд.
        let entered = match (&here, &self.candidate) {
            (Some(t), Some((c, n))) if t == c => {
                let n = n + 1;
                self.candidate = Some((t.clone(), n));
                (n == 2 && self.current.as_deref() != Some(t)).then(|| t.clone())
            }
            (Some(t), _) => {
                self.candidate = Some((t.clone(), 1));
                None
            }
            (None, _) => {
                self.candidate = None;
                self.current = None;
                None
            }
        };
        if let Some(t) = &entered {
            self.current = Some(t.clone());
        }

        let air = s.host_air()?; // ведущий говорит только в эфире Spotify Live
        if TEST.swap(false, Ordering::Relaxed) && !air.speaking() {
            let (city, _) = cities::nearest(pos.x, pos.z)?;
            let text = self.nearby_phrase(city)?;
            self.last_speech = Some(Instant::now());
            return Some(text);
        }
        if air.speaking() || self.last_speech.is_some_and(|t| t.elapsed() < MIN_GAP) {
            return None;
        }
        let interval = s.cfg.lock().unwrap().host_interval_min;
        let game_hour = (pos.game_time % 1440) / 60;

        if let Some(t) = entered {
            if self.announced.get(&t).is_some_and(|at| at.elapsed() < CITY_REPEAT) {
                return None;
            }
            let city = cities::city_at(pos.x, pos.z)?;
            let text = self.entry_phrase(city, game_hour)?;
            self.announced.insert(t, Instant::now());
            self.last_speech = Some(Instant::now());
            return Some(text);
        }

        // По дороге: раз в interval минут — о ближайшем городе.
        if interval == 0 || self.current.is_some() {
            return None;
        }
        let since = self.last_speech.map(|t| t.elapsed()).unwrap_or_else(|| started.elapsed());
        if since < Duration::from_secs(interval as u64 * 60) {
            return None;
        }
        let (city, dist) = cities::nearest(pos.x, pos.z)?;
        if dist > NEARBY {
            return None;
        }
        let text = self.nearby_phrase(city)?;
        self.last_speech = Some(Instant::now());
        Some(text)
    }

    fn fact(&mut self, city: &cities::City) -> Option<String> {
        let info = city.info()?;
        let i = self.next_fact.entry(city.token.clone()).or_insert(0);
        let f = info.facts.get(*i % info.facts.len())?.clone();
        *i += 1;
        Some(f)
    }

    fn entry_phrase(&mut self, city: &cities::City, hour: u32) -> Option<String> {
        let place = city.info()?.place.clone();
        let fact = self.fact(city)?;
        let greet = match hour {
            5..=11 => "Доброе утро!",
            12..=17 => "Добрый день!",
            18..=22 => "Добрый вечер!",
            _ => "Доброй ночи!",
        };
        self.phrase_n += 1;
        let intro = match self.phrase_n % 4 {
            0 => format!("{greet} Это Spotify Live, и мы въезжаем в {place}."),
            1 => format!("Добро пожаловать в {place}!"),
            2 => format!("Spotify Live на связи: за окном {place}."),
            _ => format!("Мы въезжаем в {place}, {}.", cities::country_ru(&city.country)),
        };
        Some(format!("{intro} {fact}"))
    }

    fn nearby_phrase(&mut self, city: &cities::City) -> Option<String> {
        let place = city.info()?.place.clone();
        let fact = self.fact(city)?;
        self.phrase_n += 1;
        let intro = match self.phrase_n % 3 {
            0 => format!("Пока едем — немного о местах вокруг. Неподалёку {place}."),
            1 => format!("Кстати, совсем рядом {place}."),
            _ => format!("Spotify Live в дороге. Где-то рядом {place}."),
        };
        Some(format!("{intro} {fact}"))
    }
}
