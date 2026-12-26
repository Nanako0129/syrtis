import MobileCore
import SwiftUI

/// Everything known about one quota, as a plain list.
public struct WatchFacts: View {
    let reading: WindowReading
    let card: QuotaCard?
    let now: Date
    let look: WatchLook
    @Binding var isPinned: Bool

    public init(_ reading: WindowReading, _ card: QuotaCard?, now: Date, _ look: WatchLook, isPinned: Binding<Bool>) {
        _isPinned = isPinned
        self.reading = reading
        self.card = card
        self.now = now
        self.look = look
    }

    public var body: some View {
        List {
            Text("\(Copy.who(reading)) \(Copy.windowName(reading))").font(.headline)
            Text("\(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: now))")
            Toggle(isOn: $isPinned) {
                Text(Copy.pinOnWatch)
                Text(isPinned ? Copy.pinnedOnWatch : Copy.followsPhone).font(.system(size: 12)).foregroundStyle(.secondary)
            }
            .tint(look.palette.switchOn)
            Text(Copy.verdict(reading, now: now)).foregroundStyle(look.tone(reading))
            ForEach([Copy.resetLine(reading, now: now), Copy.gap(reading), Copy.pace(reading), card?.plan].compactMap(\.self), id: \.self) {
                Text($0)
            }
            // The wearer opened this page; with the wrist down it is covered.
            if let account = card?.accountName { Text(account).privacySensitive() }
            Text(Copy.updatedAt(reading.readAt, now: now)).foregroundStyle(.secondary)
        }
        .font(.system(size: 15))
    }
}

/// A page without figures.
public struct WatchNote: View {
    let title: String
    let hint: String?
    let look: WatchLook
    public init(_ title: String, _ hint: String?, _ look: WatchLook) {
        self.title = title
        self.hint = hint
        self.look = look
    }
    public var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title).font(.system(size: 17, weight: .semibold)).foregroundStyle(look.palette.ink)
            if let hint { Text(hint).font(.system(size: 14)).foregroundStyle(look.palette.secondary) }
        }
        .minimumScaleFactor(0.7).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading).padding(.horizontal, 8)
    }
}
