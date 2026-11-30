// Обёртка над C-интерфейсом ядра (gpl.h): строки, настройки, запросы к БД, сканирование.
import CGeoPhotoCore
import Foundation

/// Поле вкладки «EXIF» (см. `gpl_exif_fields`).
struct ExifField: Decodable, Identifiable {
    let key: String
    let name: String
    /// `nil` — у выбранных фото значения разные.
    let value: String?
    let editable: Bool

    var id: String { key }
}

/// Что записать в файлы: координаты и изменённые теги (пустой текст — удалить тег).
struct ExifChanges {
    var coords: (lat: Double, lon: Double)?
    var tags: [(key: String, text: String)] = []

    var isEmpty: Bool { coords == nil && tags.isEmpty }
}

struct Photo: Identifiable, Hashable {
    let id: Int64
    let path: String
    /// `YYYY-MM-DD HH:MM:SS`
    let takenAt: String
    let thumbPath: String?
    let lat: Double
    let lon: Double
    let hasCoords: Bool
    let isVideo: Bool
    /// Длительность видео, с.
    let duration: Double?

    var fileName: String { (path as NSString).lastPathComponent }
    var url: URL { URL(fileURLWithPath: path) }

    /// То же фото без координат.
    var withoutCoords: Photo {
        Photo(
            id: id, path: path, takenAt: takenAt, thumbPath: thumbPath, lat: 0, lon: 0, hasCoords: false,
            isVideo: isVideo, duration: duration
        )
    }
}

struct DateCount: Hashable {
    let year: Int32
    let month: UInt32
    let day: UInt32
    let count: UInt32
}

struct Cluster {
    /// Ключ кластера: пока он тот же, маркер на карте не пересоздаётся.
    struct Key: Hashable {
        let cover: Int64
        let count: UInt32
        let idSum: Int64
    }

    let lat: Double
    let lon: Double
    let count: Int
    let cover: Photo
    let key: Key
}

struct MapSnapshot {
    var clusters: [Cluster] = []
    /// Индексы фото списка в видимой области, по дате съёмки.
    var visible: [Int] = []
}

struct ScanStats {
    let raw: GplScanStats
}

/// Данные панели «Информация» (JSON от ядра, формат — в `src/ffi.rs`).
struct PhotoInfo: Decodable {
    struct Row: Decodable, Hashable {
        let key: String
        let value: String
        /// Дата съёмки `YYYY-MM-DD HH:MM:SS`; `value` тогда — часовой пояс или пусто.
        let date: String?
    }

    struct Section: Decodable, Hashable {
        let title: String
        let rows: [Row]
    }

    let sections: [Section]
    let note: String?
    let all: Section?
}

enum ScanResult {
    case finished(ScanStats)
    case cancelled
    case failed(String)
}

/// Список фото из БД. Указатель ядра нужен карте: в нём лежат готовые проекции точек.
/// Массив `photos` собирается при первом обращении: список всех фото с координатами при
/// включённом фильтре карты нужен только ядру (дерево дат), и собирать его незачем.
final class PhotoList: @unchecked Sendable {
    static let empty = PhotoList(nil)

    private let raw: OpaquePointer?
    private let lock = NSLock()
    private var built: [Photo]?

    fileprivate init(_ raw: OpaquePointer?) {
        self.raw = raw
    }

    var count: Int { gpl_photos_len(raw) }

    var photos: [Photo] {
        lock.lock()
        defer { lock.unlock() }
        if let built {
            return built
        }
        let list = build()
        built = list
        return list
    }

    /// Те же фото с теми же полями: сравнивает ядро, массивы для этого не собираются.
    func same(as other: PhotoList) -> Bool {
        self === other || gpl_photos_equal(raw, other.raw)
    }

    private func build() -> [Photo] {
        let rows = UnsafeBufferPointer(start: gpl_photos_data(raw), count: gpl_photos_len(raw))
        return rows.map { r in
            Photo(
                id: r.id,
                path: String(cString: r.path),
                takenAt: String(cString: r.taken_at),
                thumbPath: r.thumb_path.map { String(cString: $0) },
                lat: r.lat,
                lon: r.lon,
                hasCoords: r.has_coords,
                isVideo: r.is_video,
                duration: r.duration >= 0 ? r.duration : nil
            )
        }
    }

    deinit {
        gpl_photos_free(raw)
    }

    /// Что видно на карте: центр, зум Web Mercator, размер области и ячейки в пикселях.
    func snapshot(lat: Double, lon: Double, zoom: Double, size: CGSize, cell: Double) -> MapSnapshot {
        let view = gpl_map_view(raw, lat, lon, zoom, size.width, size.height, cell)
        defer { gpl_map_view_free(view) }
        let photos = photos
        var n = 0
        let clusters = UnsafeBufferPointer(start: gpl_map_view_clusters(view, &n), count: n).map { c in
            let cover = photos[Int(c.cover)]
            return Cluster(
                lat: c.lat,
                lon: c.lon,
                count: Int(c.count),
                cover: cover,
                key: .init(cover: cover.id, count: c.count, idSum: c.id_sum)
            )
        }
        let visible = UnsafeBufferPointer(start: gpl_map_view_visible(view, &n), count: n).map { Int($0) }
        return MapSnapshot(clusters: clusters, visible: visible)
    }

    /// Число фото списка в видимой области карты по дням — дерево фильтра карты по датам.
    func visibleDateCounts(lat: Double, lon: Double, zoom: Double, size: CGSize) -> [DateCount] {
        var n = 0
        return Core.dateCounts(gpl_visible_date_counts(raw, lat, lon, zoom, size.width, size.height, &n), n)
    }

    /// Центр и зум, при которых все фото помещаются в область; `nil` — список пуст.
    func fit(size: CGSize, pad: Double, maxZoom: Double) -> (lat: Double, lon: Double, zoom: Double)? {
        var (lat, lon, zoom) = (0.0, 0.0, 0.0)
        guard gpl_photos_fit(raw, size.width, size.height, pad, maxZoom, &lat, &lon, &zoom) else { return nil }
        return (lat, lon, zoom)
    }
}

/// Флаг отмены сканирования.
final class CancelToken: @unchecked Sendable {
    fileprivate let raw = gpl_cancel_new()

    func cancel() {
        gpl_cancel_set(raw)
    }

    deinit {
        gpl_cancel_free(raw)
    }
}

private final class ProgressBox {
    let report: (Int, Int) -> Void

    init(_ report: @escaping (Int, Int) -> Void) {
        self.report = report
    }
}

enum Core {
    /// Забрать строку у ядра и освободить её.
    private static func take(_ p: UnsafeMutablePointer<CChar>?) -> String? {
        guard let p else { return nil }
        defer { gpl_string_free(p) }
        return String(cString: p)
    }

    /// Язык интерфейса — первый поддерживаемый из системного списка языков.
    static func start() {
        let supported = ["en", "ru", "el"]
        let lang = Locale.preferredLanguages
            .compactMap { Locale(identifier: $0).language.languageCode?.identifier }
            .first(where: supported.contains) ?? "en"
        gpl_init(lang)
        gpl_set_heif_decoder(decodeHeif)
        gpl_set_video_decoder(decodeVideoFrame)
    }

    // MARK: Строки

    /// Строка интерфейса по имени функции в `i18n.rs`.
    static func text(_ key: String) -> String {
        take(gpl_text(key)) ?? key
    }

    static func photos(_ n: Int) -> String {
        take(gpl_text_photos(n)) ?? ""
    }

    static func processing(_ done: Int, _ total: Int) -> String {
        take(gpl_text_processing(done, total)) ?? ""
    }

    static func scanSummary(_ stats: ScanStats) -> String {
        take(gpl_text_scan_summary(stats.raw)) ?? ""
    }

    static func scanError(_ e: String) -> String {
        take(gpl_text_scan_error(e)) ?? e
    }

    static func inMapArea(_ visible: Int, _ total: Int) -> String {
        take(gpl_text_in_map_area(visible, total)) ?? ""
    }

    static func noCoordinatesDetail(_ name: String) -> String {
        take(gpl_text_no_coordinates_detail(name)) ?? ""
    }

    static func trashed(_ name: String) -> String {
        take(gpl_text_trashed(name)) ?? ""
    }

    static func confirmTrash(_ subject: String) -> String {
        take(gpl_text_confirm_trash(subject)) ?? ""
    }

    static func trashFailed(_ name: String, _ e: String) -> String {
        take(gpl_text_trash_failed(name, e)) ?? e
    }

    /// Ход перемещения в корзину и записи изменений: «… 3 / 10».
    static func trashing(_ done: Int, _ total: Int) -> String {
        take(gpl_text_trashing(done, total)) ?? ""
    }

    static func savingProgress(_ done: Int, _ total: Int) -> String {
        take(gpl_text_saving_progress(done, total)) ?? ""
    }

    // MARK: Координаты

    /// «Сохранить», для нескольких фото — с их числом.
    static func saveCount(_ n: Int) -> String {
        take(gpl_text_save_count(n)) ?? ""
    }

    static func confirmUpdateCoordinatesDetail(_ name: String) -> String {
        take(gpl_text_confirm_update_coordinates_detail(name)) ?? ""
    }

    static func confirmSaveChanges(_ n: Int) -> String {
        take(gpl_text_confirm_save_changes(n)) ?? ""
    }

    /// Что будет записано: координаты и (или) имена изменённых тегов.
    static func confirmSaveChangesDetail(coords: Bool, tags: [String]) -> String {
        take(gpl_text_confirm_save_changes_detail(coords, tags.joined(separator: "\n"))) ?? ""
    }

    static func changesSaved(_ subject: String) -> String {
        take(gpl_text_changes_saved(subject)) ?? ""
    }

    static func changesFailed(_ name: String, _ e: String) -> String {
        take(gpl_text_changes_failed(name, e)) ?? e
    }

    /// Координата из поля ввода (точка или запятая).
    static func parseCoord(_ text: String) -> Double? {
        var v = 0.0
        return gpl_parse_coord(text, &v) ? v : nil
    }

    /// Пара «широта, долгота» одной строкой — как её копируют из карт.
    static func parseCoordPair(_ text: String) -> (lat: Double, lon: Double)? {
        var (lat, lon) = (0.0, 0.0)
        return gpl_parse_coord_pair(text, &lat, &lon) ? (lat, lon) : nil
    }

    static func formatCoord(_ v: Double) -> String {
        take(gpl_format_coord(v)) ?? String(v)
    }

    static func validCoords(lat: Double, lon: Double) -> Bool {
        gpl_valid_coords(lat, lon)
    }

    // MARK: EXIF

    /// Поля вкладки «EXIF» для фото (все теги их файлов). Читает файлы — не из главного потока.
    static func exifFields(_ photos: [Photo]) -> [ExifField] {
        guard let paths = try? JSONEncoder().encode(photos.map(\.path)),
              let json = take(gpl_exif_fields(String(decoding: paths, as: UTF8.self)))
        else { return [] }
        return (try? JSONDecoder().decode([ExifField].self, from: Data(json.utf8))) ?? []
    }

    /// Проверить текст поля тега: `nil` — подходит, иначе пояснение.
    static func exifCheck(_ key: String, _ text: String) -> String? {
        take(gpl_exif_check(key, text))
    }

    /// Записать изменения в EXIF файла и обновить фото в БД; `nil` — успех, иначе текст ошибки.
    /// Пишет файл — не из главного потока.
    static func saveEdit(_ photo: Photo, _ changes: ExifChanges) -> String? {
        let tags = changes.tags.map { [$0.key, $0.text] }
        let json = (try? JSONEncoder().encode(tags)).map { String(decoding: $0, as: UTF8.self) } ?? "[]"
        let c = changes.coords
        return take(gpl_save_edit(photo.path, c != nil, c?.lat ?? 0, c?.lon ?? 0, json))
    }

    static func dateLabel(year: Int32, month: UInt32 = 0, day: UInt32 = 0) -> String {
        take(gpl_text_date_label(year, month, day)) ?? ""
    }

    static func dateTitle(year: Int32, month: UInt32 = 0, day: UInt32 = 0) -> String {
        take(gpl_text_date_title(year, month, day)) ?? ""
    }

    static func updateAvailable(_ version: String) -> String {
        take(gpl_text_update_available(version)) ?? version
    }

    // MARK: Обновления

    static let releasesURL = URL(string: take(gpl_update_url(false)) ?? "")
    static let siteURL = URL(string: take(gpl_update_url(true)) ?? "")

    /// Адрес запроса о последнем выпуске: свой (раз в неделю — со статистикой) или GitHub.
    static var checkURL: URL? {
        URL(string: take(gpl_update_check_url()) ?? "")
    }

    /// Запрос по адресу из `checkURL` получил ответ.
    static func updateSent(_ url: URL) {
        gpl_update_sent(url.absoluteString)
    }

    /// Версия из ответа GitHub, если она новее текущей.
    static func newerVersion(_ json: Data) -> String? {
        json.withUnsafeBytes { buf in
            take(gpl_update_newer(buf.bindMemory(to: UInt8.self).baseAddress, buf.count))
        }
    }

    /// Подменённая для отладки версия: `.some(nil)` — подмена есть, но версия не новее.
    static var debugUpdate: String?? {
        var v: UnsafeMutablePointer<CChar>?
        return gpl_update_debug(&v) ? .some(take(v)) : .none
    }

    // MARK: Настройки

    static var libraryPath: String? {
        take(gpl_config_library_path())
    }

    /// Возвращает текст ошибки, если настройки не сохранились.
    static func setLibraryPath(_ path: String) -> String? {
        var err: UnsafeMutablePointer<CChar>?
        return gpl_config_set_library_path(path, &err) ? nil : take(err) ?? ""
    }

    static var mapView: (lat: Double, lon: Double, zoom: Double)? {
        var (lat, lon, zoom) = (0.0, 0.0, 0.0)
        return gpl_config_map_view(&lat, &lon, &zoom) ? (lat, lon, zoom) : nil
    }

    static func setMapView(lat: Double, lon: Double, zoom: Double) {
        report { gpl_config_set_map_view(lat, lon, zoom, $0) }
    }

    static var newestFirst: Bool {
        gpl_config_newest_first()
    }

    static func setNewestFirst(_ newest: Bool) {
        report { gpl_config_set_newest_first(newest, $0) }
    }

    static var thumbScale: Int {
        Int(gpl_config_thumb_scale())
    }

    static func setThumbScale(_ percent: Int) {
        report { gpl_config_set_thumb_scale(UInt32(max(percent, 0)), $0) }
    }

    /// Идентификатор пакета просмотрщика или редактора; `nil` — выбирать автоматически.
    static func app(editor: Bool) -> String? {
        take(gpl_config_app(editor))
    }

    static func setApp(editor: Bool, id: String?) {
        report { gpl_config_set_app(editor, id ?? "", $0) }
    }

    static var checkUpdates: Bool {
        gpl_config_check_updates()
    }

    static func setCheckUpdates(_ check: Bool) {
        report { gpl_config_set_check_updates(check, $0) }
    }

    static var usageStats: Bool {
        gpl_config_usage_stats()
    }

    static func setUsageStats(_ send: Bool) {
        report { gpl_config_set_usage_stats(send, $0) }
    }

    /// Выполнить сохранение настроек; ошибку — в stderr.
    private static func report(_ save: (UnsafeMutablePointer<UnsafeMutablePointer<CChar>?>) -> Bool) {
        var err: UnsafeMutablePointer<CChar>?
        if !save(&err), let e = take(err) {
            FileHandle.standardError.write(Data("Не удалось сохранить настройки: \(e)\n".utf8))
        }
    }

    // MARK: БД (вызывать не из главного потока)

    /// Убрать из БД фото, перемещённое в корзину, вместе с миниатюрой.
    static func remove(id: Int64) {
        gpl_db_remove(id)
    }

    /// Данные панели «Информация»: читает файл и EXIF.
    static func info(_ photo: Photo) -> PhotoInfo? {
        guard let json = take(gpl_photo_info(photo.path, photo.hasCoords, photo.lat, photo.lon)) else { return nil }
        return try? JSONDecoder().decode(PhotoInfo.self, from: Data(json.utf8))
    }

    // Чтения возвращают `nil`, если БД прочитать не удалось (занята сканером): это не «фото
    // нет», и интерфейс оставляет прежние данные.

    static func count() -> Int? {
        let n = gpl_db_count()
        return n < 0 ? nil : Int(n)
    }

    /// Фильтр вкладки дат при запуске: `GEO_PHOTO_LIBRARY_GEO_FILTER` (отладка) или «Все фото».
    static var debugGeoFilter: GeoFilter {
        GeoFilter(rawValue: gpl_debug_geo_filter()) ?? .all
    }

    static func dateCounts(_ filter: GeoFilter) -> [DateCount]? {
        var n = 0
        guard let raw = gpl_db_date_counts(filter.rawValue, &n) else { return nil }
        return dateCounts(raw, n)
    }

    /// Счётчики из ядра; память освобождается здесь.
    static func dateCounts(_ raw: UnsafeMutablePointer<GplDateCount>?, _ n: Int) -> [DateCount] {
        defer { gpl_date_counts_free(raw, n) }
        return UnsafeBufferPointer(start: raw, count: n).map {
            DateCount(year: $0.year, month: $0.month, day: $0.day, count: $0.count)
        }
    }

    static func photos(year: Int32, month: UInt32, day: UInt32, filter: GeoFilter) -> [Photo]? {
        gpl_db_photos_by_date(year, month, day, filter.rawValue).map { PhotoList($0).photos }
    }

    /// Фото с координатами за период узла дерева дат (`nil` — за всё время).
    static func geotagged(_ period: DatePeriod?) -> PhotoList? {
        gpl_db_geotagged(period?.year ?? 0, period?.month ?? 0, period?.day ?? 0).map { PhotoList($0) }
    }

    // MARK: Сканирование

    /// Блокирует поток до конца сканирования; `progress` вызывается из него же.
    static func scan(root: String, cancel: CancelToken, progress: @escaping (Int, Int) -> Void) -> ScanResult {
        let box = Unmanaged.passRetained(ProgressBox(progress))
        defer { box.release() }
        var stats = GplScanStats()
        var err: UnsafeMutablePointer<CChar>?
        let code = gpl_scan(
            root,
            { ctx, done, total in
                guard let ctx else { return }
                Unmanaged<ProgressBox>.fromOpaque(ctx).takeUnretainedValue().report(done, total)
            },
            box.toOpaque(),
            cancel.raw,
            &stats,
            &err
        )
        switch Int(code) {
        case GPL_SCAN_OK: return .finished(ScanStats(raw: stats))
        case GPL_SCAN_CANCELLED: return .cancelled
        default: return .failed(take(err) ?? "")
        }
    }
}
