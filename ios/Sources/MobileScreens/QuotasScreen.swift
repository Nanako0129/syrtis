import MobileCore
import SwiftUI

/// Which quota comes first on the home page, and which are shown at all.
public struct QuotasScreen: View {
    let snapshot: QuotaSnapshot
    let palette: ThemePalette
    let context: ThemeContext
    @Binding var choice: QuotaChoice

    public init(_ snapshot: QuotaSnapshot, _ palette: ThemePalette, _ context: ThemeContext, choice: Binding<QuotaChoice>) {
        self.snapshot = snapshot
        self.palette = palette
        self.context = context
        self._choice = choice
    }

    private var readings: [WindowReading] { snapshot.readings(now: context.now) }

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
    }

    // MARK: The main one

    private func first(_ readings: [WindowReading]) -> some View {
        let shown = readings.filter(choice.shows)
        let chosen = shown.first { $0.id == choice.focus }
        let label = HStack(spacing: 5) {
            Text(chosen.map(name) ?? Copy.mostPressing).lineLimit(1).truncationMode(.middle)
            Image(systemName: "chevron.up.chevron.down").font(context.font(11, .medium))
        }
        .font(context.font(15)).foregroundStyle(palette.accent)
        .frame(minHeight: 32).contentShape(Rectangle())
        return VStack(alignment: .leading, spacing: 0) {
            Text(Copy.comesFirst).font(context.font(17))
            if context.isStatic {
                label
            } else {
                Menu {
                    Picker(Copy.comesFirst, selection: Binding { chosen?.id } set: { choice.focus = $0 }) {
                        Text(Copy.mostPressing).tag(String?.none)
                        ForEach(shown) { Text(name($0)).tag(String?.some($0.id)) }
                    }
                } label: { label }
            }
        }
    }

    private func name(_ reading: WindowReading) -> String {
        [Copy.title(reading), reading.account].compactMap(\.self).joined(separator: " \u{B7} ")
    }

    // MARK: What is shown

    private func group(_ card: QuotaCard, _ readings: [WindowReading]) -> some View {
        let isOn = !choice.hidden.contains(card.id)
        return VStack(alignment: .leading, spacing: 0) {
            row(isOn, card.id, Copy.provider(card.provider) + (card.accountName.map { ", " + $0 } ?? "")) {
                ProviderIcon(card.provider, size: 28, edge: palette.hairline).grayscale(isOn ? 0 : 1)
                VStack(alignment: .leading, spacing: 1) {
                    Text(Copy.provider(card.provider)).font(context.font(17, .medium))
                    if let account = account(card) {
                        Text(account).font(context.font(13)).foregroundStyle(palette.secondary)
                            .lineLimit(1).truncationMode(.middle)
                    }
                }
            }
            if isOn {
                ForEach(readings) { reading in
                    Rectangle().fill(palette.hairline).frame(height: 0.5).padding(.leading, 38)
                    row(!choice.hidden.contains(reading.id), reading.id, Copy.title(reading)) {
                        Text(Copy.window(reading)).font(context.font(15)).lineLimit(1)
                        Spacer(minLength: 8)
                        Text(Copy.percent(reading)).font(context.font(15)).monospacedDigit()
                            .foregroundStyle(palette.secondary)
                    }
                    .padding(.leading, 38)
                }
            }
        }
    }

    /// The address and the folder both: the folder is what tells two logins
    /// with one address apart.
    private func account(_ card: QuotaCard) -> String? {
        let parts = [card.accountName, card.account == nil ? nil : card.folder, card.plan].compactMap(\.self)
        return parts.isEmpty ? nil : parts.joined(separator: " \u{B7} ")
    }

    private func row(_ isOn: Bool, _ id: String, _ name: String, @ViewBuilder _ label: () -> some View) -> some View {
        Button { withAnimation(.change) { choice.toggle(id) } } label: {
            HStack(spacing: 10) {
                HStack(spacing: 10) { label() }.frame(maxWidth: .infinity, alignment: .leading)
                Image(systemName: isOn ? "checkmark.circle.fill" : "circle")
                    .font(context.font(20)).foregroundStyle(isOn ? palette.accent : palette.dim)
                    .contentTransition(.symbolEffect(.replace))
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
