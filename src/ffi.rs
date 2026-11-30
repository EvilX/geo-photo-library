//! C-интерфейс ядра для нативного приложения macOS (Swift, см. `macos/`).
//! Заголовок с теми же объявлениями — `macos/Sources/CGeoPhotoCore/include/gpl.h`:
//! при изменении функций и структур править оба файла.
//!
//! Правила для вызывающей стороны:
//! - строки на входе — UTF-8 с завершающим нулём; `NULL` допустим там, где это указано;
//! - строку, которую вернула библиотека (`*mut c_char`), освобождать [`gpl_string_free`];
//! - списки и снимки карты освобождать своей функцией `*_free`; указатели внутрь них
//!   действительны до этого момента;
//! - функции не держат общего состояния (каждый запрос сам открывает БД), поэтому их
//!   можно вызывать из любого потока; тяжёлые (`gpl_scan`, запросы к БД) — не из главного;
//! - паника внутри ядра не выходит за границу C (это аварийно завершило бы приложение):
//!   функции, которые делают настоящую работу, ловят её ([`guarded`]) и сообщают как об ошибке.
#![allow(clippy::missing_safety_doc)]

use crate::{
    config::{snap_thumb_scale, Config, MapView, SortOrder},
    db::{DateCount, Day, Db, GeoFilter, Photo},
    geo, geotag, i18n, metadata, paths, scanner, thumbs, trace, update, video,
};
use image::RgbImage;
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    path::{Path, PathBuf},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};

unsafe fn str_arg<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    CStr::from_ptr(p).to_str().ok()
}

fn c_string(s: impl AsRef<str>) -> CString {
    // Нулевой байт внутри строки (в пути его быть не может) — обрезаем по нему.
    let bytes = s.as_ref().as_bytes();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    CString::new(&bytes[..end]).unwrap_or_default()
}

fn out_string(s: impl AsRef<str>) -> *mut c_char {
    c_string(s).into_raw()
}

/// Выполнить `f`, поймав панику: её текст — в stderr и в `on_panic`, который возвращает то же,
/// что функция возвращает при обычной ошибке. Паника в потоке rayon доходит сюда же —
/// rayon передаёт её вызвавшему потоку.
fn guarded<T>(what: &str, on_panic: impl FnOnce(String) -> T, f: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(payload) => {
            let text = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".to_owned());
            eprintln!("паника в {what}: {text}");
            on_panic(text)
        }
    }
}

unsafe fn set_err(err: *mut *mut c_char, e: &anyhow::Error) {
    if !err.is_null() {
        *err = out_string(format!("{e:#}"));
    }
}

#[no_mangle]
pub unsafe extern "C" fn gpl_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

/// Язык интерфейса (`ru`, `el-GR`…; неизвестный — английский). Вызвать один раз
/// при запуске, до остальных функций.
#[no_mangle]
pub unsafe extern "C" fn gpl_init(lang: *const c_char) {
    i18n::set_lang(str_arg(lang).unwrap_or("en"));
}

// ---------- Строки интерфейса ----------

/// Строка интерфейса по ключу — имени функции в `i18n.rs`; `NULL` для неизвестного ключа.
#[no_mangle]
pub unsafe extern "C" fn gpl_text(key: *const c_char) -> *mut c_char {
    let text = match str_arg(key).unwrap_or("") {
        "tab_dates" => i18n::tab_dates(),
        "tab_map" => i18n::tab_map(),
        "settings" => i18n::settings(),
        "app_summary" => i18n::app_summary(),
        "authors" => i18n::authors(),
        "rescan" => i18n::rescan(),
        "searching" => i18n::searching(),
        "stopping_scan" => i18n::stopping_scan(),
        "view" => i18n::view(),
        "browse" => i18n::browse(),
        "photo_folder" => i18n::photo_folder(),
        "folder_hint" => i18n::folder_hint(),
        "folder_missing" => i18n::folder_missing(),
        "no_photos" => i18n::no_photos(),
        "no_geotagged" => i18n::no_geotagged(),
        "show_in_finder" => i18n::show_in_finder(),
        "about" => i18n::about(),
        "copy" => i18n::copy(),
        "edit" => i18n::edit(),
        "delete" => i18n::delete(),
        "info" => i18n::info(),
        "show_on_map" => i18n::show_on_map(),
        "no_coordinates" => i18n::no_coordinates(),
        "ok" => i18n::ok(),
        "close" => i18n::close(),
        "select_photo" => i18n::select_photo(),
        "sort_newest" => i18n::sort_label(SortOrder::Newest),
        "sort_oldest" => i18n::sort_label(SortOrder::Oldest),
        "sort_tooltip" => i18n::sort_tooltip(),
        "geo_all" => i18n::geo_filter_label(GeoFilter::All),
        "geo_with" => i18n::geo_filter_label(GeoFilter::With),
        "geo_without" => i18n::geo_filter_label(GeoFilter::Without),
        "geo_video" => i18n::geo_filter_label(GeoFilter::Video),
        "geo_filter_tooltip" => i18n::geo_filter_tooltip(),
        "thumb_size_tooltip" => i18n::thumb_size_tooltip(),
        "thumbs_smaller" => i18n::thumbs_smaller(),
        "thumbs_larger" => i18n::thumbs_larger(),
        "photo_viewer" => i18n::photo_viewer(),
        "photo_editor" => i18n::photo_editor(),
        "automatic" => i18n::automatic(),
        "apps_hint" => i18n::apps_hint_mac(),
        "search_place" => i18n::search_place(),
        "place_not_found" => i18n::place_not_found(),
        "place_search_failed" => i18n::place_search_failed(),
        "my_location" => i18n::my_location(),
        "all_time" => i18n::all_time(),
        "select_all" => i18n::select_all(),
        "cancel" => i18n::cancel(),
        "save" => i18n::save(),
        "changes_in_progress" => i18n::changes_in_progress(),
        "move_to_trash" => i18n::move_to_trash(),
        "confirm_trash_detail" => i18n::confirm_trash_detail(),
        "filter_by_date" => i18n::filter_by_date(),
        "location_failed" => i18n::location_failed(),
        "location_unavailable" => i18n::location_unavailable(),
        "location_denied" => i18n::location_denied(),
        "location_purpose" => i18n::location_purpose(),
        "check_updates" => i18n::check_updates(),
        "usage_stats" => i18n::usage_stats(),
        "usage_stats_hint" => i18n::usage_stats_hint(),
        "edit_exif" => i18n::edit_exif(),
        "edit_exif_title" => i18n::edit_exif_title(),
        "exif_tab" => i18n::exif_tab(),
        "exif_hint" => i18n::exif_hint(),
        "exif_mixed" => i18n::exif_mixed(),
        "exif_search" => i18n::exif_search(),
        "exif_format_unsupported" => i18n::exif_format_unsupported(),
        "coordinates_title" => i18n::coordinates_title(),
        "latitude" => i18n::latitude(),
        "longitude" => i18n::longitude(),
        "coordinates_hint" => i18n::coordinates_hint(),
        "update" => i18n::update(),
        "confirm_update_coordinates" => i18n::confirm_update_coordinates(),
        "invalid_coordinates" => i18n::invalid_coordinates(),
        "open_site" => i18n::open_site(),
        _ => return ptr::null_mut(),
    };
    out_string(text)
}

#[no_mangle]
pub extern "C" fn gpl_text_photos(n: usize) -> *mut c_char {
    out_string(i18n::photos(n))
}

#[no_mangle]
pub extern "C" fn gpl_text_processing(done: usize, total: usize) -> *mut c_char {
    out_string(i18n::processing(done, total))
}

/// Ход перемещения фото в корзину и записи изменений в файлы — для строки состояния.
#[no_mangle]
pub extern "C" fn gpl_text_trashing(done: usize, total: usize) -> *mut c_char {
    out_string(i18n::trashing(done, total))
}

#[no_mangle]
pub extern "C" fn gpl_text_saving_progress(done: usize, total: usize) -> *mut c_char {
    out_string(i18n::saving_progress(done, total))
}

#[no_mangle]
pub extern "C" fn gpl_text_scan_summary(stats: GplScanStats) -> *mut c_char {
    out_string(i18n::scan_summary(stats.found, stats.added, stats.updated, stats.removed))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_scan_error(e: *const c_char) -> *mut c_char {
    out_string(i18n::scan_error(str_arg(e).unwrap_or("")))
}

#[no_mangle]
pub extern "C" fn gpl_text_in_map_area(visible: usize, total: usize) -> *mut c_char {
    out_string(i18n::in_map_area(visible, total))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_no_coordinates_detail(name: *const c_char) -> *mut c_char {
    out_string(i18n::no_coordinates_detail(str_arg(name).unwrap_or("")))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_trashed(name: *const c_char) -> *mut c_char {
    out_string(i18n::trashed(str_arg(name).unwrap_or("")))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_confirm_trash(subject: *const c_char) -> *mut c_char {
    out_string(i18n::confirm_trash(str_arg(subject).unwrap_or("")))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_trash_failed(name: *const c_char, e: *const c_char) -> *mut c_char {
    out_string(i18n::trash_failed(str_arg(name).unwrap_or(""), str_arg(e).unwrap_or("")))
}

#[no_mangle]
pub extern "C" fn gpl_text_save_count(n: usize) -> *mut c_char {
    out_string(i18n::save_count(n))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_confirm_update_coordinates_detail(name: *const c_char) -> *mut c_char {
    out_string(i18n::confirm_update_coordinates_detail(str_arg(name).unwrap_or("")))
}

#[no_mangle]
pub extern "C" fn gpl_text_confirm_save_changes(n: usize) -> *mut c_char {
    out_string(i18n::confirm_save_changes(n))
}

/// `tags` — имена изменённых тегов через перевод строки.
#[no_mangle]
pub unsafe extern "C" fn gpl_text_confirm_save_changes_detail(coords: bool, tags: *const c_char) -> *mut c_char {
    let tags: Vec<String> = str_arg(tags).unwrap_or("").lines().filter(|l| !l.is_empty()).map(str::to_owned).collect();
    out_string(i18n::confirm_save_changes_detail(coords, &tags))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_changes_saved(subject: *const c_char) -> *mut c_char {
    out_string(i18n::changes_saved(str_arg(subject).unwrap_or("")))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_changes_failed(name: *const c_char, e: *const c_char) -> *mut c_char {
    out_string(i18n::changes_failed(str_arg(name).unwrap_or(""), str_arg(e).unwrap_or("")))
}

/// Подпись узла дерева дат: год; месяц (`day == 0`); день.
#[no_mangle]
pub extern "C" fn gpl_text_date_label(year: i32, month: u32, day: u32) -> *mut c_char {
    out_string(match (valid_month(month), day) {
        (Some(m), 0) => i18n::month(m).to_string(),
        (Some(m), d) => i18n::day(m, d),
        _ => year.to_string(),
    })
}

/// Заголовок выбранного периода: «2023 год», «Март 2023», «8 марта 2023».
#[no_mangle]
pub extern "C" fn gpl_text_date_title(year: i32, month: u32, day: u32) -> *mut c_char {
    out_string(match (valid_month(month), day) {
        (Some(m), 0) => format!("{} {year}", i18n::month(m)),
        (Some(m), d) => i18n::full_day(year, m, d),
        _ => i18n::year(year),
    })
}

/// Названия месяцев берутся из таблицы по индексу — чужой номер не должен ронять приложение.
fn valid_month(m: u32) -> Option<u32> {
    (1..=12).contains(&m).then_some(m)
}

// ---------- Настройки ----------

/// Папка библиотеки из настроек; `NULL`, если не задана.
#[no_mangle]
pub extern "C" fn gpl_config_library_path() -> *mut c_char {
    match Config::load().library_path.as_deref().and_then(Path::to_str) {
        Some(p) => out_string(p),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn gpl_config_set_library_path(path: *const c_char, err: *mut *mut c_char) -> bool {
    let mut config = Config::load();
    config.library_path = str_arg(path).filter(|p| !p.is_empty()).map(PathBuf::from);
    save(&config, err)
}

/// Положение карты, сохранённое при выходе; `false` — его нет (показать все фото).
#[no_mangle]
pub unsafe extern "C" fn gpl_config_map_view(lat: *mut f64, lon: *mut f64, zoom: *mut f64) -> bool {
    let Some(view) = Config::load().map_view.and_then(MapView::valid) else { return false };
    *lat = view.lat;
    *lon = view.lon;
    *zoom = view.zoom;
    true
}

#[no_mangle]
pub unsafe extern "C" fn gpl_config_set_map_view(lat: f64, lon: f64, zoom: f64, err: *mut *mut c_char) -> bool {
    let Some(view) = (MapView { lat, lon, zoom }).valid() else { return false };
    let mut config = Config::load();
    config.map_view = Some(view);
    save(&config, err)
}

/// Сортировка фото в сетках: `true` — новые сверху.
#[no_mangle]
pub extern "C" fn gpl_config_newest_first() -> bool {
    Config::load().sort == SortOrder::Newest
}

#[no_mangle]
pub unsafe extern "C" fn gpl_config_set_newest_first(newest: bool, err: *mut *mut c_char) -> bool {
    let mut config = Config::load();
    config.sort = if newest { SortOrder::Newest } else { SortOrder::Oldest };
    save(&config, err)
}

/// Масштаб миниатюр в процентах, приведённый к допустимому диапазону и шагу.
#[no_mangle]
pub extern "C" fn gpl_config_thumb_scale() -> u32 {
    snap_thumb_scale(Config::load().thumb_scale as f64)
}

#[no_mangle]
pub unsafe extern "C" fn gpl_config_set_thumb_scale(percent: u32, err: *mut *mut c_char) -> bool {
    let mut config = Config::load();
    config.thumb_scale = snap_thumb_scale(percent as f64);
    save(&config, err)
}

/// Программа из настроек: `editor` — редактор, иначе просмотрщик. На macOS это
/// идентификатор пакета приложения; `NULL` — выбирать автоматически.
#[no_mangle]
pub extern "C" fn gpl_config_app(editor: bool) -> *mut c_char {
    let config = Config::load();
    match if editor { config.editor } else { config.viewer } {
        Some(id) => out_string(id),
        None => ptr::null_mut(),
    }
}

/// `id == NULL` или пустой — выбирать автоматически.
#[no_mangle]
pub unsafe extern "C" fn gpl_config_set_app(editor: bool, id: *const c_char, err: *mut *mut c_char) -> bool {
    let mut config = Config::load();
    let id = str_arg(id).filter(|s| !s.is_empty()).map(str::to_owned);
    if editor {
        config.editor = id;
    } else {
        config.viewer = id;
    }
    save(&config, err)
}

/// Проверять обновления при запуске.
#[no_mangle]
pub extern "C" fn gpl_config_check_updates() -> bool {
    Config::load().check_updates
}

#[no_mangle]
pub unsafe extern "C" fn gpl_config_set_check_updates(check: bool, err: *mut *mut c_char) -> bool {
    let mut config = Config::load();
    config.check_updates = check;
    save(&config, err)
}

/// Раз в неделю отправлять анонимную статистику вместе с проверкой обновлений.
#[no_mangle]
pub extern "C" fn gpl_config_usage_stats() -> bool {
    Config::load().usage_stats
}

#[no_mangle]
pub unsafe extern "C" fn gpl_config_set_usage_stats(send: bool, err: *mut *mut c_char) -> bool {
    let mut config = Config::load();
    config.usage_stats = send;
    save(&config, err)
}

unsafe fn save(config: &Config, err: *mut *mut c_char) -> bool {
    match config.save() {
        Ok(()) => true,
        Err(e) => {
            set_err(err, &e);
            false
        }
    }
}

// ---------- Обновления ----------

/// Адрес API последнего выпуска на GitHub (`site == false`) или сайта программы.
#[no_mangle]
pub extern "C" fn gpl_update_url(site: bool) -> *mut c_char {
    out_string(if site { update::SITE_URL } else { update::RELEASES_API })
}

/// Адрес запроса о последнем выпуске (`update::check_url`): свой адрес, раз в неделю —
/// с параметрами статистики, если она разрешена в настройках.
#[no_mangle]
pub extern "C" fn gpl_update_check_url() -> *mut c_char {
    match guarded("gpl_update_check_url", |_| None, || Some(update::check_url(Config::load().usage_stats))) {
        Some(url) => out_string(url),
        None => out_string(update::RELEASES_API),
    }
}

/// Запрос по адресу из `gpl_update_check_url` получил ответ (`update::sent`).
#[no_mangle]
pub unsafe extern "C" fn gpl_update_sent(url: *const c_char) {
    let Some(url) = str_arg(url) else { return };
    guarded("gpl_update_sent", |_| (), || update::sent(url));
}

/// Версия из ответа GitHub (`json`, `len` байт), если она новее текущей; иначе `NULL`.
#[no_mangle]
pub unsafe extern "C" fn gpl_update_newer(json: *const u8, len: usize) -> *mut c_char {
    if json.is_null() {
        return ptr::null_mut();
    }
    // Ответ пришёл из сети — разбор не должен уронить приложение.
    let bytes = std::slice::from_raw_parts(json, len);
    match guarded("gpl_update_newer", |_| None, || update::newer_than_current(bytes)) {
        Some(v) => out_string(v),
        None => ptr::null_mut(),
    }
}

/// Отладка (`GEO_PHOTO_LIBRARY_UPDATE`): `true` — версия подменена и запрос не нужен,
/// в `version` — она, если новее текущей (иначе `NULL`).
#[no_mangle]
pub unsafe extern "C" fn gpl_update_debug(version: *mut *mut c_char) -> bool {
    let Some(v) = update::debug_override() else { return false };
    if !version.is_null() {
        *version = v.map_or(ptr::null_mut(), out_string);
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn gpl_text_update_available(version: *const c_char) -> *mut c_char {
    out_string(i18n::update_available(str_arg(version).unwrap_or("")))
}

// ---------- Сканирование ----------

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GplScanStats {
    pub found: usize,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

/// Флаг отмены сканирования: выставляется из другого потока.
pub struct GplCancel(AtomicBool);

#[no_mangle]
pub extern "C" fn gpl_cancel_new() -> *mut GplCancel {
    Box::into_raw(Box::new(GplCancel(AtomicBool::new(false))))
}

#[no_mangle]
pub unsafe extern "C" fn gpl_cancel_set(cancel: *const GplCancel) {
    if let Some(c) = cancel.as_ref() {
        c.0.store(true, Ordering::Relaxed);
    }
}

/// Освобождать только после возврата из `gpl_scan`, которому передан флаг.
#[no_mangle]
pub unsafe extern "C" fn gpl_cancel_free(cancel: *mut GplCancel) {
    if !cancel.is_null() {
        drop(Box::from_raw(cancel));
    }
}

pub type GplProgress = unsafe extern "C" fn(ctx: *mut c_void, done: usize, total: usize);

pub const GPL_SCAN_OK: c_int = 0;
pub const GPL_SCAN_CANCELLED: c_int = 1;
pub const GPL_SCAN_ERROR: c_int = 2;

/// Указатель контекста обратного вызова: вызывающая сторона отвечает за то, что
/// `progress` можно вызывать с ним из потока сканирования.
struct Ctx(*mut c_void);
unsafe impl Sync for Ctx {}

/// Сканирует папку `root` в БД приложения; блокирует поток до конца. `progress`
/// вызывается из этого же потока. Возвращает `GPL_SCAN_*`; при ошибке её текст — в `err`.
/// Паника внутри (например, декодера в потоке сканера) — тоже `GPL_SCAN_ERROR` с текстом.
#[no_mangle]
pub unsafe extern "C" fn gpl_scan(
    root: *const c_char,
    progress: Option<GplProgress>,
    ctx: *mut c_void,
    cancel: *const GplCancel,
    stats: *mut GplScanStats,
    err: *mut *mut c_char,
) -> c_int {
    let Some(root) = str_arg(root) else { return GPL_SCAN_ERROR };
    let ctx = Ctx(ctx);
    let report = |done: usize, total: usize| {
        let ctx = &ctx;
        if let Some(f) = progress {
            unsafe { f(ctx.0, done, total) }
        }
    };
    let never = AtomicBool::new(false);
    let cancel = cancel.as_ref().map_or(&never, |c| &c.0);
    let result = guarded(
        "gpl_scan",
        |text| Err(anyhow::anyhow!(i18n::core_failure(&text))),
        || scanner::scan(&paths::db_path(), Path::new(root), &paths::thumbs_dir(), &report, cancel),
    );
    match result {
        Ok(s) => {
            if !stats.is_null() {
                *stats = GplScanStats { found: s.found, added: s.added, updated: s.updated, removed: s.removed };
            }
            GPL_SCAN_OK
        }
        Err(e) if e.is::<scanner::Cancelled>() => GPL_SCAN_CANCELLED,
        Err(e) => {
            set_err(err, &e);
            GPL_SCAN_ERROR
        }
    }
}

// ---------- Запросы к БД ----------

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GplDateCount {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub count: u32,
}

#[repr(C)]
pub struct GplPhoto {
    pub id: i64,
    pub path: *const c_char,
    /// `YYYY-MM-DD HH:MM:SS`
    pub taken_at: *const c_char,
    /// `NULL`, если миниатюру создать не удалось.
    pub thumb_path: *const c_char,
    pub lat: f64,
    pub lon: f64,
    pub has_coords: bool,
    pub is_video: bool,
    /// Длительность видео, с; меньше нуля — неизвестна (и у фото).
    pub duration: f64,
}

/// Список фото: строки, на которые указывают элементы, живут вместе со списком.
pub struct GplPhotos {
    rows: Vec<GplPhoto>,
    _strings: Vec<CString>,
    /// Проекция на зум 0 — считается один раз, чтобы обновление карты шло без тригонометрии.
    points: Vec<(f64, f64)>,
    /// День съёмки каждого фото — для дерева фильтра карты по датам.
    days: Vec<Option<Day>>,
}

impl GplPhotos {
    fn new(photos: Vec<Photo>) -> Self {
        let mut strings = Vec::with_capacity(photos.len() * 3);
        let mut keep = |s: &str| {
            let c = c_string(s);
            let p = c.as_ptr();
            strings.push(c);
            p
        };
        let rows: Vec<GplPhoto> = photos
            .iter()
            .map(|p| {
                let (lat, lon) = p.coords().unwrap_or((0.0, 0.0));
                GplPhoto {
                    id: p.id,
                    path: keep(&p.path),
                    taken_at: keep(&p.taken_at),
                    thumb_path: p.thumb_path.as_deref().map_or(ptr::null(), &mut keep),
                    lat,
                    lon,
                    has_coords: p.coords().is_some(),
                    is_video: p.video,
                    duration: p.duration.unwrap_or(-1.0),
                }
            })
            .collect();
        let points = rows.iter().map(|r| geo::project(r.lat, r.lon, 0.0)).collect();
        let days = photos.iter().map(Photo::day).collect();
        Self { rows, _strings: strings, points, days }
    }
}

fn open_db() -> anyhow::Result<Db> {
    Db::open(&paths::db_path())
}

/// Ошибки запросов (БД занята сканером, повреждена) и паники — в stderr, результат — `None`:
/// интерфейс отличает его от «фото нет» и оставляет прежние данные.
fn query<T>(what: &str, f: impl FnOnce(&Db) -> anyhow::Result<T>) -> Option<T> {
    let result = guarded(what, |text| Err(anyhow::anyhow!(text)), || open_db().and_then(|db| f(&db)));
    result.map_err(|e| eprintln!("БД, {what}: {e:#}")).ok()
}

/// Число фото в БД; меньше нуля — БД прочитать не удалось.
#[no_mangle]
pub extern "C" fn gpl_db_count() -> i64 {
    query("число фото", Db::count).unwrap_or(-1)
}

/// Число фото по дням, по возрастанию даты; `filter` — `GeoFilter::index` (0 — все,
/// 1 — фото с координатами, 2 — без, 3 — видео). Освобождать `gpl_date_counts_free`.
/// `NULL` — БД прочитать не удалось (пустой результат — не `NULL`, а `*len == 0`).
#[no_mangle]
pub unsafe extern "C" fn gpl_db_date_counts(filter: u32, len: *mut usize) -> *mut GplDateCount {
    let filter = GeoFilter::from_index(filter);
    match query("даты", |db| db.date_counts(filter)) {
        Some(counts) => date_counts_out(counts, len),
        None => {
            *len = 0;
            ptr::null_mut()
        }
    }
}

unsafe fn date_counts_out(counts: Vec<DateCount>, len: *mut usize) -> *mut GplDateCount {
    let counts: Box<[GplDateCount]> = counts
        .into_iter()
        .map(|c| GplDateCount { year: c.year, month: c.month, day: c.day, count: c.count })
        .collect();
    *len = counts.len();
    Box::into_raw(counts).cast()
}

#[no_mangle]
pub unsafe extern "C" fn gpl_date_counts_free(counts: *mut GplDateCount, len: usize) {
    if !counts.is_null() {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(counts, len)));
    }
}

/// Фильтр вкладки дат при запуске из `GEO_PHOTO_LIBRARY_GEO_FILTER` (отладка); 0 — все фото.
#[no_mangle]
pub extern "C" fn gpl_debug_geo_filter() -> u32 {
    GeoFilter::from_env().unwrap_or_default().index()
}

/// Фото за год, месяц (`day == 0`) или день (`month == 0` — весь год), по дате съёмки;
/// `filter` — как в `gpl_db_date_counts`. `NULL` — БД прочитать не удалось.
#[no_mangle]
pub extern "C" fn gpl_db_photos_by_date(year: i32, month: u32, day: u32, filter: u32) -> *mut GplPhotos {
    let some = |v: u32| (v != 0).then_some(v);
    let filter = GeoFilter::from_index(filter);
    photos_out(query("фото по дате", |db| Ok(GplPhotos::new(db.photos_by_date(year, some(month), some(day), filter)?))))
}

fn photos_out(photos: Option<GplPhotos>) -> *mut GplPhotos {
    photos.map_or(ptr::null_mut(), |p| Box::into_raw(Box::new(p)))
}

/// Фото с координатами за год, месяц (`day == 0`) или день (`month == 0` — весь год),
/// `year == 0` — за всё время; по дате съёмки. `NULL` — БД прочитать не удалось.
#[no_mangle]
pub extern "C" fn gpl_db_geotagged(year: i32, month: u32, day: u32) -> *mut GplPhotos {
    let some = |v: u32| (v != 0).then_some(v);
    let year = (year != 0).then_some(year);
    photos_out(query("фото с координатами", |db| Ok(GplPhotos::new(db.geotagged_by_date(year, some(month), some(day))?))))
}

/// Совпадают ли два списка фото поле в поле (`NULL` равен пустому списку): интерфейс
/// сравнивает свежее чтение с показанным, не собирая для этого свои массивы.
#[no_mangle]
pub unsafe extern "C" fn gpl_photos_equal(a: *const GplPhotos, b: *const GplPhotos) -> bool {
    let same_text = |x: *const c_char, y: *const c_char| match (x.is_null(), y.is_null()) {
        (true, true) => true,
        (false, false) => CStr::from_ptr(x) == CStr::from_ptr(y),
        _ => false,
    };
    let same = |x: &GplPhoto, y: &GplPhoto| {
        x.id == y.id
            && x.lat == y.lat
            && x.lon == y.lon
            && x.has_coords == y.has_coords
            && x.is_video == y.is_video
            && x.duration == y.duration
            && same_text(x.path, y.path)
            && same_text(x.taken_at, y.taken_at)
            && same_text(x.thumb_path, y.thumb_path)
    };
    match (a.as_ref(), b.as_ref()) {
        (None, None) => true,
        (Some(p), None) | (None, Some(p)) => p.rows.is_empty(),
        (Some(a), Some(b)) => ptr::eq(a, b) || (a.rows.len() == b.rows.len() && a.rows.iter().zip(&b.rows).all(|(x, y)| same(x, y))),
    }
}

/// Координата из поля ввода (точка или запятая); `false` — не число.
#[no_mangle]
pub unsafe extern "C" fn gpl_parse_coord(text: *const c_char, out: *mut f64) -> bool {
    match str_arg(text).and_then(geo::parse_coord) {
        Some(v) if !out.is_null() => {
            *out = v;
            true
        }
        _ => false,
    }
}

/// Пара «широта, долгота» одной строкой (вставка из карт); `false` — не пара координат.
#[no_mangle]
pub unsafe extern "C" fn gpl_parse_coord_pair(text: *const c_char, lat: *mut f64, lon: *mut f64) -> bool {
    match str_arg(text).and_then(geo::parse_coord_pair) {
        Some((a, b)) if !lat.is_null() && !lon.is_null() => {
            *lat = a;
            *lon = b;
            true
        }
        _ => false,
    }
}

/// Координата для поля ввода (6 знаков после точки).
#[no_mangle]
pub extern "C" fn gpl_format_coord(v: f64) -> *mut c_char {
    out_string(geo::format_coord(v))
}

/// Допустимы ли координаты для записи в фото.
#[no_mangle]
pub extern "C" fn gpl_valid_coords(lat: f64, lon: f64) -> bool {
    metadata::valid_coords(lat, lon)
}

/// Поля вкладки «EXIF» для файлов `paths` (JSON-массив путей) — JSON-массив
/// `{key, name, value, editable}`; `value` — `null`, если у фото значения разные.
/// Читает файлы — вызывать не из главного потока.
#[no_mangle]
pub unsafe extern "C" fn gpl_exif_fields(paths: *const c_char) -> *mut c_char {
    let paths: Vec<PathBuf> = str_arg(paths).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    // Паника при разборе повреждённого файла — пустой список полей.
    let fields: Vec<serde_json::Value> = guarded("gpl_exif_fields", |_| Vec::new(), || geotag::fields(&paths))
        .into_iter()
        .map(|f| serde_json::json!({ "key": f.key, "name": f.name, "value": f.value, "editable": f.editable }))
        .collect();
    out_string(serde_json::Value::Array(fields).to_string())
}

/// Проверить текст поля тега: `NULL` — подходит, иначе пояснение (освобождать `gpl_string_free`).
#[no_mangle]
pub unsafe extern "C" fn gpl_exif_check(key: *const c_char, text: *const c_char) -> *mut c_char {
    let (key, text) = (str_arg(key).unwrap_or(""), str_arg(text).unwrap_or(""));
    match guarded("gpl_exif_check", |t| Err(i18n::core_failure(&t)), || geotag::check(key, text)) {
        Ok(()) => ptr::null_mut(),
        Err(e) => out_string(e),
    }
}

/// Записать изменения в EXIF файла фото (координаты, если `has_coords`, и теги `tags` —
/// JSON-массив пар `[ключ, текст]`), затем обновить запись в БД, как сканер. `NULL` —
/// успех, иначе текст ошибки (освобождать `gpl_string_free`). Пишет файл — не из главного потока.
#[no_mangle]
pub unsafe extern "C" fn gpl_save_edit(path: *const c_char, has_coords: bool, lat: f64, lon: f64, tags: *const c_char) -> *mut c_char {
    let Some(path) = str_arg(path) else { return out_string("path") };
    let tags: Vec<(String, String)> = match str_arg(tags).map(serde_json::from_str).transpose() {
        Ok(t) => t.unwrap_or_default(),
        Err(e) => return out_string(format!("tags: {e}")),
    };
    let changes = geotag::Changes { coords: has_coords.then_some((lat, lon)), tags };
    let result = guarded(
        "gpl_save_edit",
        |text| Err(anyhow::anyhow!(i18n::core_failure(&text))),
        || geotag::apply(Path::new(path), &changes, &paths::thumbs_dir()).and_then(|p| open_db()?.update(&p)),
    );
    match result {
        Ok(()) => ptr::null_mut(),
        Err(e) => out_string(format!("{e:#}")),
    }
}

/// Убрать из БД фото, перемещённое в корзину, вместе с его миниатюрой.
#[no_mangle]
pub extern "C" fn gpl_db_remove(id: i64) {
    if let Some(Some(thumb)) = query("удаление фото", |db| db.remove(id)) {
        let _ = std::fs::remove_file(thumb);
    }
}

/// Данные для панели «Информация» — JSON: `sections` (разделы `title` + `rows`),
/// `note` (пояснение, если EXIF нет) и `all` (`title` + `rows` всех тегов EXIF).
/// Строка — `key`, `value` и, для даты съёмки, `date` (`YYYY-MM-DD HH:MM:SS`): её
/// интерфейс форматирует по системной локали, а `value` (часовой пояс) дописывает в скобках.
/// Читает файл — вызывать не из главного потока. `NULL` — файл разобрать не удалось (паника).
#[no_mangle]
pub unsafe extern "C" fn gpl_photo_info(path: *const c_char, has_coords: bool, lat: f64, lon: f64) -> *mut c_char {
    let path = Path::new(str_arg(path).unwrap_or(""));
    let info = guarded("gpl_photo_info", |_| None, || Some(photo_info(path, has_coords.then_some((lat, lon))).to_string()));
    info.map_or(ptr::null_mut(), out_string)
}

fn photo_info(path: &Path, coords: Option<(f64, f64)>) -> serde_json::Value {
    use i18n::Info;
    use serde_json::json;

    let row = |key: Info, value: Option<String>| Some(json!({ "key": i18n::info_label(key), "value": value? }));
    // Пустые поля пропускаются, пустой раздел не показывается.
    let section = |title: Info, rows: Vec<Option<serde_json::Value>>| {
        let rows: Vec<_> = rows.into_iter().flatten().collect();
        (!rows.is_empty()).then(|| json!({ "title": i18n::info_label(title), "rows": rows }))
    };
    let exif = metadata::read_details(path);
    let e = exif.as_ref();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let folder = path.parent().map(|p| p.display().to_string());
    let size = std::fs::metadata(path).ok().map(|m| i18n::file_size(m.len()));
    let coords = coords.map(|(lat, lon)| format!("{lat:.6}, {lon:.6}"));

    let mut sections = vec![section(
        Info::File,
        vec![
            row(Info::Name, name),
            row(Info::Folder, folder),
            row(Info::Size, size),
            row(Info::Dimensions, e.and_then(|e| Some(i18n::dimensions(e.width?, e.height?)))),
        ],
    )];
    let Some(e) = e else {
        sections.push(section(Info::Location, vec![row(Info::Coordinates, coords)]));
        let sections: Vec<_> = sections.into_iter().flatten().collect();
        return json!({ "sections": sections, "note": i18n::no_exif() });
    };
    let taken = e.taken_at.map(|d| {
        json!({
            "key": i18n::info_label(Info::Taken),
            "value": e.offset.clone().unwrap_or_default(),
            "date": d.format("%Y-%m-%d %H:%M:%S").to_string(),
        })
    });
    sections.push(section(
        Info::Shooting,
        vec![
            taken,
            row(Info::Duration, e.duration.map(video::format_duration)),
            row(Info::Camera, e.camera.clone()),
            row(Info::Lens, e.lens.clone()),
            row(Info::Exposure, e.exposure_time.map(|t| i18n::exposure(&metadata::format_exposure(t)))),
            row(Info::Aperture, e.f_number.map(i18n::aperture)),
            row(Info::Iso, e.iso.map(|i| i.to_string())),
            row(Info::FocalLength, e.focal_length.map(|f| i18n::focal_length(f, e.focal_35mm))),
            row(Info::ExposureBias, e.exposure_bias.map(i18n::exposure_bias)),
            row(Info::Flash, e.flash_fired.map(|f| i18n::flash(f).to_string())),
            row(Info::Software, e.software.clone()),
        ],
    ));
    sections.push(section(
        Info::Location,
        vec![row(Info::Coordinates, coords), row(Info::Altitude, e.altitude.map(i18n::altitude))],
    ));
    let sections: Vec<_> = sections.into_iter().flatten().collect();
    let all: Vec<_> = e.all.iter().map(|(tag, value)| json!({ "key": tag, "value": value })).collect();
    json!({ "sections": sections, "all": { "title": i18n::info_label(Info::AllTags), "rows": all } })
}

#[no_mangle]
pub unsafe extern "C" fn gpl_photos_len(photos: *const GplPhotos) -> usize {
    photos.as_ref().map_or(0, |p| p.rows.len())
}

/// Массив из `gpl_photos_len` элементов.
#[no_mangle]
pub unsafe extern "C" fn gpl_photos_data(photos: *const GplPhotos) -> *const GplPhoto {
    photos.as_ref().map_or(ptr::null(), |p| p.rows.as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn gpl_photos_free(photos: *mut GplPhotos) {
    if !photos.is_null() {
        drop(Box::from_raw(photos));
    }
}

// ---------- Карта ----------

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GplCluster {
    pub lat: f64,
    pub lon: f64,
    /// Число фото в кластере.
    pub count: u32,
    /// Индекс первого фото кластера в списке — его миниатюра на маркере.
    pub cover: u32,
    /// Сумма id фото: вместе с `cover` и `count` — ключ кластера, по которому
    /// интерфейс понимает, что маркер не изменился.
    pub id_sum: i64,
}

/// Что видно на карте: кластеры для маркеров и индексы фото в видимой области.
pub struct GplMapView {
    clusters: Vec<GplCluster>,
    visible: Vec<u32>,
}

/// Снимок карты для списка `photos` (из `gpl_db_geotagged`): центр, зум Web Mercator
/// (тайл 256 пикселей), размер области в пикселях и размер ячейки кластеризации.
/// Маркеры считаются с запасом в одну ячейку за краем — не появляются рывком.
#[no_mangle]
pub unsafe extern "C" fn gpl_map_view(
    photos: *const GplPhotos,
    lat: f64,
    lon: f64,
    zoom: f64,
    width: f64,
    height: f64,
    cell: f64,
) -> *mut GplMapView {
    let Some(photos) = photos.as_ref() else {
        return Box::into_raw(Box::new(GplMapView { clusters: Vec::new(), visible: Vec::new() }));
    };
    // Паника — пустой снимок: карта без маркеров, приложение живо.
    let out = guarded("gpl_map_view", |_| GplMapView { clusters: Vec::new(), visible: Vec::new() }, || {
        let mut out = GplMapView { clusters: Vec::new(), visible: Vec::new() };
        let _t = trace::span(format!("ffi.map_view (zoom {zoom:.1})"));
        let view = geo::View::new(lat, lon, zoom, width, height);
        let mut near = Vec::new();
        for (i, &(x, y)) in photos.points.iter().enumerate() {
            if view.contains_world(x, y, cell) {
                near.push(i);
                if view.contains_world(x, y, 0.0) {
                    out.visible.push(i as u32);
                }
            }
        }
        let pts: Vec<(f64, f64)> = near.iter().map(|&i| photos.points[i]).collect();
        out.clusters = geo::cluster_world(&pts, zoom, cell)
            .iter()
            .map(|c| GplCluster {
                lat: c.lat,
                lon: c.lon,
                count: c.members.len() as u32,
                cover: near[c.members[0]] as u32,
                id_sum: c.members.iter().map(|&m| photos.rows[near[m]].id).fold(0, i64::wrapping_add),
            })
            .collect();
        out
    });
    Box::into_raw(Box::new(out))
}

/// Число фото списка в видимой области карты по дням, по возрастанию даты — дерево
/// фильтра карты по датам. Освобождать `gpl_date_counts_free`.
#[no_mangle]
pub unsafe extern "C" fn gpl_visible_date_counts(
    photos: *const GplPhotos,
    lat: f64,
    lon: f64,
    zoom: f64,
    width: f64,
    height: f64,
    len: *mut usize,
) -> *mut GplDateCount {
    let Some(photos) = photos.as_ref() else {
        *len = 0;
        return ptr::null_mut();
    };
    let counts = guarded("gpl_visible_date_counts", |_| Vec::new(), || {
        let view = geo::View::new(lat, lon, zoom, width, height);
        let days = photos.points.iter().zip(&photos.days).filter_map(|(&(x, y), &d)| d.filter(|_| view.contains_world(x, y, 0.0)));
        DateCount::tally(days)
    });
    date_counts_out(counts, len)
}

#[no_mangle]
pub unsafe extern "C" fn gpl_map_view_clusters(view: *const GplMapView, len: *mut usize) -> *const GplCluster {
    let Some(v) = view.as_ref() else {
        *len = 0;
        return ptr::null();
    };
    *len = v.clusters.len();
    v.clusters.as_ptr()
}

/// Индексы фото в видимой области, по возрастанию (то есть по дате съёмки).
#[no_mangle]
pub unsafe extern "C" fn gpl_map_view_visible(view: *const GplMapView, len: *mut usize) -> *const u32 {
    let Some(v) = view.as_ref() else {
        *len = 0;
        return ptr::null();
    };
    *len = v.visible.len();
    v.visible.as_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn gpl_map_view_free(view: *mut GplMapView) {
    if !view.is_null() {
        drop(Box::from_raw(view));
    }
}

/// Центр и целый зум, при которых все фото списка помещаются в область `width`×`height`
/// с отступом `pad`, но не крупнее `max_zoom`. `false` — список пуст.
#[no_mangle]
pub unsafe extern "C" fn gpl_photos_fit(
    photos: *const GplPhotos,
    width: f64,
    height: f64,
    pad: f64,
    max_zoom: f64,
    lat: *mut f64,
    lon: *mut f64,
    zoom: *mut f64,
) -> bool {
    let Some(photos) = photos.as_ref() else { return false };
    let fit = guarded("gpl_photos_fit", |_| None, || {
        let pts: Vec<(f64, f64)> = photos.rows.iter().map(|r| (r.lat, r.lon)).collect();
        let center = geo::center(&pts)?;
        // Одна точка даёт бесконечный зум — ограничиваем сверху.
        Some((center, geo::fit_zoom(&pts, width, height, pad).min(max_zoom).max(1.0).floor()))
    });
    let Some(((clat, clon), z)) = fit else { return false };
    *lat = clat;
    *lon = clon;
    *zoom = z;
    true
}

// ---------- HEIC ----------

/// Изображение от декодера: `rgba` — `width * height * 4` байт, выделенных `malloc`
/// (библиотека освободит их через `free`); `orig_*` — размеры оригинала после поворота.
#[repr(C)]
pub struct GplImage {
    pub rgba: *mut u8,
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
}

/// Декодер HEIC: уже повёрнутое изображение с короткой стороной не меньше `min_side`
/// (если оригинал не меньше). Вызывается из потоков сканера, одновременно для разных файлов.
pub type GplHeifDecoder = unsafe extern "C" fn(path: *const c_char, min_side: u32, out: *mut GplImage) -> bool;

static HEIF_DECODER: OnceLock<GplHeifDecoder> = OnceLock::new();

/// Подключить декодер HEIC (на macOS — ImageIO). Один раз при запуске, до сканирования.
#[no_mangle]
pub extern "C" fn gpl_set_heif_decoder(decoder: GplHeifDecoder) {
    if HEIF_DECODER.set(decoder).is_ok() {
        thumbs::set_heif_decoder(decode_heif);
    }
}

fn decode_heif(path: &Path, min_side: u32) -> anyhow::Result<(RgbImage, (u32, u32))> {
    use anyhow::Context;
    let decoder = HEIF_DECODER.get().context("декодер HEIC не подключён")?;
    call_decoder(*decoder, path, min_side)
}

static VIDEO_DECODER: OnceLock<GplHeifDecoder> = OnceLock::new();

/// Подключить декодер кадров видео (на macOS — AVFoundation) вместо `ffmpeg`. Тот же договор,
/// что у декодера HEIC: кадр в начале видео, уже повёрнутый; `orig_*` не используются.
#[no_mangle]
pub extern "C" fn gpl_set_video_decoder(decoder: GplHeifDecoder) {
    if VIDEO_DECODER.set(decoder).is_ok() {
        video::set_frame_decoder(decode_video);
    }
}

fn decode_video(path: &Path, min_side: u32) -> anyhow::Result<RgbImage> {
    use anyhow::Context;
    let decoder = VIDEO_DECODER.get().context("декодер видео не подключён")?;
    Ok(call_decoder(*decoder, path, min_side)?.0)
}

fn call_decoder(decoder: GplHeifDecoder, path: &Path, min_side: u32) -> anyhow::Result<(RgbImage, (u32, u32))> {
    use anyhow::Context;
    let c_path = CString::new(path.as_os_str().as_encoded_bytes()).context("нулевой байт в пути")?;
    let mut out = GplImage { rgba: ptr::null_mut(), width: 0, height: 0, orig_width: 0, orig_height: 0 };
    // SAFETY: декодер получает действительные указатели; буфер по договорённости
    // выделен malloc, содержит width*height*4 байт и освобождается здесь.
    let rgb = unsafe {
        let ok = decoder(c_path.as_ptr(), min_side, &mut out);
        if out.rgba.is_null() {
            anyhow::bail!("системный декодер не прочитал файл");
        }
        let len = out.width as usize * out.height as usize * 4;
        let rgba = std::slice::from_raw_parts(out.rgba, len);
        let rgb: Vec<u8> = (0..len / 4).flat_map(|i| [rgba[4 * i], rgba[4 * i + 1], rgba[4 * i + 2]]).collect();
        libc::free(out.rgba.cast());
        if !ok {
            anyhow::bail!("системный декодер не прочитал файл");
        }
        rgb
    };
    let img = RgbImage::from_raw(out.width, out.height, rgb).context("неверный буфер изображения")?;
    Ok((img, (out.orig_width, out.orig_height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn take(s: *mut c_char) -> String {
        let text = CStr::from_ptr(s).to_str().unwrap().to_owned();
        gpl_string_free(s);
        text
    }

    #[test]
    fn strings() {
        unsafe {
            assert!(!take(gpl_text(c"tab_map".as_ptr())).is_empty());
            assert!(gpl_text(c"нет такого".as_ptr()).is_null());
            assert!(gpl_text(ptr::null()).is_null());
            assert_eq!(take(gpl_text_date_label(2023, 0, 0)), "2023");
            assert_eq!(take(gpl_text_date_label(2023, 3, 0)), i18n::month(3));
            assert_eq!(take(gpl_text_date_label(2023, 3, 8)), i18n::day(3, 8));
            assert_eq!(take(gpl_text_date_title(2023, 3, 8)), i18n::full_day(2023, 3, 8));
            // Месяц вне 1…12 не роняет: подпись — год.
            assert_eq!(take(gpl_text_date_label(2023, 13, 1)), "2023");
        }
        assert_eq!(c_string("a\0b").as_bytes(), b"a");
    }

    /// Каждый ключ `Core.text("…")` из исходников Swift известен `gpl_text`: иначе на месте
    /// строки интерфейс показывает сам ключ (так кнопка «Сохранить» читалась как «save»).
    #[test]
    fn swift_text_keys() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("macos/Sources/GeoPhotoLibrary");
        // В архиве исходников без приложения macOS проверять нечего.
        let Ok(files) = std::fs::read_dir(&dir) else { return };
        let mut checked = 0;
        for file in files.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "swift")) {
            let source = std::fs::read_to_string(&file).unwrap();
            for (at, _) in source.match_indices("Core.text(") {
                // Аргумент до парной скобки: в нём бывает выбор из двух ключей (`a ? "x" : "y"`).
                let arg = &source[at + "Core.text(".len()..];
                let mut depth = 1;
                let end = arg.char_indices().find(|&(_, c)| {
                    depth += match c {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    depth == 0
                });
                let arg = &arg[..end.map_or(arg.len(), |(i, _)| i)];
                // Нечётные куски между кавычками — строковые литералы.
                for key in arg.split('"').skip(1).step_by(2) {
                    let c_key = CString::new(key).unwrap();
                    let text = unsafe { gpl_text(c_key.as_ptr()) };
                    assert!(!text.is_null(), "{}: ключ «{key}» неизвестен gpl_text", file.display());
                    unsafe { gpl_string_free(text) };
                    checked += 1;
                }
            }
        }
        assert!(checked > 50, "ключи Core.text в исходниках Swift не найдены ({checked})");
    }

    #[test]
    fn panic_is_caught() {
        // Паника внутри ядра превращается в обычный результат ошибки, а не выходит наружу.
        assert_eq!(guarded("тест", |text| text, || panic!("сбой {}", 7)), "сбой 7");
        assert_eq!(guarded("тест", |_| 0, || 5), 5);
    }

    #[test]
    fn coords() {
        unsafe {
            let (mut a, mut b) = (0.0, 0.0);
            assert!(gpl_parse_coord(c"55,5".as_ptr(), &mut a) && a == 55.5);
            assert!(!gpl_parse_coord(c"x".as_ptr(), &mut a));
            assert!(gpl_parse_coord_pair(c"55.75, 37.62".as_ptr(), &mut a, &mut b) && (a, b) == (55.75, 37.62));
            assert!(!gpl_parse_coord_pair(c"55.75".as_ptr(), &mut a, &mut b));
            assert_eq!(take(gpl_format_coord(-1.5)), "-1.500000");
            assert!(!gpl_valid_coords(91.0, 0.0));
            // Формат, в который координаты не записываются, — текст ошибки.
            let err = gpl_save_edit(c"/nonexistent/a.png".as_ptr(), true, 10.0, 10.0, ptr::null());
            assert_eq!(take(err), i18n::exif_format_unsupported());
            assert!(gpl_exif_check(c"exif:9003:2".as_ptr(), c"2024:01:02 03:04:05".as_ptr()).is_null());
            assert_eq!(take(gpl_exif_check(c"exif:9003:2".as_ptr(), c"2024-01-02".as_ptr())), i18n::exif_expect_datetime());
            let fields: serde_json::Value = serde_json::from_str(&take(gpl_exif_fields(c"[\"/nonexistent/a.jpg\"]".as_ptr()))).unwrap();
            assert_eq!(fields[0]["name"], "ImageDescription");
            assert_eq!(fields[0]["value"], "");
        }
    }

    #[test]
    fn info_without_exif() {
        // Файла нет: имя и папка из пути, координаты из БД, пояснение вместо EXIF.
        let info = photo_info(Path::new("/lib/2023/a.jpg"), Some((34.68, 32.96)));
        let sections = info["sections"].as_array().unwrap();
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0]["rows"][0]["value"], "a.jpg");
        assert_eq!(sections[0]["rows"][1]["value"], "/lib/2023");
        assert_eq!(sections[1]["rows"][0]["value"], "34.680000, 32.960000");
        assert_eq!(info["note"], i18n::no_exif());
        // Без координат раздел «Место» не показывается.
        assert_eq!(photo_info(Path::new("/lib/a.jpg"), None)["sections"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn photos_and_map_view() {
        let photo = |id: i64, lat: f64, lon: f64| Photo {
            id,
            path: format!("/lib/{id}.jpg"),
            taken_at: "2023-07-14 12:30:45".into(),
            lat: Some(lat),
            lon: Some(lon),
            thumb_path: (id != 3).then(|| format!("/thumbs/{id}.jpg")),
            video: id == 2,
            duration: (id == 2).then_some(5.0),
        };
        // Два фото рядом в Лимасоле, одно в Афинах.
        let list = GplPhotos::new(vec![photo(1, 34.68, 32.96), photo(2, 34.6801, 32.9601), photo(3, 37.98, 23.73)]);
        let photos: *const GplPhotos = &list;
        unsafe {
            assert_eq!(gpl_photos_len(photos), 3);
            let rows = std::slice::from_raw_parts(gpl_photos_data(photos), 3);
            assert_eq!(CStr::from_ptr(rows[1].path).to_str().unwrap(), "/lib/2.jpg");
            assert!(rows[2].thumb_path.is_null() && rows[2].has_coords);
            assert!(rows[1].is_video && rows[1].duration == 5.0 && !rows[0].is_video && rows[0].duration < 0.0);

            // Вблизи Лимасола: один кластер из двух фото, Афины за пределами области.
            let view = gpl_map_view(photos, 34.68, 32.96, 10.0, 800.0, 600.0, 72.0);
            let mut n = 0;
            let clusters = std::slice::from_raw_parts(gpl_map_view_clusters(view, &mut n), n);
            assert_eq!((n, clusters[0].count, clusters[0].cover, clusters[0].id_sum), (1, 2, 0, 3));
            let visible = std::slice::from_raw_parts(gpl_map_view_visible(view, &mut n), n);
            assert_eq!(visible, [0, 1]);
            gpl_map_view_free(view);

            let (mut lat, mut lon, mut zoom) = (0.0, 0.0, 0.0);
            assert!(gpl_photos_fit(photos, 800.0, 600.0, 40.0, 17.0, &mut lat, &mut lon, &mut zoom));
            assert!((34.0..38.0).contains(&lat) && (23.0..33.0).contains(&lon));
            assert!((1.0..10.0).contains(&zoom) && zoom.fract() == 0.0);
            // Сравнение списков: тот же состав — равны, другое поле — нет; NULL равен пустому.
            let same = GplPhotos::new(vec![photo(1, 34.68, 32.96), photo(2, 34.6801, 32.9601), photo(3, 37.98, 23.73)]);
            let moved = GplPhotos::new(vec![photo(1, 34.68, 32.96), photo(2, 34.7, 32.9601), photo(3, 37.98, 23.73)]);
            assert!(gpl_photos_equal(photos, &same) && gpl_photos_equal(photos, photos));
            assert!(!gpl_photos_equal(photos, &moved) && !gpl_photos_equal(photos, ptr::null()));
            let empty = GplPhotos::new(Vec::new());
            assert!(gpl_photos_equal(&empty, ptr::null()) && gpl_photos_equal(ptr::null(), ptr::null()));
            assert!(!gpl_photos_fit(&empty, 800.0, 600.0, 40.0, 17.0, &mut lat, &mut lon, &mut zoom));
            assert_eq!(gpl_photos_len(ptr::null()), 0);
        }
    }
}
