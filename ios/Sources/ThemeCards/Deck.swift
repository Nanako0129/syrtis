import MobileCore
import SwiftUI

/// Card edges standing behind a face card. The strip of height `edges` above
/// the face is the scale: its top is 100%, the face's top is 0%, and the level
/// card's edge sits exactly at `level`.
struct Deck: View {
    /// Percent left; nil draws every card empty.
    var level: Double?
    var edges: CGFloat
    /// Percent between neighbouring cards.
    var step: Double = 4
    var radius: CGFloat = 32
    /// How much narrower the farthest card is, on each side.
    var inset: CGFloat = 26
    var style: DeckStyle
    /// The face runs out of the bottom of its frame instead of closing.
    var bleeds = false
    var hasFace = true
    /// How many of the cards have risen, 0...1.
    var reveal = 1.0
    /// Holds the level card's edge back until every card stands.
    var edgeComesLast = false

    private static let hairline: CGFloat = 0.9
    private static let edgeLine: CGFloat = 1.5

    var body: some View {
        Tween(Self.drawn(level ?? 0), reveal) { level, reveal in
            Canvas { context, size in
                context.drawLayer { draw(in: &$0, size, level: self.level == nil ? 0 : level, reveal: reveal) }
            }
        }
        .accessibilityHidden(true)
    }

    /// What reads as 0% leaves no card: the page says it is used up.
    nonisolated static func drawn(_ level: Double) -> Double { level.rounded() == 0 ? 0 : level }

    /// Percentages of the cards to draw above and at or below the level, each
    /// from the farthest card forward. A card that would touch its neighbour
    /// is left out; the level card never is.
    static func cards(level: Double, step: Double) -> (spent: [Double], left: [Double]) {
        var spent = Array(stride(from: level + step, to: 100 - step * 0.45, by: step))
        if level < 100 { spent.append(100) }
        var left: [Double] = level > 0 ? [level] : []
        left += stride(from: level - step, to: step * 0.3, by: -step)
        return (spent.reversed(), left)
    }

    /// Where each card's top stands, from the farthest forward. The nearest
    /// rises first, and each next one from behind the card in front of it.
    private static func tops(_ cards: [Double], _ reveal: Double) -> [Double] {
        var top = 0.0
        return cards.reversed().enumerated().map { index, percent in
            top += (percent - top) * Motion.stagger(reveal, index, of: cards.count, share: 0.3)
            return top
        }.reversed()
    }

    private func draw(in layer: inout GraphicsContext, _ size: CGSize, level: Double, reveal: Double) {
        let half = Self.edgeLine / 2
        func y(_ percent: Double) -> CGFloat { half + (edges - half) * (100 - percent) / 100 }
        // Each card replaces what it covers, so the edges stay clean even when
        // the cards themselves are transparent.
        func put(_ path: Path, _ fill: Color, _ line: Color, _ width: CGFloat) {
            layer.blendMode = .destinationOut
            layer.fill(path, with: .color(.black))
            layer.blendMode = .normal
            layer.fill(path, with: .color(fill))
            layer.stroke(path, with: .color(line), lineWidth: width)
        }
        func card(_ percent: Double, top: Double, _ fill: Color, _ line: Color, _ width: CGFloat) {
            guard top > 0 else { return }
            // Its width tells how far back it stands, risen or not.
            let side = half + inset * percent / 100
            put(
                Self.card(
                    CGRect(
                        x: side, y: y(top), width: size.width - side * 2,
                        height: edges - y(top) + min(radius * 1.2, size.height - edges)),
                    radius),
                fill, line, width)
        }

        let (spent, left) = Self.cards(level: level, step: step)
        let tops = Self.tops(spent + left, edgeComesLast ? min(reveal / 0.75, 1) : reveal)
        let edge = edgeComesLast ? style.edge.opacity(max(0, reveal - 0.75) / 0.25) : style.edge
        for (percent, top) in zip(spent, tops) {
            card(percent, top: top, style.emptyFill, style.emptyLine, Self.hairline)
        }
        // The fade covers a fixed depth, so two or three cards left are still
        // the strong end of it.
        let depth = max(Double(left.count), 32 / step)
        for (index, percent) in left.enumerated() {
            let t = Double(index) / depth
            card(
                percent, top: tops[spent.count + index], style.fillNear.mix(with: style.fillFar, by: t),
                index == 0 ? edge : style.lineNear.mix(with: style.lineFar, by: t),
                index == 0 ? Self.edgeLine : Self.hairline)
        }
        guard hasFace else { return }
        let bottom = bleeds ? size.height + radius : size.height - half
        let face = CGRect(x: half, y: edges, width: size.width - half * 2, height: bottom - edges)
        put(
            Path(roundedRect: face, cornerRadius: min(radius, face.height / 2), style: .circular),
            style.face, style.rim, Self.hairline)
    }

    /// Open at the bottom, where the card in front hides it.
    private static func card(_ rect: CGRect, _ radius: CGFloat) -> Path {
        let r = min(radius, rect.width / 2, rect.height)
        var path = Path()
        path.move(to: CGPoint(x: rect.minX, y: rect.maxY))
        path.addLine(to: CGPoint(x: rect.minX, y: rect.minY + r))
        path.addArc(
            center: CGPoint(x: rect.minX + r, y: rect.minY + r), radius: r, startAngle: .degrees(180),
            endAngle: .degrees(270), clockwise: false)
        path.addLine(to: CGPoint(x: rect.maxX - r, y: rect.minY))
        path.addArc(
            center: CGPoint(x: rect.maxX - r, y: rect.minY + r), radius: r, startAngle: .degrees(270),
            endAngle: .degrees(0), clockwise: false)
        path.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY))
        return path
    }
}

/// "48%" with a smaller sign, or a dash when nothing is known.
struct Figure: View {
    let reading: WindowReading?
    let size: CGFloat
    let color: Color
    var signScale: CGFloat = 0.54

    /// Height as a share of the point size; a dash needs less than digits.
    static func height(_ reading: WindowReading?) -> CGFloat { reading?.remaining == nil ? 0.36 : 0.74 }

    var body: some View {
        let digits = reading?.shownPercent.map(String.init)
        HStack(alignment: .firstTextBaseline, spacing: size * 0.05) {
            Text(digits ?? "—").tracking(-size * 0.035)
                .font(.system(size: digits == nil ? size * 0.5 : size, weight: .light))
                .rolling(reading?.remaining)
            if digits != nil { Text(verbatim: "%").font(.system(size: size * signScale, weight: .light)) }
        }
        .foregroundStyle(color).lineLimit(1).fixedSize()
        // The line box is taller than the digits; layouts here measure from
        // the digits.
        .frame(height: size * Self.height(reading))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(reading.map(Copy.percent) ?? "—")
    }
}

/// A list drawn as overlapping cards: each row's card tucks under the next.
struct CardStack<Item: Identifiable, Row: View>: View {
    let items: [Item]
    let palette: ThemePalette
    var minRow: CGFloat = 44
    var radius: CGFloat = 20
    @ViewBuilder let row: (Item) -> Row

    var body: some View {
        VStack(spacing: 0) {
            ForEach(items) { item in
                let isLast = item.id == items.last?.id
                row(item)
                    .padding(.horizontal, 21)
                    .frame(maxWidth: .infinity, minHeight: minRow)
                    .background {
                        UnevenRoundedRectangle(
                            topLeadingRadius: radius, bottomLeadingRadius: isLast ? radius : 0,
                            bottomTrailingRadius: isLast ? radius : 0, topTrailingRadius: radius,
                            style: .circular
                        )
                        .fill(palette.surface).stroke(palette.hairline, lineWidth: 0.9)
                        // Just past the next card's round corners: any deeper
                        // and it would show below the last card's.
                        .padding(.bottom, isLast ? 0 : -(radius + 1))
                    }
            }
        }
    }
}
