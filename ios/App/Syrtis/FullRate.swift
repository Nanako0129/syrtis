import MobileCore
import SwiftUI

/// Raises this page's animations to the display's full rate for a moment.
///
/// SwiftUI picks a rate by how fast views move across the screen, and gives 60
/// to an animation that moves none. That is what a drawing in a Canvas is to
/// it. Measured on an iPhone 18 Pro: 16.7 ms between frames without this, 8.3
/// with it. A `CADisplayLink` asking for 120 and a `TimelineView` at 1/120 both
/// stayed at 16.7.
struct FullRate: View {
    /// Changes whenever something on the page starts to move.
    let trigger: AnyHashable
    var seconds = 0.6
    /// Counts the frames under this name, in a debug build.
    var name: String?
    @State private var place: CGFloat = 0
    private static let speed: CGFloat = 5000

    var body: some View {
        // Too faint to be seen, but not left out as a clear one might be.
        Color.black.opacity(0.004).frame(width: 1, height: 1)
            .padding(.leading, place)
            .frame(width: 1, height: 1, alignment: .leading).clipped()
            .background { if name != nil { Tween(place) { _ in Color.clear } } }
            .allowsHitTesting(false).accessibilityHidden(true)
            .onChange(of: trigger) {
                #if DEBUG
                    if let name {
                        let run = FrameLog.start()
                        Task {
                            try? await Task.sleep(for: .seconds(seconds + 0.05))
                            FrameLog.finish(name, run)
                        }
                    }
                #endif
                withAnimation(.linear(duration: seconds)) { place = place == 0 ? Self.speed * seconds : 0 }
            }
    }
}

#if DEBUG
    /// Writes down how many frames a page's reveal really had. Read it with
    /// `devicectl device copy from`, Documents/frames.log.
    @MainActor
    enum FrameLog {
        private static var run = 0
        /// Another start ends this one: `finish` then has nothing to write.
        static func start() -> Int {
            run += 1
            // The wait for the first frame counts, too.
            FrameTimes.all = [ProcessInfo.processInfo.systemUptime]
            FrameTimes.isOn = true
            return run
        }
        static func finish(_ name: String, _ run: Int) {
            guard run == self.run else { return }
            FrameTimes.isOn = false
            // Several drawings on one page count as one frame.
            var frames: [Double] = []
            for time in FrameTimes.all where time - (frames.last ?? 0) > 0.002 { frames.append(time) }
            guard frames.count > 5 else { return }
            let gaps = zip(frames.dropFirst(), frames).map { ($0 - $1) * 1000 }
            let sorted = gaps.sorted()
            let line = String(
                format: "%@ %@ frames=%d span=%.2fs median=%.1fms over12=%d worst=%.1fms at %d\n",
                Date.now.formatted(.iso8601), name, frames.count, frames.last! - frames[0], sorted[sorted.count / 2],
                sorted.count { $0 > 12 }, sorted.last!, gaps.firstIndex(of: sorted.last!)!)
            let file = URL.documentsDirectory.appending(path: "frames.log")
            let old = (try? String(contentsOf: file, encoding: .utf8)) ?? ""
            try? (old.suffix(20_000) + line).write(to: file, atomically: true, encoding: .utf8)
        }
    }
#endif
