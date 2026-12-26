import MobileCore
import SwiftUI

/// The Watch at the size of a 42 mm case, 187 by 223 points.
struct WatchBoard: View {
    static let size = CGSize(width: 1000, height: 440)
    let theme: any MobileTheme
    var look: Look { Look(theme: theme, scheme: .dark) }
    typealias S = Sample

    var body: some View {
        let p = look.palette
        VStack(alignment: .leading, spacing: 26) {
            HStack(spacing: 24) {
                Screen { WatchHome(reading: S.reading("a", "s"), look: look) }
                Screen { WatchAll(look: look) }
                Screen { WatchAhead(reading: S.reading("a", "s"), look: look, at: nil) }
                Screen { WatchAhead(reading: S.reading("a", "s"), look: look, at: 0.52) }
            }
            HStack(alignment: .top, spacing: 24) {
                VStack(alignment: .leading, spacing: 14) {
                    Text(Copy.themeName(theme.id)).font(.system(size: 34, weight: .light)).foregroundStyle(p.ink)
                    HStack(spacing: 14) {
                        ForEach([S.reading("a", "s"), S.reading("b", "s"), S.reading("c", "s")]) {
                            WatchCircle(reading: $0, look: look)
                        }
                    }
                }
                .frame(width: 187, alignment: .leading)
                HStack(alignment: .top, spacing: 24) {
                    WatchCard(reading: S.reading("a", "s"), look: look)
                    WatchRows(look: look)
                }
                .padding(.top, 4)
            }
        }
        .padding(30).frame(width: Self.size.width, height: Self.size.height, alignment: .topLeading)
        .background(Color(hex: 0x24282C)).environment(\.colorScheme, .dark)
    }
}

struct Screen<Content: View>: View {
    @ViewBuilder var content: Content
    var body: some View {
        content.frame(width: 187, height: 223).background(.black)
            .clipShape(RoundedRectangle(cornerRadius: 42, style: .continuous))
            .padding(7).background(Color(hex: 0x0A0A0B), in: RoundedRectangle(cornerRadius: 49, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 49, style: .continuous).strokeBorder(Color(white: 0.35), lineWidth: 1.5))
    }
}

struct WatchTitle: View {
    let title: String
    let look: Look
    var isBack = false
    var body: some View {
        HStack(spacing: 5) {
            if isBack { Image(systemName: "chevron.left").font(.system(size: 13, weight: .semibold)) }
            Text(title).font(.system(size: 15, weight: .semibold)).foregroundStyle(look.palette.accent)
            Spacer()
            Text("15:20").font(.system(size: 15, weight: .medium))
        }
        .foregroundStyle(.white).padding(.horizontal, 18).padding(.top, 15)
    }
}

struct WatchHome: View {
    let reading: WindowReading
    let look: Look
    var body: some View {
        let p = look.palette
        VStack(alignment: .leading, spacing: 0) {
            WatchTitle(title: Sample.who(reading), look: look)
            HStack(alignment: .bottom, spacing: 0) {
                VStack(alignment: .leading, spacing: 0) {
                    Text(Copy.window(reading)).font(.system(size: 13)).foregroundStyle(p.secondary)
                    Text(Copy.percent(reading)).font(.system(size: 40, weight: .light)).monospacedDigit().foregroundStyle(.white).fixedSize()
                }
                Spacer(minLength: 0)
                look.glyph(reading, 76, 72)
            }
            .padding(.horizontal, 14).padding(.top, 8)
            Spacer(minLength: 0)
            VStack(alignment: .leading, spacing: 1) {
                Text(Sample.sentence(reading)).font(.system(size: 20, weight: .semibold)).foregroundStyle(look.tone(reading))
                HStack {
                    Text(Sample.reset(reading)).foregroundStyle(.white)
                    Spacer()
                    Text("15:19 更新").foregroundStyle(p.secondary)
                }
                .font(.system(size: 13))
            }
            .padding(.horizontal, 14).padding(.bottom, 22)
        }
        .lineLimit(1)
    }
}

struct WatchAll: View {
    let look: Look
    var body: some View {
        let p = look.palette
        VStack(alignment: .leading, spacing: 5) {
            WatchTitle(title: "所有額度", look: look).padding(.bottom, 3)
            ForEach([Sample.reading("c", "s"), Sample.reading("a", "s"), Sample.reading("a", "w"), Sample.reading("b", "s")]) { reading in
                HStack(spacing: 7) {
                    look.glyph(reading, 28, 26)
                    VStack(alignment: .leading, spacing: 0) {
                        Text("\(Sample.who(reading))").font(.system(size: 14, weight: .semibold)).foregroundStyle(.white)
                        Text(reading.gapSeconds != nil ? Sample.gap(reading) : Copy.window(reading)).font(.system(size: 12))
                            .foregroundStyle(reading.gapSeconds != nil ? look.tone(reading) : p.secondary)
                    }
                    Spacer(minLength: 0)
                    Text(Copy.percent(reading)).font(.system(size: 17, weight: .medium)).monospacedDigit().foregroundStyle(look.tone(reading))
                }
                .padding(.horizontal, 10).frame(height: 44)
                .background(Color.white.opacity(0.11), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                .padding(.horizontal, 5)
            }
        }
        .lineLimit(1).frame(height: 223, alignment: .top).clipped()
    }
}

/// One quota moved through time with the crown.
struct WatchAhead: View {
    let reading: WindowReading
    let look: Look
    let at: Double?
    var body: some View {
        let p = look.palette
        let model = Sample.model(reading).lookingAhead(at)
        let shown = model.hero!
        VStack(spacing: 0) {
            WatchTitle(title: Sample.who(reading), look: look, isBack: true)
            HStack(alignment: .center, spacing: 0) {
                VStack(alignment: .leading, spacing: 0) {
                    Text(at == nil ? "剩餘" : "\(Sample.clock(shown.projectedAt)) 剩餘").font(.system(size: 13))
                        .foregroundStyle(at == nil ? p.secondary : p.accent)
                    Text(Copy.percent(shown)).font(.system(size: 40, weight: .light)).monospacedDigit().foregroundStyle(.white).fixedSize()
                }
                Spacer(minLength: 0)
                look.glyph(shown, 76, 72)
            }
            .padding(.horizontal, 14).padding(.top, 8)
            Spacer(minLength: 0)
            VStack(alignment: .leading, spacing: 5) {
                Text(Sample.sentence(reading)).font(.system(size: 17, weight: .semibold)).foregroundStyle(look.tone(reading))
                strip
                HStack {
                    Text("現在")
                    Spacer()
                    Text("17:54 重置")
                }
                .font(.system(size: 12)).foregroundStyle(p.secondary)
            }
            .padding(.horizontal, 14).padding(.bottom, 20)
        }
        .lineLimit(1)
        .overlay(alignment: .trailing) {
            Capsule().fill(.white.opacity(0.25)).frame(width: 4, height: 40)
                .overlay(alignment: .top) { Capsule().fill(p.accent).frame(width: 4, height: 13).offset(y: 27 * (at ?? 0)) }
                .padding(.trailing, 4).offset(y: -30)
        }
    }

    private var strip: some View {
        let p = look.palette
        let end = 135.0 / 154
        return GeometryReader { proxy in
            let width = proxy.size.width
            ZStack(alignment: .leading) {
                Capsule().fill(p.dim).frame(height: 3)
                Capsule().fill(p.line).frame(width: width * end, height: 3)
                Circle().strokeBorder(p.ink, lineWidth: 2).background(Circle().fill(.black)).frame(width: 9, height: 9).offset(x: width - 9)
                Image(systemName: "triangle.fill").font(.system(size: 8)).foregroundStyle(look.tone(reading)).offset(x: width * end - 5, y: -1)
                Circle().fill(.white).frame(width: 13, height: 13).offset(x: (width - 13) * (at ?? 0))
            }
            .frame(height: 14)
        }
        .frame(height: 14)
    }
}

/// A face's round slot, 42 points.
struct WatchCircle: View {
    let reading: WindowReading
    let look: Look
    var body: some View {
        VStack(spacing: 5) {
            slot.frame(width: 42, height: 42).scaleEffect(1.2).frame(width: 51, height: 51)
            Text(Sample.who(reading)).font(.system(size: 11)).foregroundStyle(look.palette.secondary)
        }
    }

    @ViewBuilder private var slot: some View {
        let size = CGSize(width: 42, height: 42)
        ZStack {
            Circle().fill(Color(white: 0.11))
            look.theme.accessoryCircular(reading, look.context(size)).frame(width: 42, height: 42)
        }
    }
}

struct WatchCard: View {
    let reading: WindowReading
    let look: Look
    var body: some View {
        let p = look.palette
        HStack(spacing: 8) {
            VStack(spacing: 1) {
                look.glyph(reading, 46, 42)
                Text(Copy.percent(reading)).font(.system(size: 13, weight: .semibold)).foregroundStyle(.white)
            }
            VStack(alignment: .leading, spacing: 1) {
                Text("\(Sample.who(reading)) \(Copy.window(reading))").font(.system(size: 12)).foregroundStyle(p.ink)
                Text(Sample.sentence(reading)).font(.system(size: 15, weight: .semibold)).foregroundStyle(look.tone(reading))
                Text(Sample.reset(reading)).font(.system(size: 12)).foregroundStyle(p.ink)
                Text("15:19 更新").font(.system(size: 11)).foregroundStyle(p.secondary)
            }
        }
        .lineLimit(1).frame(width: 176, height: 72.5)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    }
}

struct WatchRows: View {
    let look: Look
    var body: some View {
        let p = look.palette
        VStack(alignment: .leading, spacing: 0) {
            ForEach([Sample.reading("a", "s"), Sample.reading("b", "s"), Sample.reading("c", "s")]) { reading in
                HStack(spacing: 5) {
                    Text(Sample.mark(reading)!).font(.system(size: 13, weight: .semibold)).foregroundStyle(.white)
                    Text(Copy.percent(reading)).font(.system(size: 13, weight: .semibold)).monospacedDigit()
                        .foregroundStyle(look.tone(reading)).frame(width: 34, alignment: .leading)
                    Spacer(minLength: 0)
                    Text(Sample.gap(reading)).font(.system(size: 12)).foregroundStyle(reading.gapSeconds != nil ? look.tone(reading) : p.secondary)
                }
                .frame(height: 16.5)
            }
            Text("Claude 工作階段 · 15:19").font(.system(size: 11)).foregroundStyle(p.secondary)
        }
        .lineLimit(1).padding(.horizontal, 12).frame(width: 176, height: 72.5)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    }
}
