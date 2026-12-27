import AppKit
import SwiftUI

/// Lets a mouse scroll a horizontal `ScrollView`, with either of its wheels. The
/// client-tab row scrolls horizontally, but a mouse without a horizontal-scroll
/// device only emits vertical wheel deltas, so those users otherwise can't move
/// the row. A side wheel is handled here too: smoothed by a tool such as Mos,
/// it did not move the row in the dashboard panel. A trackpad (which sends
/// gesture phases) is left untouched, and this only fires while the cursor is
/// over this row.
///
/// Place inside the horizontal ScrollView's content so `enclosingScrollView`
/// resolves to that row's NSScrollView (the OverlayScroller pattern).
struct HorizontalWheelScroll: NSViewRepresentable {
    func makeNSView(context: Context) -> WheelRedirectView { WheelRedirectView() }
    func updateNSView(_ view: WheelRedirectView, context: Context) {}

    /// The clamped horizontal origin after stepping by `step`, and whether it
    /// actually moved. Pure so tests can exercise the boundary case (already
    /// scrolled all the way to an edge) without simulating an `NSEvent`.
    ///
    /// FLAT-HEATMAP round 4, FIX 2: at either scroll edge (e.g. the heatmap's
    /// default trailing-scrolled position) the old code clamped the origin
    /// and unconditionally reported the event as consumed, even when the
    /// clamped value was identical to the current one — swallowing the
    /// dashboard's *vertical* scroll on the very first wheel tick over a
    /// heatmap already parked at its right edge.
    static func clampedScroll(originX: CGFloat, step: CGFloat, maxX: CGFloat) -> (newOriginX: CGFloat, moved: Bool) {
        let newOriginX = min(max(0, originX - step), maxX)
        return (newOriginX, newOriginX != originX)
    }

    /// How far a mouse wheel moves the row: the side wheel's own delta, or the
    /// vertical wheel's when it is the only one. Nil leaves the event to the
    /// views, as a mostly vertical one that also moves a little sideways.
    static func wheelDelta(x: CGFloat, y: CGFloat) -> CGFloat? {
        if x == 0 { return y == 0 ? nil : y }
        return abs(x) >= abs(y) ? x : nil
    }

    @MainActor
    final class WheelRedirectView: NSView {
        private var monitor: Any?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window == nil {
                removeMonitor()
            } else if monitor == nil {
                monitor = NSEvent.addLocalMonitorForEvents(matching: .scrollWheel) {
                    [weak self] event in
                    guard let self else { return event }
                    return self.redirect(event) ? nil : event
                }
            }
        }

        /// Returns true when the event was consumed as a horizontal scroll.
        private func redirect(_ event: NSEvent) -> Bool {
            guard let scroll = enclosingScrollView,
                let window, event.window === window
            else { return false }
            // A trackpad scroll carries gesture phases; a mouse wheel — even a
            // high-res one like the MX Master — does not. Restrict the redirect
            // to phase-less mouse wheels so trackpad swipes keep full native
            // behavior. (hasPreciseScrollingDeltas can't tell them apart: a
            // high-res mouse reports precise deltas for smooth scrolling too.)
            guard event.phase.isEmpty, event.momentumPhase.isEmpty else { return false }
            guard let delta = HorizontalWheelScroll.wheelDelta(x: event.scrollingDeltaX, y: event.scrollingDeltaY)
            else { return false }
            // Only redirect while the pointer is over this row's scroll view.
            let point = scroll.convert(event.locationInWindow, from: nil)
            guard scroll.bounds.contains(point) else { return false }

            let clip = scroll.contentView
            let maxX = max(0, (scroll.documentView?.frame.width ?? 0) - clip.bounds.width)
            guard maxX > 0 else { return false }
            // Precise (smooth) deltas are already in points; coarse wheel deltas
            // are in lines and need scaling for a comfortable step.
            let step = event.hasPreciseScrollingDeltas ? delta : delta * 16
            let (newOriginX, moved) = HorizontalWheelScroll.clampedScroll(
                originX: clip.bounds.origin.x, step: step, maxX: maxX)
            // Already at this edge — let the event fall through to the parent
            // (vertical) scroll view instead of silently eating it.
            guard moved else { return false }
            var origin = clip.bounds.origin
            origin.x = newOriginX
            clip.setBoundsOrigin(origin)
            scroll.reflectScrolledClipView(clip)
            return true
        }

        private func removeMonitor() {
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
        }
        // The monitor is torn down in viewDidMoveToWindow when the row leaves
        // its window (popover close), so no deinit cleanup is needed — and a
        // nonisolated deinit cannot touch the non-Sendable monitor handle.
    }
}
