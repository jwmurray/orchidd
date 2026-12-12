import Foundation

// Wire types for the orchidd JSON API. Field names follow the server exactly.

struct Status: Decodable, Equatable {
    struct Alert: Decodable, Equatable {
        let kind: String?
        let detail: String?
    }

    let tempF: Double?
    let humidity: Double?
    let setpointF: Double?
    let period: String?
    let mode: String?
    let heaterOn: Bool?
    let apowerW: Double?
    let readingAgeS: Double?
    let alert: Alert?

    enum CodingKeys: String, CodingKey {
        case tempF = "temp_f", humidity, setpointF = "setpoint_f", period, mode
        case heaterOn = "heater_on", apowerW = "apower_w", readingAgeS = "reading_age_s", alert
    }
}

struct Stats: Decodable, Equatable {
    struct Window: Decodable, Equatable {
        let key: String
        let days: Double
        let count: Int
        let tempMinF: Double?
        let tempMaxF: Double?
        let humMin: Double?
        let humMax: Double?
    }

    let windows: [Window]

    func window(_ key: String) -> Window? { windows.first { $0.key == key } }
}

/// One sensor's readings as parallel arrays.
struct Readings: Decodable, Equatable {
    let t: [Int64]
    let tempF: [Double?]
    let hum: [Double?]

    var points: [Series.Point] {
        t.indices.map { i in
            Series.Point(
                date: Date(milliseconds: t[i]),
                tempF: i < tempF.count ? tempF[i] : nil,
                hum: i < hum.count ? hum[i] : nil
            )
        }
    }
}

/// `/api/data`: the Wi-Fi sensor at the top level, the BLU sensor under `blu`.
/// The graph follows the BLU sensor; the Wi-Fi sensor is still logged.
struct Series: Decodable, Equatable {
    let t: [Int64]
    let tempF: [Double?]
    let hum: [Double?]
    let blu: Readings?

    struct Point: Identifiable, Equatable {
        let date: Date
        let tempF: Double?
        let hum: Double?
        var id: Date { date }
    }

    var points: [Point] { Readings(t: t, tempF: tempF, hum: hum).points }

    var bluPoints: [Point] { blu?.points ?? [] }

    /// Newest BLU temperature, with the newest humidity at or before it.
    var latestBlu: (tempF: Double, hum: Double?)? {
        guard let last = bluPoints.last(where: { $0.tempF != nil }), let tf = last.tempF else { return nil }
        let hum = bluPoints.last(where: { $0.date <= last.date && $0.hum != nil })?.hum
        return (tf, hum)
    }
}

struct HeaterIntervals: Decodable, Equatable {
    /// Plug switched on.
    let intervals: [[Int64]]
    /// Heater drawing power. Missing from older servers.
    var heating: [[Int64]]? = nil
    /// Humidifier plug switched on. Missing from older servers.
    var humidifier: [[Int64]]? = nil
    /// Humidifier drawing power (misting). Missing from older servers.
    var misting: [[Int64]]? = nil

    /// Plug-on periods clipped to [from, to], dropping any that fall outside.
    func clipped(from: Date, to: Date) -> [ClosedRange<Date>] {
        Self.clip(intervals, from: from, to: to)
    }

    /// Heating periods clipped to [from, to].
    func heatingClipped(from: Date, to: Date) -> [ClosedRange<Date>] {
        Self.clip(heating ?? [], from: from, to: to)
    }

    /// Misting periods clipped to [from, to].
    func mistingClipped(from: Date, to: Date) -> [ClosedRange<Date>] {
        Self.clip(misting ?? [], from: from, to: to)
    }

    /// The humidifier plug's on-periods, as a heater-shaped value so the step
    /// line and on-time helpers apply to it too.
    var humidifierPlug: HeaterIntervals { HeaterIntervals(intervals: humidifier ?? []) }

    private static func clip(_ intervals: [[Int64]], from: Date, to: Date) -> [ClosedRange<Date>] {
        intervals.compactMap { pair in
            guard pair.count == 2 else { return nil }
            let start = max(Date(milliseconds: pair[0]), from)
            let end = min(Date(milliseconds: pair[1]), to)
            return end > start ? start...end : nil
        }
    }

    /// Total on-time inside [from, to].
    func onSeconds(from: Date, to: Date) -> TimeInterval {
        clipped(from: from, to: to).reduce(0) { $0 + $1.upperBound.timeIntervalSince($1.lowerBound) }
    }

    /// The plug as a step line: 0 = off, 1 = on, starting and ending off.
    func stepPoints(from: Date, to: Date) -> [StepPoint] {
        var pts = [StepPoint(date: from, on: 0)]
        for r in clipped(from: from, to: to) {
            pts += [
                StepPoint(date: r.lowerBound, on: 0), StepPoint(date: r.lowerBound, on: 1),
                StepPoint(date: r.upperBound, on: 1), StepPoint(date: r.upperBound, on: 0),
            ]
        }
        pts.append(StepPoint(date: to, on: 0))
        return pts
    }
}

struct StepPoint: Equatable {
    let date: Date
    let on: Double
}

/// The thermostat fields the app edits. Other server settings (plug URL, time
/// zone, alert contacts) are left alone because the PUT body is a patch.
struct ThermostatSettings: Codable, Equatable {
    var mode: String
    var dayStart: String
    var dayEnd: String
    var daySetpointF: Double
    var nightSetpointF: Double
    var hysteresisF: Double
    var maxTempF: Double
    var staleMinutes: Int
    var alertBelowF: Double
    var alertsEnabled: Bool
    var alertHighF: Double
    var alertLowF: Double

    enum CodingKeys: String, CodingKey {
        case mode, dayStart = "day_start", dayEnd = "day_end"
        case daySetpointF = "day_setpoint_f", nightSetpointF = "night_setpoint_f"
        case hysteresisF = "hysteresis_f", maxTempF = "max_temp_f"
        case staleMinutes = "stale_minutes", alertBelowF = "alert_below_f"
        case alertsEnabled = "alerts_enabled"
        case alertHighF = "alert_high_f", alertLowF = "alert_low_f"
    }
}

/// The humidifier settings the app edits (`/api/humidifier`). The plug URL is
/// left alone because the PUT body is a patch.
struct HumidifierSettings: Codable, Equatable {
    struct Period: Codable, Equatable {
        var start: String  // "HH:MM"
        var minutes: Int
    }

    static let maxPeriods = 24

    var mode: String  // schedule, humidity, on, off
    var periods: [Period]
    var targetRhDay: Double
    var targetRhNight: Double
    var bandRh: Double
    var tankHours: Double

    enum CodingKeys: String, CodingKey {
        case mode, periods, bandRh = "band_rh", tankHours = "tank_hours"
        case targetRhDay = "target_rh_day", targetRhNight = "target_rh_night"
    }
}

struct HumidifierStatus: Decodable, Equatable {
    let on: Bool?
    let apowerW: Double?
    let running: Bool?
    let wantOn: Bool?
    let nextChange: String?
    let humidity: Double?
    /// Humidity mode: the target in force now.
    let targetRh: Double?
    /// "day" or "night", the thermostat's.
    let period: String?
    let plugError: String?

    enum CodingKeys: String, CodingKey {
        case on, apowerW = "apower_w", running, wantOn = "want_on"
        case nextChange = "next_change", humidity, plugError = "plug_error"
        case targetRh = "target_rh", period
    }
}

/// The water estimate; the tank has no level sensor.
struct HumidifierTank: Decodable, Equatable {
    let lastRefillTs: Int64
    let mistedH: Double
    let pct: Double
    let hoursLeft: Double
    let daysLeft: Double?
    let dailyH: Double?

    enum CodingKeys: String, CodingKey {
        case lastRefillTs = "last_refill_ts", mistedH = "misted_h", pct
        case hoursLeft = "hours_left", daysLeft = "days_left", dailyH = "daily_h"
    }

    var lastRefill: Date { Date(timeIntervalSince1970: Double(lastRefillTs)) }
}

struct HumidifierState: Decodable, Equatable {
    let settings: HumidifierSettings
    let status: HumidifierStatus
    /// Nil until the first refill is recorded.
    var tank: HumidifierTank? = nil
}

enum Duration_ {
    /// "12 h 21 min", "45 min".
    static func text(_ seconds: TimeInterval) -> String {
        let min = Int((seconds / 60).rounded())
        if min < 60 { return "\(min) min" }
        let h = min / 60, m = min % 60
        return m == 0 ? "\(h) h" : "\(h) h \(m) min"
    }
}

extension Date {
    init(milliseconds: Int64) { self.init(timeIntervalSince1970: Double(milliseconds) / 1000) }
}

/// "07:00" <-> a Date today at that time, for the DatePicker.
/// The day/night schedule, read from /api/settings, for shading the graph.
struct Schedule: Decodable, Equatable {
    var dayStart: String
    var dayEnd: String
    var timezone: String

    enum CodingKeys: String, CodingKey {
        case dayStart = "day_start", dayEnd = "day_end", timezone
    }

    var timeZone: TimeZone { TimeZone(identifier: timezone) ?? .current }
}

/// Day and night stretches of a time window, as the web graph shades them.
enum DayNight {
    struct Band: Equatable {
        let start: Date
        let end: Date
        let isDay: Bool
    }

    static func bands(from: Date, to: Date, schedule: Schedule) -> [Band] {
        guard from < to else { return [] }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = schedule.timeZone
        let start = minutes(schedule.dayStart), end = minutes(schedule.dayEnd)
        func isDay(_ d: Date) -> Bool {
            let c = cal.dateComponents([.hour, .minute], from: d)
            let m = (c.hour ?? 0) * 60 + (c.minute ?? 0)
            return start < end ? (m >= start && m < end) : (m >= start || m < end)
        }
        var edges: [Date] = []
        var day = cal.startOfDay(for: from.addingTimeInterval(-86_400))
        while day <= to {
            for m in [start, end] {
                if let d = cal.date(bySettingHour: m / 60, minute: m % 60, second: 0, of: day),
                   d > from, d < to {
                    edges.append(d)
                }
            }
            guard let next = cal.date(byAdding: .day, value: 1, to: day) else { break }
            day = next
        }
        var out: [Band] = []
        var cur = from
        for e in edges.sorted() {
            out.append(Band(start: cur, end: e, isDay: isDay(cur)))
            cur = e
        }
        out.append(Band(start: cur, end: to, isDay: isDay(cur)))
        return out
    }

    /// "9:00 PM\n10/23" in the schedule's time zone.
    static func label(_ d: Date, tz: TimeZone) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US")
        f.timeZone = tz
        f.dateFormat = "h:mm a"
        let time = f.string(from: d)
        f.dateFormat = "M/d"
        return "\(time)\n\(f.string(from: d))"
    }

    private static func minutes(_ hhmm: String) -> Int {
        let p = hhmm.split(separator: ":").compactMap { Int($0) }
        return (p.first ?? 0) * 60 + (p.count > 1 ? p[1] : 0)
    }
}

enum HHMM {
    static func date(from text: String, calendar: Calendar = .current, on day: Date = Date()) -> Date {
        let parts = text.split(separator: ":").compactMap { Int($0) }
        let h = parts.first ?? 0, m = parts.count > 1 ? parts[1] : 0
        return calendar.date(bySettingHour: h, minute: m, second: 0, of: day) ?? day
    }

    static func string(from date: Date, calendar: Calendar = .current) -> String {
        let c = calendar.dateComponents([.hour, .minute], from: date)
        return String(format: "%02d:%02d", c.hour ?? 0, c.minute ?? 0)
    }
}

enum APIError: LocalizedError {
    case badAddress
    case server(String)

    var errorDescription: String? {
        switch self {
        case .badAddress: return "The server address is not a valid URL."
        case .server(let msg): return msg
        }
    }
}

struct OrchidClient {
    static let defaultServer = "https://orchid.gardenway.org"

    let base: String
    var session: URLSession = .shared

    private func url(_ path: String) throws -> URL {
        let trimmed = base.trimmingCharacters(in: .whitespaces).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard let url = URL(string: trimmed + path), url.scheme != nil else { throw APIError.badAddress }
        return url
    }

    private func get<T: Decodable>(_ path: String) async throws -> T {
        var req = URLRequest(url: try url(path))
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.timeoutInterval = 15
        let (data, resp) = try await session.data(for: req)
        try check(resp, data)
        return try JSONDecoder().decode(T.self, from: data)
    }

    private func check(_ resp: URLResponse, _ data: Data) throws {
        guard let http = resp as? HTTPURLResponse, !(200..<300).contains(http.statusCode) else { return }
        let msg = (try? JSONDecoder().decode([String: String].self, from: data))?["error"]
        throw APIError.server(msg ?? "Server returned HTTP \(http.statusCode).")
    }

    func status() async throws -> Status { try await get("/api/status") }
    func stats() async throws -> Stats { try await get("/api/stats") }
    func series(days: Double) async throws -> Series { try await get("/api/data?days=\(days)") }
    func heater(days: Double) async throws -> HeaterIntervals { try await get("/api/heater?days=\(days)") }
    func settings() async throws -> ThermostatSettings { try await get("/api/settings") }
    func schedule() async throws -> Schedule { try await get("/api/settings") }

    func humidifier() async throws -> HumidifierState { try await get("/api/humidifier") }

    func refilled() async throws -> HumidifierState {
        var req = URLRequest(url: try url("/api/humidifier/refill"))
        req.httpMethod = "POST"
        req.timeoutInterval = 15
        let (data, resp) = try await session.data(for: req)
        try check(resp, data)
        return try JSONDecoder().decode(HumidifierState.self, from: data)
    }

    func save(_ settings: HumidifierSettings) async throws -> HumidifierState {
        var req = URLRequest(url: try url("/api/humidifier"))
        req.httpMethod = "PUT"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONEncoder().encode(settings)
        req.timeoutInterval = 20
        let (data, resp) = try await session.data(for: req)
        try check(resp, data)
        return try JSONDecoder().decode(HumidifierState.self, from: data)
    }

    func save(_ settings: ThermostatSettings) async throws -> ThermostatSettings {
        var req = URLRequest(url: try url("/api/settings"))
        req.httpMethod = "PUT"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try JSONEncoder().encode(settings)
        req.timeoutInterval = 15
        let (data, resp) = try await session.data(for: req)
        try check(resp, data)
        return try JSONDecoder().decode(ThermostatSettings.self, from: data)
    }
}
