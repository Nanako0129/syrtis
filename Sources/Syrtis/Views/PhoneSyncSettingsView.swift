import SwiftUI
import TokenBarCore

/// "iPhone" on the Devices page: a switch and a line of state. Turning it on
/// first shows what is sent, so that nothing leaves this Mac unseen.
struct PhoneSyncSection: View {
    let panel: SettingsPanel
    let status: PhoneSyncCoordinator.Status
    let hasLinkedDevices: Bool
    let syncNow: () -> Void
    let preview: PhoneSyncConsent.Preview
    @AppStorage(PhoneSyncSettings.enabledKey) private var isOn = false
    @State private var asks = false

    var body: some View {
        panel.section(PhoneSyncCopy.section) {
            panel.hint(PhoneSyncCopy.summary)
            panel.toggleRow(
                PhoneSyncCopy.toggle,
                isOn: Binding(get: { isOn }, set: { $0 ? asks = true : (isOn = false) }))
                .disabled(status == .unsupported)
            if let line = PhoneSyncCopy.line(status, time: { $0.formatted(date: .omitted, time: .shortened) }) {
                Text(line.text).font(.caption2).foregroundStyle(line.isProblem ? AnyShapeStyle(.orange) : AnyShapeStyle(.secondary))
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 10)
            }
            if isOn, status != .unsupported {
                HStack {
                    Button(PhoneSyncCopy.now.localized, action: syncNow)
                    Button(PhoneSyncCopy.sent.localized + "…") { asks = true }
                }
                .controlSize(.small).padding(.horizontal, 10)
            }
        }
        .sheet(isPresented: $asks) {
            PhoneSyncConsent(isOn: isOn, hasLinkedDevices: hasLinkedDevices, preview: preview) { isOn = true }
        }
    }
}

/// Everything that is sent, everything that is not, and the two choices about
/// it. Also where they are changed later.
struct PhoneSyncConsent: View {
    /// What would be sent now, as text, with these choices. Sends nothing.
    typealias Preview = @MainActor (_ name: String, _ includesAccounts: Bool, _ includesComputers: Bool) async -> String?

    private enum Layout {
        static let width: CGFloat = 440
        static let previewHeight: CGFloat = 180
    }

    let isOn: Bool
    let hasLinkedDevices: Bool
    let preview: Preview
    let start: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var name = PhoneSyncSettings.computerName(.standard) ?? ""
    @State private var includesAccounts: Bool
    @State private var includesComputers = PhoneSyncSettings.includesComputers(.standard)
    @State private var content: String?
    @State private var isReading = false

    init(isOn: Bool, hasLinkedDevices: Bool, preview: @escaping Preview, start: @escaping () -> Void) {
        self.isOn = isOn
        self.hasLinkedDevices = hasLinkedDevices
        self.preview = preview
        self.start = start
        // Ticked for whoever is asked the first time, and then what they said.
        let isFirst = !isOn && UserDefaults.standard.object(forKey: PhoneSyncSettings.includeAccountsKey) == nil
        _includesAccounts = State(initialValue: isFirst || PhoneSyncSettings.includesAccounts(.standard))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text((isOn ? PhoneSyncCopy.toggle : PhoneSyncCopy.title).localized).font(.headline)
            Text(PhoneSyncCopy.whereTo.localized).font(.callout).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            list(PhoneSyncCopy.sent, PhoneSyncCopy.sentItems, "arrow.up.circle")
            list(PhoneSyncCopy.kept, PhoneSyncCopy.keptItems, "lock")
            Divider()
            HStack {
                Text(PhoneSyncCopy.name.localized)
                Spacer()
                TextField(PhoneSyncCopy.noName.localized, text: $name).textFieldStyle(.roundedBorder).frame(width: 200)
            }
            option(PhoneSyncCopy.accounts, PhoneSyncCopy.accountsNote, $includesAccounts)
            if hasLinkedDevices { option(PhoneSyncCopy.include, PhoneSyncCopy.includeNote, $includesComputers) }
            if let content {
                ScrollView {
                    Text(verbatim: content).font(.system(.caption2, design: .monospaced)).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(8)
                }
                .frame(height: Layout.previewHeight).background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 8))
            }
            HStack {
                Button((isReading ? PhoneSyncCopy.looking : PhoneSyncCopy.look).localized) { Task { await look() } }
                    .buttonStyle(.link).disabled(isReading)
                Spacer()
                Button(PhoneSyncCopy.cancel.localized, role: .cancel) { dismiss() }.keyboardShortcut(.cancelAction)
                Button((isOn ? PhoneSyncCopy.done : PhoneSyncCopy.start).localized) {
                    UserDefaults.standard.set(name, forKey: PhoneSyncSettings.computerNameKey)
                    UserDefaults.standard.set(includesAccounts, forKey: PhoneSyncSettings.includeAccountsKey)
                    UserDefaults.standard.set(includesComputers && hasLinkedDevices, forKey: PhoneSyncSettings.includeComputersKey)
                    if !isOn { start() }
                    dismiss()
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20).frame(width: Layout.width)
        // What was shown is no longer what would be sent.
        .onChange(of: name) { content = nil }
        .onChange(of: includesAccounts) { content = nil }
        .onChange(of: includesComputers) { content = nil }
    }

    private func option(_ title: String, _ note: String, _ isOn: Binding<Bool>) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Toggle(title.localized, isOn: isOn)
            Text(note.localized).font(.caption).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func look() async {
        isReading = true
        defer { isReading = false }
        let asked = (name, includesAccounts, includesComputers)
        let read = await preview(name, includesAccounts, includesComputers && hasLinkedDevices)
        // Of other choices than those on screen now.
        guard asked == (name, includesAccounts, includesComputers) else { return }
        content = read ?? PhoneSyncCopy.nothingYet.localized
    }

    private func list(_ title: String, _ items: [String], _ symbol: String) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(title.localized).font(.subheadline.weight(.semibold))
            ForEach(items, id: \.self) { item in
                Label { Text(item.localized).fixedSize(horizontal: false, vertical: true) } icon: {
                    Image(systemName: symbol).foregroundStyle(.secondary)
                }
                .font(.callout)
            }
        }
    }
}
