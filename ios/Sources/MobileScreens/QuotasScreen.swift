import MobileCore
import SwiftUI

/// Which quota comes first on the home page, and which are shown at all.
public struct QuotasScreen: View {
    let snapshot: QuotaSnapshot
    let palette: ThemePalette
    let context: ThemeContext
    @Binding var choice: QuotaChoice
    /// The reader's own marks by account.
    @Binding var ownMarks: [String: String]
    @State private var marking: QuotaCard?
    @State private var draft = ""

    public init(
        _ snapshot: QuotaSnapshot, _ palette: ThemePalette, _ context: ThemeContext, choice: Binding<QuotaChoice>,
        marks: Binding<[String: String]> = .constant([:])
    ) {
        self.snapshot = snapshot
        self.palette = palette
        self.context = context
        self._choice = choice
        self._ownMarks = marks
    }

    private var readings: [WindowReading] { snapshot.readings(now: context.now) }
    /// With text this large a name does not fit on one line beside its figure.
    private var wrapsNames: Bool { context.typeScale > 1.3 }

    public var body: some View {
        let readings = readings
        ScreenPage(context: context, palette: palette, top: 14, bottom: 14) {
            first(readings)
            VStack(alignment: .leading, spacing: 26) {
                ForEach(snapshot.cards) { card in group(card, readings.filter { $0.cardID == card.id }) }
            }
            .padding(.top, 26)
            Text(Copy.quotasShownNote).font(context.font(13)).foregroundStyle(palette.secondary)
                .fixedSize(horizontal: false, vertical: true).padding(.top, 26)
        }
        .alert(Copy.ownMark, isPresented: Binding { marking != nil } set: { if !$0 { marking = nil } }, presenting: marking) { card in
            TextField(AccountMarks(snapshot)[card.id] ?? "", text: $draft)
            Button(Copy.done) { ownMarks[card.id] = AccountMarks.clean(draft) }
            Button(Copy.cancel, role: .cancel) {}
        } message: { card in
            Text([card.accountName, Copy.ownMarkNote].compactMap(\.self).joined(separator: "\n"))
        }
    }

    /// The letter that stands for this account on widgets, and the way to
    /// another. Beside the address, since this is where one is matched to the other.
    @ViewBuilder private func markButton(_ card: QuotaCard) -> some View {
        if let mark = AccountMarks(snapshot, own: ownMarks)[card.id] {
            Button {
                draft = ownMarks[card.id] ?? ""
                marking = card
            } label: {
                // The space beside it as well: a near miss must not hide the account.
                badge(mark).frame(minHeight: 44).padding(.trailing, Self.gap).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(Copy.ownMark).accessibilityValue(mark)
        }
    }

    private func badge(_ mark: String) -> some View {
        Text(mark).font(context.font(15, .semibold)).foregroundStyle(palette.accent)
            .padding(.horizontal, 8).frame(minWidth: 30, minHeight: 28)
            .background(palette.accent.opacity(0.14), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    // MARK: The main one

    private func first(_ readings: [WindowReading]) -> some View {
        let chosen = readings.filter(choice.shows).first { $0.id == choice.focus }
        let card = snapshot.cards.first { $0.id == chosen?.cardID }
        return VStack(alignment: .leading, spacing: 8) {
            Text(Copy.comesFirst).font(context.font(13)).foregroundStyle(palette.secondary)
            HStack(spacing: 10) {
                if let chosen { ProviderIcon(chosen.provider, size: 28, edge: palette.hairline) }
                VStack(alignment: .leading, spacing: 1) {
                    Text(chosen.map(Copy.title) ?? Copy.mostPressing).font(context.font(17, .medium)).lineLimit(2)
                    if let card { account(card) } else {
                        Text(Copy.starHint).font(context.font(13)).foregroundStyle(palette.secondary)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                // Also while the chosen one has no reading: it comes back with it.
                if choice.focus != nil {
                    Button { withAnimation(.change) { choice.focus = nil } } label: {
                        Text(Copy.backToAutomatic).font(context.font(15)).foregroundStyle(palette.accent)
                            .frame(minHeight: 44).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
            .frame(minHeight: 44)
        }
    }

    /// Under the account's icon.
    private func star(_ reading: WindowReading) -> some View {
        let isFirst = choice.focus == reading.id
        return Button { withAnimation(.change) { choice.star(reading) } } label: {
            Image(systemName: isFirst ? "star.fill" : "star")
                .font(context.font(15)).foregroundStyle(isFirst ? palette.accent : palette.dim)
                .contentTransition(.symbolEffect(.replace))
                .frame(width: 28, height: 44).padding(.trailing, 10)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(Copy.comesFirst + ", " + Copy.title(reading))
        .accessibilityAddTraits(isFirst ? .isSelected : [])
    }

    // MARK: What is shown

    private func group(_ card: QuotaCard, _ readings: [WindowReading]) -> some View {
        let isOn = !choice.hidden.contains(card.id)
        let mark = AccountMarks(snapshot, own: ownMarks)[card.id]
        return VStack(alignment: .leading, spacing: 0) {
            row(isOn, Copy.provider(card.provider) + (card.accountName.map { ", " + $0 } ?? "")) { choice.toggle(card.id) } label: {
                ProviderIcon(card.provider, size: 28, edge: palette.hairline).grayscale(isOn ? 0 : 1)
                VStack(alignment: .leading, spacing: 1) {
                    Text(Copy.provider(card.provider)).font(context.font(17, .medium))
                    account(card)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if let mark { badge(mark).hidden() }
            }
            // Over the room that the row keeps for it, for a button cannot stand
            // inside another. Both grow with the text.
            .overlay(alignment: .trailing) {
                HStack(spacing: 0) {
                    markButton(card)
                    check(isOn).hidden()
                }
            }
            if isOn {
                ForEach(readings) { reading in
                    Rectangle().fill(palette.hairline).frame(height: 0.5).padding(.leading, 38)
                    HStack(spacing: 0) {
                        star(reading)
                        row(!choice.hidden.contains(reading.id), Copy.title(reading)) { choice.toggle(reading, of: card) } label: {
                            windowName(Copy.window(reading))
                            Spacer(minLength: 0)
                            Text(Copy.percent(reading)).font(context.font(15)).monospacedDigit().fixedSize()
                                .foregroundStyle(palette.secondary)
                        }
                    }
                }
                if let credits = card.credits {
                    Rectangle().fill(palette.hairline).frame(height: 0.5).padding(.leading, 38)
                    Text(Copy.credits(credits)).font(context.font(15)).foregroundStyle(palette.secondary)
                        .frame(minHeight: 44).padding(.leading, 38)
                }
            }
        }
    }

    /// "Claude/GPT · Weekly" goes on two lines at its dot, not within a word.
    @ViewBuilder private func windowName(_ name: String) -> some View {
        let whole = Text(name).font(context.font(15)).lineLimit(1)
        if wrapsNames {
            ViewThatFits(in: .horizontal) {
                whole
                VStack(alignment: .leading, spacing: 1) {
                    ForEach(name.components(separatedBy: " \u{B7} "), id: \.self) { line($0, 15) }
                }
            }
        } else {
            whole.minimumScaleFactor(0.8)
        }
    }

    /// A little smaller before a word or an address is broken.
    private func line(_ text: String, _ size: CGFloat) -> some View {
        ViewThatFits(in: .horizontal) {
            ForEach([1, 0.92, 0.85], id: \.self) { Text(text).font(context.font(size * $0)).lineLimit(1) }
            Text(text).font(context.font(size)).lineLimit(3).multilineTextAlignment(.leading)
        }
    }

    /// The address and the folder both: the folder is what tells two logins
    /// with one address apart. Without room the plan is cut off first.
    @ViewBuilder private func account(_ card: QuotaCard) -> some View {
        let more = [card.account == nil ? nil : card.folder, card.plan].compactMap(\.self)
        if wrapsNames {
            VStack(alignment: .leading, spacing: 1) {
                ForEach([card.accountName].compactMap(\.self) + more, id: \.self) { line($0, 13) }
            }
            .foregroundStyle(palette.secondary)
        } else if card.accountName != nil || !more.isEmpty {
            HStack(spacing: 0) {
                if let name = card.accountName {
                    Text(name + (more.isEmpty ? "" : " \u{B7} ")).layoutPriority(1)
                }
                Text(more.joined(separator: " \u{B7} "))
            }
            .font(context.font(13)).foregroundStyle(palette.secondary).lineLimit(1)
        }
    }

    private static let gap: CGFloat = 10
    private func check(_ isOn: Bool) -> some View {
        Image(systemName: isOn ? "checkmark.circle.fill" : "circle")
            .font(context.font(20)).foregroundStyle(isOn ? palette.accent : palette.dim)
            .contentTransition(.symbolEffect(.replace))
    }

    private func row(
        _ isOn: Bool, _ name: String, _ toggle: @escaping () -> Void, @ViewBuilder label: () -> some View
    ) -> some View {
        Button { withAnimation(.change) { toggle() } } label: {
            HStack(spacing: Self.gap) {
                HStack(spacing: Self.gap) { label() }.frame(maxWidth: .infinity, alignment: .leading)
                check(isOn)
            }
            .foregroundStyle(isOn ? palette.ink : palette.secondary)
            .frame(minHeight: 44).contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(name).accessibilityValue(isOn ? Copy.show : "")
        .accessibilityAddTraits(isOn ? [.isButton, .isSelected] : .isButton)
    }
}
