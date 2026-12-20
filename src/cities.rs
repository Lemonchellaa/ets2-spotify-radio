//! Города карты ETS2 (координаты из файлов игры, tools/gen_cities.mjs) и факты о них для ведущего.

use std::collections::HashMap;
use std::sync::OnceLock;

pub struct City {
    pub token: String,
    pub country: String,
    pub x: f64,
    pub z: f64,
    /// Зоны города: угол x, z, ширина, высота.
    areas: Vec<[f64; 4]>,
}

pub struct Info {
    /// «город Берлин», «посёлок Сиво» — стоит в фразах после предлогов, поэтому без склонения.
    pub place: String,
    pub facts: Vec<String>,
}

const CITIES_TSV: &str = include_str!("data/cities.tsv");
const FACTS: &str = include_str!("data/facts_ru.txt");

/// Запас вокруг зоны города: въезд объявляется чуть раньше таблички.
const MARGIN: f64 = 250.0;

fn cities() -> &'static Vec<City> {
    static C: OnceLock<Vec<City>> = OnceLock::new();
    C.get_or_init(|| {
        CITIES_TSV
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .filter_map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let areas = f.get(4)?
                    .split(';')
                    .filter_map(|a| {
                        let v: Vec<f64> = a.split(',').filter_map(|n| n.parse().ok()).collect();
                        (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
                    })
                    .collect();
                Some(City { token: f[0].into(), country: f[1].into(), x: f[2].parse().ok()?, z: f[3].parse().ok()?, areas })
            })
            .collect()
    })
}

fn infos() -> &'static HashMap<String, Info> {
    static I: OnceLock<HashMap<String, Info>> = OnceLock::new();
    I.get_or_init(|| {
        FACTS
            .lines()
            .filter(|l| !l.starts_with('#') && l.contains('|'))
            .filter_map(|l| {
                let mut f = l.split('|').map(str::trim);
                let token = f.next()?.to_string();
                let place = f.next()?.to_string();
                let facts = f.filter(|s| !s.is_empty()).map(String::from).collect();
                Some((token, Info { place, facts }))
            })
            .collect()
    })
}

impl City {
    /// Точка внутри города. Зону считаем щедро: и от угла, и от центра — так надёжнее при любом
    /// толковании координат зоны в файлах карты.
    fn contains(&self, x: f64, z: f64) -> bool {
        self.areas.iter().any(|&[ax, az, w, h]| {
            x >= ax - w / 2.0 - MARGIN && x <= ax + w + MARGIN && z >= az - h / 2.0 - MARGIN && z <= az + h + MARGIN
        })
    }

    fn distance(&self, x: f64, z: f64) -> f64 {
        ((self.x - x).powi(2) + (self.z - z).powi(2)).sqrt()
    }

    pub fn info(&self) -> Option<&'static Info> {
        infos().get(&self.token)
    }
}

/// Город, в котором сейчас грузовик (из тех, о ком есть что рассказать).
pub fn city_at(x: f64, z: f64) -> Option<&'static City> {
    cities()
        .iter()
        .filter(|c| c.contains(x, z) && c.info().is_some())
        .min_by(|a, b| a.distance(x, z).total_cmp(&b.distance(x, z)))
}

/// Ближайший город с фактами и расстояние до него в метрах игры.
pub fn nearest(x: f64, z: f64) -> Option<(&'static City, f64)> {
    cities()
        .iter()
        .filter(|c| c.info().is_some())
        .map(|c| (c, c.distance(x, z)))
        .min_by(|a, b| a.1.total_cmp(&b.1))
}

pub fn country_ru(token: &str) -> &'static str {
    match token {
        "uk" => "Великобритания",
        "netherlands" => "Нидерланды",
        "belgium" => "Бельгия",
        "germany" => "Германия",
        "switzerland" => "Швейцария",
        "slovakia" => "Словакия",
        "czech" => "Чехия",
        "france" => "Франция",
        "austria" => "Австрия",
        "luxembourg" => "Люксембург",
        "italy" => "Италия",
        "poland" => "Польша",
        "romania" => "Румыния",
        "bulgaria" => "Болгария",
        "turkey" => "Турция",
        "slovenia" => "Словения",
        "croatia" => "Хорватия",
        "bosnia" => "Босния и Герцеговина",
        "serbia" => "Сербия",
        "kosovo" => "Косово",
        "montenegro" => "Черногория",
        "albania" => "Албания",
        "macedonia" => "Северная Македония",
        "russia" => "Россия",
        "lithuania" => "Литва",
        "latvia" => "Латвия",
        "estonia" => "Эстония",
        "finland" => "Финляндия",
        "hungary" => "Венгрия",
        "greece" => "Греция",
        "spain" => "Испания",
        "portugal" => "Португалия",
        "denmark" => "Дания",
        "sweden" => "Швеция",
        "norway" => "Норвегия",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_loads() {
        assert!(cities().len() > 300);
        let berlin = cities().iter().find(|c| c.token == "berlin").unwrap();
        assert_eq!(berlin.country, "germany");
    }

    #[test]
    fn every_fact_line_matches_a_city() {
        for token in infos().keys() {
            assert!(cities().iter().any(|c| &c.token == token), "в фактах лишний город {token}");
        }
        for (token, info) in infos() {
            assert!(!info.facts.is_empty(), "у {token} нет фактов");
        }
    }

    #[test]
    fn berlin_center_is_in_berlin() {
        let b = cities().iter().find(|c| c.token == "berlin").unwrap();
        assert_eq!(city_at(b.x + 100.0, b.z + 100.0).map(|c| c.token.as_str()), Some("berlin"));
    }
}
