import SwiftUI
import TokenBarCore

/// "Projects by cost" lens: what each project folder used, in the last seven or
/// thirty days or in the dashboard's year. One row per project, opened for its
/// folder and its models, and on request one row per worktree. What belongs to no project (temporary folders, clients
/// that record none) stays below the list, so the rows always add up to the
/// total in the header.
struct ProjectsView: View {
    let report: ProjectsReport?
    /// The first fetch failed, so there is nothing to show.
    let failed: Bool
    let colors: ModelColorMap
    /// The dashboard's year, which the third range follows.
    let year: String?
    @Binding var range: ProjectsRange
    @Binding var splitWorktrees: Bool
    /// The models of an opened row are tinted from the model report.
    let onExpand: () -> Void

    /// Rows and models drawn at first. A year on a busy Mac has hundreds of
    /// folders, and the small ones answer nothing at a glance.
    private static let firstProjects = 20
    private static let firstModels = 8

    @State private var open: String?
    @State private var showsAll = false

    init(
        report: ProjectsReport?, failed: Bool = false, colors: ModelColorMap, year: String?,
        range: Binding<ProjectsRange>, splitWorktrees: Binding<Bool>, onExpand: @escaping () -> Void = {},
        initiallyOpen: String? = nil
    ) {
        self.report = report
        self.failed = failed
        self.colors = colors
        self.year = year
        self._range = range
        self._splitWorktrees = splitWorktrees
        self.onExpand = onExpand
        self._open = State(initialValue: initiallyOpen)
    }

    var body: some View {
        let entries = report?.entries ?? []
        let projects = entries.filter { $0.kind == .project }
        let others = entries.filter { $0.kind != .project }
        let totalCost = entries.reduce(0) { $0 + $1.cost }
        let maxCost = max(projects.map(\.cost).max() ?? 0, 0.000001)
        DashCard(
            "Projects by cost",
            trailing: {
                Text(Self.count(projects.count, splitWorktrees: splitWorktrees)
                    .localized(projects.count, Format.usd(totalCost)))
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
        ) {
            HStack(spacing: 8) {
                SegmentedPicker(
                    selection: $range,
                    options: ProjectsRange.allCases.map { (value: $0, label: $0.label(year: year)) })
                Spacer(minLength: 0)
                Toggle("Split worktrees", isOn: $splitWorktrees)
                    .toggleStyle(.checkbox)
                    .controlSize(.small)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            if report == nil, failed {
                Text("Project usage could not be read. It will be retried.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else if report == nil {
                LoadingLine(title: "Loading…")
            } else if entries.isEmpty {
                Text("No usage in this range")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            } else {
                VStack(spacing: 8) {
                    ForEach(showsAll ? projects : Array(projects.prefix(Self.firstProjects)), id: \.key) { entry in
                        item(entry, share: entry.cost / max(totalCost, 0.000001), bar: entry.cost / maxCost)
                    }
                }
                if !showsAll, projects.count > Self.firstProjects {
                    let rest = projects.dropFirst(Self.firstProjects)
                    Button {
                        showsAll = true
                    } label: {
                        HStack(spacing: 6) {
                            Text("Show %lld more".localized(rest.count))
                            Spacer()
                            Text(Format.compactTokens(rest.reduce(Int64(0)) { $0.saturatingAdding($1.total) }))
                            Text(Format.usd(rest.reduce(0) { $0 + $1.cost }))
                                .frame(minWidth: 56, alignment: .trailing)
                        }
                        .font(.caption2.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
                if !others.isEmpty {
                    Divider()
                    VStack(spacing: 6) {
                        ForEach(others, id: \.key) { otherRow($0) }
                    }
                }
            }
        }
    }

    /// Worktrees on their own are no projects.
    static func count(_ rows: Int, splitWorktrees: Bool) -> String {
        switch (splitWorktrees, rows == 1) {
        case (false, true): "%lld project · %@"
        case (false, false): "%lld projects · %@"
        case (true, true): "%lld folder · %@"
        case (true, false): "%lld folders · %@"
        }
    }

    @ViewBuilder private func item(_ entry: ProjectEntry, share: Double, bar: Double) -> some View {
        let isOpen = open == entry.key
        VStack(spacing: 6) {
            Button {
                withAnimation(.easeOut(duration: 0.15)) { open = isOpen ? nil : entry.key }
                if !isOpen { onExpand() }
            } label: {
                row(entry, share: share, bar: bar, isOpen: isOpen)
            }
            .buttonStyle(.plain)
            .accessibilityValue(DisclosureCopy.value(isOpen: isOpen))
            if isOpen { details(entry) }
        }
    }

    private func row(_ entry: ProjectEntry, share: Double, bar: Double, isOpen: Bool) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Image(systemName: "chevron.right")
                    .font(.system(size: 8, weight: .semibold))
                    .foregroundStyle(.tertiary)
                    .rotationEffect(.degrees(isOpen ? 90 : 0))
                Text(entry.title)
                    .font(.caption)
                    .lineLimit(1)
                    .truncationMode(.middle)
                HStack(spacing: 3) {
                    ForEach(entry.clients.prefix(4), id: \.self) { AgentIconView(clientId: $0, size: 11) }
                }
                Spacer(minLength: 8)
                Text(Format.compactTokens(entry.total))
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.secondary)
                Text(Format.money(tokens: entry.total, cost: entry.cost))
                    .font(.caption.monospacedDigit())
                    .frame(minWidth: 56, alignment: .trailing)
            }
            HStack(spacing: 8) {
                GeometryReader { geo in
                    ZStack(alignment: .leading) {
                        RoundedRectangle(cornerRadius: 2).fill(.quaternary.opacity(0.5))
                        RoundedRectangle(cornerRadius: 2)
                            .fill(Color.accentColor.opacity(0.7))
                            .frame(width: geo.size.width * CGFloat(bar))
                    }
                }
                .frame(height: 5)
                Text(String(format: "%.1f%%", share * 100))
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
                    .frame(width: 38, alignment: .trailing)
            }
            .padding(.leading, 14)
        }
        .contentShape(Rectangle())
    }

    private func details(_ entry: ProjectEntry) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                if let path = entry.path {
                    Text(path)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(path)
                }
                Spacer(minLength: 8)
                if entry.worktrees > 0 {
                    Text((entry.worktrees == 1 ? "%lld worktree" : "%lld worktrees")
                        .localized(entry.worktrees))
                }
                Text("%@ msgs".localized(entry.messages.formatted()))
            }
            .font(.caption2)
            .foregroundStyle(.tertiary)
            ForEach(entry.models.prefix(Self.firstModels), id: \.key) { model in
                modelRow(
                    Color(hex: colors.color(model.provider, model.model)), model.model,
                    tokens: model.total, cost: model.cost)
            }
            if entry.models.count > Self.firstModels {
                let rest = entry.models.dropFirst(Self.firstModels)
                modelRow(
                    .secondary.opacity(0.4),
                    (rest.count == 1 ? "%lld other model" : "%lld other models").localized(rest.count),
                    tokens: rest.reduce(Int64(0)) { $0.saturatingAdding($1.total) },
                    cost: rest.reduce(0) { $0 + $1.cost })
            }
        }
        .padding(.leading, 14)
        .padding(.bottom, 4)
    }

    private func modelRow(_ color: Color, _ name: String, tokens: Int64, cost: Double) -> some View {
        HStack(spacing: 8) {
            Circle().fill(color).frame(width: 6, height: 6)
            Text(name)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer()
            Text(Format.compactTokens(tokens))
                .foregroundStyle(.secondary)
            Text(Format.money(tokens: tokens, cost: cost))
                .frame(minWidth: 56, alignment: .trailing)
        }
        .font(.caption2.monospacedDigit())
    }

    private func otherRow(_ entry: ProjectEntry) -> some View {
        HStack(spacing: 6) {
            Text((entry.kind == .temporary ? "Temporary folders" : "No project recorded").localized)
            Spacer()
            Text(Format.compactTokens(entry.total))
            Text(Format.money(tokens: entry.total, cost: entry.cost))
                .frame(minWidth: 56, alignment: .trailing)
        }
        .font(.caption2.monospacedDigit())
        .foregroundStyle(.secondary)
    }
}

enum ProjectsRange: String, CaseIterable {
    case week, month, year

    /// `year` is nil while the dashboard shows every year.
    func label(year: String?) -> String {
        switch self {
        case .week: "7 days"
        case .month: "30 days"
        case .year: year ?? "All years"
        }
    }

    /// Today is one of the days.
    func firstDay(now: Date = Date(), timeZone: TimeZone = .current) -> String? {
        switch self {
        case .week: Format.dayKey(daysAgo: 6, now: now, timeZone: timeZone)
        case .month: Format.dayKey(daysAgo: 29, now: now, timeZone: timeZone)
        case .year: nil
        }
    }

    /// The clients to count. `inYear` has only the ones used in the dashboard's
    /// year, and the last days may have others. `selected` is nil for all.
    func clients(inYear: [String], selected: [String]?) -> [String] {
        self == .year ? inYear : selected ?? ClientRegistry.usageIds
    }
}

/// What a projects report was asked for.
struct ProjectsRequest: Equatable {
    let range: ProjectsRange
    let year: String?
    let clients: Set<String>
    let splitWorktrees: Bool
}
