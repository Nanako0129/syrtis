import MobileCore
import SwiftUI

/// The computer that writes to iCloud and the ones that reach the phone through
/// it, each with what it spent today.
public struct DevicesScreen: View {
    let model: DevicesModel
    let theme: any MobileTheme
    let context: ThemeContext
    let openAppearance: () -> Void
    let chooseSource: (String) -> Void
    let deleteAll: (() -> Void)?
    @State private var opened: String?

    public init(
        _ model: DevicesModel, _ theme: any MobileTheme, _ context: ThemeContext,
        openAppearance: @escaping () -> Void, chooseSource: @escaping (String) -> Void = { _ in },
        deleteAll: (() -> Void)? = nil
    ) {
        self.deleteAll = deleteAll
        self.chooseSource = chooseSource
        self.model = model
        self.theme = theme
        self.context = context
        self.openAppearance = openAppearance
    }

    private var palette: ThemePalette { theme.palette(context.scheme) }
    private var devices: [DevicesModel.Device] {
        model.devices.filter(\.isSource) + model.devices.filter { !$0.isSource }
    }
    private var largest: CGFloat { context.prefersList ? 84 : 176 }
    /// Sample data was never synced. The shell labels it as a sample above every
    /// tab, so only an offline computer is worth a line here.
    private var hasStatus: Bool { model.isStale || !model.isDemo }
    /// Right of the smaller discs, for the line that ties them to the source.
    private let trunk: CGFloat = 26

    public var body: some View {
        // The title's 44-point button row starts above the text line.
        ScreenPage(context: context, palette: palette, top: -4, bottom: 8) {
            VStack(alignment: .leading, spacing: 0) {
                header
                if hasStatus { status.padding(.top, 14) }
                if model.sources.count > 1 { sourcePicker.padding(.top, 6) }
                VStack(alignment: .leading, spacing: 38) {
                    ForEach(devices) { device in
                        Button { opened = device.id } label: { row(device).contentShape(Rectangle()) }
                            .buttonStyle(.plain)
                            .popover(
                                isPresented: Binding { opened == device.id } set: { if !$0 { opened = nil } }
                            ) { more(device) }
                    }
                }
                .padding(.top, 34)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .backgroundPreferenceValue(Spots.self) { spots in
                GeometryReader { proxy in
                    let frames = spots.mapValues { proxy[$0] }
                    Tween(context.motion.reveal) { reveal in
                        Canvas { canvas, size in drawLinks(frames, size, reveal, &canvas) }
                    }
                }
                .accessibilityHidden(true)
            }
            Color.clear.fillsPage(28...2000)
            if !model.isDemo {
                Text(Copy.onlySource(model.sourceName)).font(context.font(13))
                    .foregroundStyle(palette.secondary)
                if let deleteAll {
                    Button(action: deleteAll) {
                        Text(Copy.deleteAll).font(context.font(13)).foregroundStyle(palette.critical)
                            .frame(minHeight: 44).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
    }

    private func more(_ device: DevicesModel.Device) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(device.name).font(.headline)
            if device.state != .unread {
                Text(Copy.ofAllComputers(device.share))
                Text("\(Copy.today(model.today)) \(model.text(device.value)), \(device.otherText)")
            }
            Text(Copy.updated(device.updatedAt, now: model.now, device.state)).foregroundStyle(.secondary)
        }
        .font(.subheadline).monospacedDigit().padding().presentationCompactAdaptation(.popover)
    }

    private var header: some View {
        HStack {
            Text(Copy.devicesTab).font(context.font(15, .medium)).accessibilityAddTraits(.isHeader)
            Spacer(minLength: 12)
            Button(action: openAppearance) {
                HStack(spacing: 4) {
                    Text(Copy.appearance)
                    Image(systemName: "chevron.right").font(context.font(11, .medium))
                }
                .font(context.font(15)).foregroundStyle(palette.accent)
                .frame(minHeight: 44).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
    }

    /// Which computer the whole app shows. Their figures are never added up.
    private var sourcePicker: some View {
        let label = HStack(spacing: 4) {
            Text(Copy.showing(model.sourceName))
            Image(systemName: "chevron.up.chevron.down").font(context.font(11, .medium))
        }
        .font(context.font(15)).foregroundStyle(palette.accent)
        .frame(minHeight: 44).contentShape(Rectangle())
        return Group {
            if context.isStatic {
                label
            } else {
                Menu {
                    Picker(Copy.devicesTab, selection: Binding { model.sourceID } set: { chooseSource($0) }) {
                        ForEach(model.sources) { Text(verbatim: Copy.computer($0.name)).tag($0.id) }
                    }
                } label: { label }
            }
        }
    }

    private var status: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(
                model.isStale
                    ? Copy.headline(.stale, nil, source: model.sourceName, now: context.now) : Copy.iCloudSynced
            )
                .font(context.font(28, .light))
                .fixedSize(horizontal: false, vertical: true)
                .anchorPreference(key: Spots.self, value: .bounds) { [Spots.status: $0] }
            Group {
                Text(Copy.updated(model.syncedAt, now: model.now))
                if model.isStale, let line = Copy.waitingLine(.stale) { Text(line) }
            }
            .font(context.font(13)).foregroundStyle(palette.secondary)
        }
        .accessibilityElement(children: .combine)
    }

    private func row(_ device: DevicesModel.Device) -> some View {
        HStack(alignment: .center, spacing: 0) {
            VStack(alignment: .leading, spacing: 2) {
                Text(device.name).font(context.font(17)).lineLimit(2)
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .firstTextBaseline, spacing: 5) { today(device) }
                    VStack(alignment: .leading, spacing: 0) { today(device) }
                }
                Group {
                    Text(device.isSource ? Copy.deviceSource : Copy.deviceVia(model.sourceName))
                    Text(Copy.updated(device.updatedAt, now: model.now, device.state))
                }
                .font(context.font(13)).foregroundStyle(palette.secondary)
                .fixedSize(horizontal: false, vertical: true)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityElement(children: .combine)
            disc(device).padding(.leading, 12).padding(.trailing, device.isSource ? 0 : trunk)
        }
    }

    @ViewBuilder private func today(_ device: DevicesModel.Device) -> some View {
        Text(Copy.today(model.today)).font(context.font(13)).foregroundStyle(palette.secondary)
            .lineLimit(1)
        Text(device.state == .unread ? "\u{2013}" : model.text(device.value)).font(context.font(24, .light)).lineLimit(1)
    }

    /// Area is today's cost. Every ring encloses the same amount more than the
    /// one inside it, on every disc.
    private func disc(_ device: DevicesModel.Device) -> some View {
        let most = max(model.devices.map(\.value).max() ?? 0, 0.01)
        return Tween(max(largest * sqrt(device.value / most), 7), context.motion.reveal) { size, reveal in
            Canvas { canvas, _ in
                // The source fills before the ones it passes on.
                drawRings(device, size, device.isSource ? reveal.part(0, 0.6) : reveal.part(0.25, 0.85), &canvas)
            }
            .frame(width: size, height: size)
            .anchorPreference(key: Spots.self, value: .bounds) { [device.id: $0] }
        }
        .accessibilityHidden(true)
    }

    private func drawRings(
        _ device: DevicesModel.Device, _ size: CGFloat, _ reveal: Double, _ canvas: inout GraphicsContext
    ) {
        let rings = context.prefersList ? 8.0 : 18.0
        let tone = model.isStale ? palette.dim : palette.line
        let radius = size / 2 - 1
        let step = (largest / 2 - 1) / sqrt(rings)
        // By distance and not by count: the outer rings lie closer together.
        func shown(_ ring: CGFloat) -> Double {
            let start = 0.65 * ring / radius
            return reveal.part(start, start + 0.35)
        }
        var index = 1.0
        while step * sqrt(index) < radius - 1.2 {
            let inner = step * sqrt(index)
            // Off centre by less than the distance between rings, which
            // gives the disc a direction without making the rings touch.
            let drift = (radius - inner) * 0.3
            let share = inner / (largest / 2)
            canvas.stroke(
                circle(CGPoint(x: size / 2 - drift * 0.8, y: size / 2 + drift * 0.6), inner),
                with: .color(tone.opacity((0.45 + 0.5 * share) * shown(inner))), lineWidth: 0.8)
            index += 1
        }
        canvas.stroke(
            circle(CGPoint(x: size / 2, y: size / 2), radius),
            with: .color((device.isSource && !model.isStale ? palette.ink : tone).opacity(shown(radius))),
            lineWidth: device.isSource ? 1.4 : 1.1)
    }

    private func drawLinks(
        _ frames: [String: CGRect], _ size: CGSize, _ reveal: Double, _ canvas: inout GraphicsContext
    ) {
        guard let source = devices.first, source.isSource, let disc = frames[source.id] else { return }
        let radius = disc.width / 2 - 1
        let tone = model.isStale ? palette.dim : palette.line

        // From the word "synced" to the computer it is synced with. An offline
        // computer has no such line.
        if !model.isStale, !context.prefersList, let text = frames[Spots.status] {
            let end = CGPoint(x: disc.midX + radius * 0.5, y: disc.midY - radius * 0.866)
            let bend = CGPoint(x: end.x - (end.y - text.midY) * 0.55, y: text.midY)
            if bend.x - text.maxX > 34 {
                var leader = Path()
                leader.move(to: CGPoint(x: text.maxX + 18, y: text.midY))
                leader.addLine(to: bend)
                leader.addLine(to: end)
                canvas.stroke(leader.drawn(reveal.part(0.4, 0.75)), with: .color(palette.ink), lineWidth: 0.8)
                canvas.fill(circle(end, 2.6), with: .color(palette.ink.opacity(reveal.part(0.7, 0.8))))
            }
        }

        let others = devices.dropFirst().compactMap { frames[$0.id] }
        guard let last = others.last else { return }
        let x = size.width - 6
        let reach = radius - 6
        let start = CGPoint(x: x, y: disc.midY + (reach > 0 ? sqrt(radius * radius - reach * reach) : radius))
        let dots = StrokeStyle(lineWidth: 1.3, lineCap: .round, dash: [0.1, 5])
        let along = reveal.part(0.55, 1)
        var trunk = Path()
        trunk.move(to: CGPoint(x: x, y: start.y + 6))
        trunk.addLine(to: CGPoint(x: x, y: last.midY - 10))
        trunk.addQuadCurve(to: CGPoint(x: x - 10, y: last.midY), control: CGPoint(x: x, y: last.midY))
        trunk.addLine(to: CGPoint(x: last.maxX + 5, y: last.midY))
        var line = trunk.drawn(along)
        let length = last.midY - start.y + x - last.maxX
        for other in others.dropLast() {
            // Leaves when the trunk comes past and arrives with it.
            var branch = Path()
            branch.move(to: CGPoint(x: x - 5, y: other.midY))
            branch.addLine(to: CGPoint(x: other.maxX + 5, y: other.midY))
            line.addPath(branch.drawn(along.part((other.midY - start.y) / length, 1)))
        }
        canvas.stroke(line, with: .color(tone), style: dots)
        canvas.fill(circle(start, 2.2), with: .color(tone.opacity(along.part(0, 0.15))))
        for other in others where other.width > 12 {
            canvas.fill(
                circle(CGPoint(x: other.maxX - 1, y: other.midY), 2.2),
                with: .color(tone.opacity(along.part(0.85, 1))))
        }
    }
}

private func circle(_ center: CGPoint, _ radius: CGFloat) -> Path {
    Path(ellipseIn: CGRect(x: center.x - radius, y: center.y - radius, width: radius * 2, height: radius * 2))
}

/// Where the status text and each disc ended up, by device id.
private struct Spots: PreferenceKey {
    static let status = "\u{1F}status"
    static var defaultValue: [String: Anchor<CGRect>] { [:] }
    static func reduce(value: inout [String: Anchor<CGRect>], nextValue: () -> [String: Anchor<CGRect>]) {
        value.merge(nextValue()) { $1 }
    }
}
