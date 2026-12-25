import MobileCore
import SwiftUI

/// What the phone shows while it has nothing to show, and what to do about it.
public struct SetupScreen: View {
    let theme: any MobileTheme
    let context: ThemeContext
    let reason: SetupReason
    let tryDemo: () -> Void
    public init(
        _ theme: any MobileTheme, _ context: ThemeContext, reason: SetupReason = .notStarted,
        tryDemo: @escaping () -> Void
    ) {
        self.reason = reason
        self.theme = theme
        self.context = context
        self.tryDemo = tryDemo
    }

    private var palette: ThemePalette { theme.palette(context.scheme) }

    public var body: some View {
        ScreenPage(context: context, palette: palette) {
            waiting.fillsPage(230...460)
            Text(title).font(context.font(30, .light)).lineSpacing(3)
                .fixedSize(horizontal: false, vertical: true).accessibilityAddTraits(.isHeader)
            VStack(alignment: .leading, spacing: 18) {
                ForEach(Array(reason.steps.enumerated()), id: \.offset) { index, item in
                    step(index + 1, item.title, item.detail)
                }
            }
            .padding(.top, 26)
            Button(action: tryDemo) {
                Text(Copy.tryDemo).font(context.font(17)).foregroundStyle(palette.accent)
                    .padding(.horizontal, 16).padding(.vertical, 8)
                    .frame(maxWidth: .infinity, minHeight: 50)
                    .overlay { Capsule().strokeBorder(palette.secondary.opacity(0.55), lineWidth: 1) }
                    .contentShape(Capsule())
            }
            .buttonStyle(.plain).padding(.top, 30)
            Text(Copy.setupPrivacy).font(context.font(13)).foregroundStyle(palette.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 16).padding(.bottom, 8)
        }
    }

    /// Broken after its comma, where both halves are a phrase of their own.
    private var title: String {
        for comma in ["，", ", "] {
            if let range = reason.title.range(of: comma) {
                return reason.title.replacingCharacters(
                    in: range, with: comma.trimmingCharacters(in: .whitespaces) + "\n")
            }
        }
        return reason.title
    }

    private func step(_ number: Int, _ title: String, _ detail: String) -> some View {
        HStack(alignment: .top, spacing: 14) {
            if reason.steps.count > 1 {
                Text(String(number)).font(context.font(32, .light)).foregroundStyle(palette.accent)
                    .frame(width: context.scaled(32) * 0.6, alignment: .leading)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(context.font(17))
                Text(detail).font(context.font(13)).foregroundStyle(palette.secondary)
            }
            .fixedSize(horizontal: false, vertical: true)
        }
        .accessibilityElement(children: .combine)
    }

    /// Seconds between two swells of the rings.
    private static let period = 6.0

    /// Dotted rings that thin out toward the edges: nothing has arrived yet. A
    /// swell too slight to demand attention passes outward through them.
    private var waiting: some View {
        GeometryReader { proxy in
            let center = CGPoint(x: proxy.size.width * 0.6, y: proxy.size.height * 0.54)
            let inner = 64 * min(context.typeScale, 1.3)
            Drift(context) { seconds in
                Canvas { canvas, _ in
                    canvas.translateBy(
                        x: center.x + ThemeContext.margin, y: center.y + context.insets.top)
                    drawRings(inner, seconds / Self.period, &canvas)
                }
            }
            // Out to the screen's edges, under the status bar.
            .frame(
                width: context.size.width, height: proxy.size.height + context.insets.top,
                alignment: .topLeading
            )
            .mask {
                LinearGradient(
                    stops: [.init(color: .black, location: 0.82), .init(color: .clear, location: 0.98)],
                    startPoint: .top, endPoint: .bottom)
            }
            .offset(x: -ThemeContext.margin, y: -context.insets.top)
            .accessibilityHidden(true)
            // Only then is it the Mac that is waited for.
            if reason == .notStarted {
                Text(Copy.headline(.empty, nil, source: "", now: context.now)).font(context.font(17))
                    .multilineTextAlignment(.center).frame(width: inner * 2 - 22)
                    .position(center)
            }
        }
    }

    private func drawRings(_ inner: CGFloat, _ periods: Double, _ canvas: inout GraphicsContext) {
        let phase = periods - periods.rounded(.down)
        // Nothing at either end of a period, so one runs into the next.
        let strength = pow(sin(.pi * phase), 2)
        let count = 24
        // The last ring has faded to nothing.
        for index in 0..<count - 1 {
            let far = Double(index) / Double(count - 1)
            let swell = strength * exp(-pow((far - 0.85 * phase) / 0.17, 2))
            let rest = inner + CGFloat(index) * 9 + CGFloat(index * index) * 0.12
            let radius = rest + 4 * swell
            // A whole number of dots, or the last would crowd the first where
            // the circle closes. As many while the ring swells, so that they
            // move straight out.
            let dots = (2 * .pi * rest / (3.7 + 8 * far)).rounded()
            let pitch = 2 * .pi * radius / dots
            let tone = index < 10 ? palette.line : palette.secondary
            let drift = (rest - inner) * 0.22
            canvas.stroke(
                Path(
                    ellipseIn: CGRect(
                        x: -radius - drift * 0.8, y: -radius + drift * 0.35, width: radius * 2,
                        height: radius * 2)),
                with: .color(tone.opacity(min(0.95 * pow(1 - far, 1.1) * (1 + 0.25 * swell), 1))),
                style: StrokeStyle(
                    lineWidth: 1.3, lineCap: .round, dash: [0.1, pitch - 0.1],
                    dashPhase: CGFloat(index) * 2.7 * radius / rest))
        }
    }
}
