import SwiftUI

/// The orchid-room humidifier: on a schedule of start times and durations, or
/// held at a target humidity, or simply on or off. orchidd switches the plug.
struct HumidifierView: View {
    let client: OrchidClient

    @State private var loaded: HumidifierSettings?
    @State private var draft: HumidifierSettings?
    @State private var status: HumidifierStatus?
    @State private var tank: HumidifierTank?
    @State private var confirmRefill = false
    @State private var message: (text: String, ok: Bool)?
    @State private var saving = false

    var body: some View {
        NavigationStack {
            Form {
                if let message {
                    Label(message.text, systemImage: message.ok ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                        .foregroundStyle(message.ok ? .green : .red)
                }
                if let status { statusSection(status) }
                if loaded != nil { tankSection }
                if draft != nil {
                    Section {
                        Picker("Mode", selection: bind(\.mode)) {
                            Text("Schedule").tag("schedule")
                            Text("Target humidity").tag("humidity")
                            Text("Always on").tag("on")
                            Text("Off").tag("off")
                        }
                    } footer: {
                        Text(modeFooter)
                    }
                    switch draft?.mode {
                    case "schedule": scheduleSection
                    case "humidity": humiditySection
                    default: EmptyView()
                    }
                } else {
                    Section { ProgressView("Loading…") }
                }
            }
            .navigationTitle("Humidifier")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(saving ? "Saving…" : "Save") { Task { await save() } }
                        .disabled(draft == nil || draft == loaded || saving)
                }
                ToolbarItem(placement: .cancellationAction) {
                    Button("Revert") { draft = loaded; message = nil }
                        .disabled(draft == loaded)
                }
            }
            .refreshable { await load(keepDraft: false) }
            .polling(every: 30) { await load(keepDraft: true) }
        }
    }

    // MARK: - Sections

    private func statusSection(_ st: HumidifierStatus) -> some View {
        Section("Now") {
            LabeledContent("Humidifier") {
                Text(Fmt.humidifier(st)).foregroundStyle(st.running == true ? Color.mist : .secondary)
            }
            if let h = st.humidity {
                LabeledContent("Room humidity", value: Fmt.hum(h))
            }
            if let t = st.targetRh, loaded?.mode == "humidity" {
                LabeledContent("\(st.period == "night" ? "Night" : "Day") target", value: Fmt.hum(t))
            }
            if let next = st.nextChange, loaded?.mode == "schedule" {
                LabeledContent(st.on == true ? "Turns off at" : "Next on at", value: Self.clock(next))
            }
            if let err = st.plugError {
                Text(err).font(.footnote).foregroundStyle(.red)
            }
        }
    }

    private var tankSection: some View {
        Section {
            if let t = tank {
                VStack(alignment: .leading, spacing: 6) {
                    ProgressView(value: t.pct, total: 100)
                        .tint(t.pct < 15 || (t.daysLeft ?? 99) < 2 ? .red : Color.mist)
                    Text(tankLine(t)).font(.subheadline)
                }
                LabeledContent("Misted since refill", value: String(format: "%.1f h", t.mistedH))
                LabeledContent("Last refilled", value: t.lastRefill.formatted(date: .abbreviated, time: .shortened))
            } else {
                Text("Tap Refilled after filling the tank to start the estimate.")
                    .font(.footnote).foregroundStyle(.secondary)
            }
            Button {
                confirmRefill = true
            } label: {
                Label("Refilled", systemImage: "drop.fill")
            }
            .confirmationDialog("Mark the tank full?", isPresented: $confirmRefill, titleVisibility: .visible) {
                Button("The tank is full") { Task { await refill() } }
            }
            if draft != nil {
                Stepper(value: bind(\.tankHours), in: 2...200, step: 1) {
                    LabeledContent("A full tank lasts", value: "\(Int(draft?.tankHours ?? 0)) h")
                }
            }
        } header: {
            Text("Water tank")
        } footer: {
            Text("An estimate from misting time; the humidifier has no level sensor. You get a text under 15% or 2 days left. After a tank runs dry, set \"A full tank lasts\" to the hours misted.")
        }
    }

    private func tankLine(_ t: HumidifierTank) -> String {
        var s = "About \(Int(t.pct))% left · \(String(format: "%.1f", t.hoursLeft)) h of misting"
        if let d = t.daysLeft { s += String(format: " · ~%.1f days", d) }
        return s
    }

    private func refill() async {
        do {
            let st = try await client.refilled()
            tank = st.tank
            status = st.status
            message = ("Tank marked full.", true)
        } catch {
            message = (error.localizedDescription, false)
        }
    }

    private var scheduleSection: some View {
        Section {
            ForEach(Array((draft?.periods ?? []).indices), id: \.self) { i in
                periodRow(i)
            }
            .onDelete { idx in
                draft?.periods.remove(atOffsets: idx)
                message = nil
            }
            Button {
                addPeriod()
            } label: {
                Label("Add a time", systemImage: "plus.circle.fill")
            }
            .disabled((draft?.periods.count ?? 0) >= HumidifierSettings.maxPeriods)
        } header: {
            Text("On times")
        } footer: {
            Text("Each time turns the humidifier on for the minutes shown, every day. Swipe left to delete. Up to \(HumidifierSettings.maxPeriods).")
        }
    }

    private func periodRow(_ i: Int) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            DatePicker("Start", selection: startBinding(i), displayedComponents: .hourAndMinute)
            Stepper(value: minutesBinding(i), in: 1...720, step: stepFor(i)) {
                LabeledContent("For", value: Duration_.text(Double(draft?.periods[safe: i]?.minutes ?? 0) * 60))
            }
        }
    }

    private var humiditySection: some View {
        Section {
            Stepper(value: bind(\.targetRhDay), in: 20...95, step: 1) {
                LabeledContent("Day target", value: Fmt.hum(draft?.targetRhDay))
            }
            Stepper(value: bind(\.targetRhNight), in: 20...95, step: 1) {
                LabeledContent("Night target", value: Fmt.hum(draft?.targetRhNight))
            }
            Stepper(value: bind(\.bandRh), in: 1...20, step: 1) {
                LabeledContent("Hysteresis", value: Fmt.hum(draft?.bandRh))
            }
        } header: {
            Text("Target humidity")
        } footer: {
            if let d = draft {
                Text("Day: on below \(Fmt.hum(d.targetRhDay - d.bandRh)), off at \(Fmt.hum(d.targetRhDay)). Night: on below \(Fmt.hum(d.targetRhNight - d.bandRh)), off at \(Fmt.hum(d.targetRhNight)). Day and night are the heater's (Settings tab). Follows the room's humidity sensor; off if it stops reporting.")
            }
        }
    }

    private var modeFooter: String {
        switch draft?.mode {
        case "schedule": return "On at the times below, every day."
        case "humidity": return "On and off to hold the room at a humidity."
        case "on": return "Stays on."
        default: return "Stays off."
        }
    }

    // MARK: - Bindings

    private func bind<T>(_ key: WritableKeyPath<HumidifierSettings, T>) -> Binding<T> {
        Binding(
            get: { draft![keyPath: key] },
            set: { draft![keyPath: key] = $0; message = nil }
        )
    }

    private func startBinding(_ i: Int) -> Binding<Date> {
        Binding(
            get: { HHMM.date(from: draft?.periods[safe: i]?.start ?? "00:00") },
            set: { if draft?.periods.indices.contains(i) == true { draft!.periods[i].start = HHMM.string(from: $0); message = nil } }
        )
    }

    private func minutesBinding(_ i: Int) -> Binding<Int> {
        Binding(
            get: { draft?.periods[safe: i]?.minutes ?? 1 },
            set: { if draft?.periods.indices.contains(i) == true { draft!.periods[i].minutes = $0; message = nil } }
        )
    }

    /// 1-minute steps up to 10 minutes, then 5.
    private func stepFor(_ i: Int) -> Int {
        (draft?.periods[safe: i]?.minutes ?? 0) < 10 ? 1 : 5
    }

    private func addPeriod() {
        guard var d = draft, d.periods.count < HumidifierSettings.maxPeriods else { return }
        // An hour after the last one, so a new row never duplicates another.
        let last = d.periods.last.map { HHMM.date(from: $0.start) } ?? HHMM.date(from: "09:00").addingTimeInterval(-3600)
        d.periods.append(.init(start: HHMM.string(from: last.addingTimeInterval(3600)), minutes: 30))
        draft = d
        message = nil
    }

    // MARK: - Loading

    private func load(keepDraft: Bool) async {
        do {
            let st = try await client.humidifier()
            status = st.status
            tank = st.tank
            // Polling refreshes the status, never an edit in progress.
            if !keepDraft || draft == nil || draft == loaded {
                draft = st.settings
            }
            loaded = st.settings
            if message?.ok == false { message = nil }
        } catch {
            message = (error.localizedDescription, false)
        }
    }

    private func save() async {
        guard let draft else { return }
        saving = true
        defer { saving = false }
        do {
            let st = try await client.save(draft)
            loaded = st.settings
            self.draft = st.settings
            status = st.status
            tank = st.tank
            message = ("Saved.", true)
        } catch {
            message = (error.localizedDescription, false)
        }
    }

    /// "14:00" -> "2:00 PM".
    static func clock(_ hhmm: String) -> String {
        HHMM.date(from: hhmm).formatted(date: .omitted, time: .shortened)
    }
}

extension Array {
    subscript(safe i: Int) -> Element? { indices.contains(i) ? self[i] : nil }
}
