//! Проверка обновлений: последний выпуск на GitHub и сравнение с текущей версией.
//!
//! Сам запрос делает интерфейс (GTK — libsoup, macOS — URLSession), ядро только
//! даёт адрес и разбирает ответ. Ошибки сети пользователю не показываются: уведомление
//! появляется, только если найдена версия новее текущей.
//!
//! Статистика использования: запрос идёт на свой адрес (`ENDPOINT`, воркер из
//! `packaging/stats`), и раз в неделю к нему добавляются версия, система, архитектура,
//! тип пакета и «возраст» установки. Идентификатора установки нет: число установок за
//! неделю — это число таких запросов. Свой адрес не ответил — спрашивается GitHub.
use crate::paths;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// Последний выпуск (без черновиков и pre-release).
pub const RELEASES_API: &str = "https://api.github.com/repos/EvilX/geo-photo-library/releases/latest";
/// Свой адрес проверки обновлений со счётчиком установок (без `/` в конце);
/// пусто — спрашивать сразу GitHub, статистики нет.
pub const ENDPOINT: &str = "https://geo-photo-library.leonidnasedkin.workers.dev";
/// Отладка: другой адрес вместо `ENDPOINT` (например, `wrangler dev`).
pub const ENDPOINT_ENV: &str = "GEO_PHOTO_LIBRARY_UPDATE_URL";
/// Тип пакета — задаётся при сборке скриптами `packaging/` и `macos/`.
pub const PACKAGE: &str = match option_env!("GEO_PHOTO_LIBRARY_PACKAGE") {
    Some(p) => p,
    None => "source",
};
/// Сайт программы: ссылка из уведомления о новой версии.
pub const SITE_URL: &str = "https://evilx.github.io/geo-photo-library/";
/// Текущая версия.
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// Отладка: версия «последнего выпуска» без запроса к GitHub.
pub const DEBUG_ENV: &str = "GEO_PHOTO_LIBRARY_UPDATE";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

/// Версия последнего выпуска из ответа GitHub, без префикса `v`.
pub fn parse_latest(json: &[u8]) -> Result<String> {
    let r: Release = serde_json::from_slice(json).context("ответ GitHub")?;
    Ok(r.tag_name.trim().trim_start_matches(['v', 'V']).to_owned())
}

/// Части версии `1.3.5` → `[1, 3, 5]`; `None` — не версия.
fn parts(v: &str) -> Option<Vec<u64>> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    if v.is_empty() {
        return None;
    }
    v.split('.').map(|p| p.parse().ok()).collect()
}

/// `latest` новее `current`; недостающие части — нули (`1.4` == `1.4.0`).
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parts(latest), parts(current)) else { return false };
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

/// Версия из ответа GitHub, если она новее текущей.
pub fn newer_than_current(json: &[u8]) -> Option<String> {
    match parse_latest(json) {
        Ok(v) => is_newer(&v, CURRENT).then_some(v),
        Err(e) => {
            eprintln!("Проверка обновлений: {e:#}");
            None
        }
    }
}

/// Подменённая для отладки версия выпуска (`GEO_PHOTO_LIBRARY_UPDATE`): `Some(None)` —
/// подмена задана, но версия не новее; `None` — подмены нет, нужен запрос.
pub fn debug_override() -> Option<Option<String>> {
    let v = std::env::var(DEBUG_ENV).ok().filter(|v| !v.is_empty())?;
    Some(is_newer(&v, CURRENT).then(|| v.trim().trim_start_matches(['v', 'V']).to_owned()))
}

/// Когда статистика отправлялась: номера недель (0 — ещё ни разу).
#[derive(Default, Serialize, Deserialize)]
struct Usage {
    /// Неделя первого запроса — по ней считается «возраст» установки.
    #[serde(default)]
    first_week: u64,
    /// Неделя последнего учтённого запроса.
    #[serde(default)]
    last_week: u64,
}

impl Usage {
    fn load() -> Self {
        std::fs::read_to_string(paths::usage_file()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }

    fn save(&self) -> Result<()> {
        let path = paths::usage_file();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, toml::to_string(self)?)?;
        Ok(())
    }
}

/// Номер недели (с понедельника, UTC) для времени Unix в секундах.
fn week(secs: u64) -> u64 {
    // 1 января 1970 года — четверг.
    (secs / 86_400 + 3) / 7
}

fn this_week() -> u64 {
    week(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()))
}

/// «Возраст» установки: 1 — первая неделя, 2 — до месяца, 3 — до полугода, 4 — старше.
fn age(first_week: u64, now: u64) -> u8 {
    match now.saturating_sub(first_week) {
        0 => 1,
        1..=4 => 2,
        5..=26 => 3,
        _ => 4,
    }
}

/// Параметры учитываемого запроса; `None` — на этой неделе он уже был.
fn ping_query(usage: &Usage, now: u64) -> Option<String> {
    if usage.last_week == now {
        return None;
    }
    let first = if usage.first_week == 0 { now } else { usage.first_week };
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    Some(format!("?v={CURRENT}&os={os}&arch={arch}&pkg={PACKAGE}&age={}", age(first, now)))
}

fn endpoint() -> Option<String> {
    let e = std::env::var(ENDPOINT_ENV).ok().filter(|e| !e.is_empty()).unwrap_or_else(|| ENDPOINT.to_owned());
    (!e.is_empty()).then(|| e.trim_end_matches('/').to_owned())
}

/// Адрес запроса о последнем выпуске. `stats` — статистика разрешена в настройках:
/// тогда первый запрос недели несёт параметры установки.
pub fn check_url(stats: bool) -> String {
    let Some(base) = endpoint() else { return RELEASES_API.to_owned() };
    let query = if stats { ping_query(&Usage::load(), this_week()) } else { None };
    format!("{base}/v1/latest{}", query.unwrap_or_default())
}

/// Запрос по адресу из `check_url` получил ответ: если он нёс статистику, до следующей
/// недели она не отправляется.
pub fn sent(url: &str) {
    if !url.contains("?v=") {
        return;
    }
    let mut usage = Usage::load();
    let now = this_week();
    if usage.first_week == 0 {
        usage.first_week = now;
    }
    usage.last_week = now;
    if let Err(e) = usage.save() {
        eprintln!("Статистика использования: {e:#}");
    }
}

/// Куда обратиться, если адрес из `check_url` не ответил: GitHub (если это был не он).
pub fn fallback(url: &str) -> Option<&'static str> {
    (url != RELEASES_API).then_some(RELEASES_API)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weeks() {
        // 1970-01-05 — первый понедельник.
        assert_eq!(week(3 * 86_400), 0);
        assert_eq!(week(4 * 86_400), 1);
        assert_eq!(week(11 * 86_400 - 1), 1);
        assert_eq!(week(11 * 86_400), 2);
        assert_eq!((age(10, 10), age(10, 11), age(10, 14), age(10, 15), age(10, 36), age(10, 37)), (1, 2, 2, 3, 3, 4));
        // Часы перевели назад — не паника, «первая неделя».
        assert_eq!(age(10, 9), 1);
    }

    #[test]
    fn ping() {
        let q = ping_query(&Usage::default(), 100).unwrap();
        assert!(q.starts_with(&format!("?v={CURRENT}&os=")), "{q}");
        assert!(q.ends_with(&format!("&pkg={PACKAGE}&age=1")), "{q}");
        // На этой неделе уже отправляли — параметров нет; на следующей — снова.
        assert!(ping_query(&Usage { first_week: 90, last_week: 100 }, 100).is_none());
        assert!(ping_query(&Usage { first_week: 90, last_week: 100 }, 101).unwrap().ends_with("&age=3"));
        assert_eq!(fallback(RELEASES_API), None);
        assert_eq!(fallback("https://example.org/v1/latest"), Some(RELEASES_API));
    }

    #[test]
    fn parse() {
        let json = br#"{"tag_name": "v1.4", "name": "1.4", "draft": false}"#;
        assert_eq!(parse_latest(json).unwrap(), "1.4");
        assert_eq!(parse_latest(br#"{"tag_name": "2.0.1"}"#).unwrap(), "2.0.1");
        assert!(parse_latest(b"not json").is_err());
        assert!(parse_latest(br#"{"message": "Not Found"}"#).is_err());
    }

    #[test]
    fn compare() {
        assert!(is_newer("1.4", "1.3.5"));
        assert!(is_newer("1.3.6", "1.3.5"));
        assert!(is_newer("v2", "1.9.9"));
        assert!(is_newer("1.10", "1.9.0"));
        assert!(!is_newer("1.4", "1.4.0"));
        assert!(!is_newer("1.4.0", "1.4"));
        assert!(!is_newer("1.3", "1.3.5"));
        assert!(!is_newer("garbage", "1.0.0"));
        assert!(!is_newer("1.4-beta", "1.0.0"));
        assert!(!is_newer("", "1.0.0"));
    }

    #[test]
    fn current() {
        let newer = format!(r#"{{"tag_name": "v{}"}}"#, "999.0");
        assert_eq!(newer_than_current(newer.as_bytes()).as_deref(), Some("999.0"));
        let same = format!(r#"{{"tag_name": "v{CURRENT}"}}"#);
        assert_eq!(newer_than_current(same.as_bytes()), None);
    }
}
