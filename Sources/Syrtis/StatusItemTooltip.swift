import AppKit

/// A status item's tooltip that cannot outlive the hover.
///
/// `NSView.toolTip` can leave a tooltip stranded on macOS 27: AppKit starts a
/// 1.5 s timer when the pointer enters, and when it fires, shows the tooltip at
/// the pointer's current position without checking that the pointer is still
/// over the view. If the exit event never arrives, the tooltip opens wherever
/// the pointer went and nothing removes it (#640).
///
/// A tooltip owner is asked for the text at the moment of display, so this
/// answers "" (AppKit then shows nothing) once the pointer has left. While the
/// tooltip is up it watches the pointer itself instead of trusting the exit
/// event. New text only takes effect on the next display: handing AppKit new
/// text redraws a visible tooltip at the pointer.
@MainActor
final class StatusItemTooltip: NSObject, NSViewToolTipOwner {
    private weak var view: NSView?
    private let isPointerOver: @MainActor (NSView) -> Bool
    private var tag: NSView.ToolTipTag?
    private var frameObserver: NSObjectProtocol?
    private var pointerWatch: Timer?

    /// nil removes the tooltip.
    var text: String? {
        didSet {
            if (text == nil) != (oldValue == nil) { reinstall() }
        }
    }

    var isInstalled: Bool { tag != nil }
    var isWatchingPointer: Bool { pointerWatch != nil }

    init(
        view: NSView,
        isPointerOver: @escaping @MainActor (NSView) -> Bool = StatusItemTooltip.isPointerOver
    ) {
        self.view = view
        self.isPointerOver = isPointerOver
        super.init()
        // A tooltip rect is fixed, unlike `toolTip`, and the item's width
        // follows its title.
        view.postsFrameChangedNotifications = true
        frameObserver = NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification, object: view, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.reinstall() }
        }
    }

    /// AppKit does not retain a tooltip owner: call before dropping this.
    func tearDown() {
        if let frameObserver { NotificationCenter.default.removeObserver(frameObserver) }
        frameObserver = nil
        text = nil
    }

    func view(
        _ view: NSView, stringForToolTip tag: NSView.ToolTipTag, point: NSPoint,
        userData data: UnsafeMutableRawPointer?
    ) -> String {
        guard let text, isPointerOver(view) else { return "" }
        watchPointer()
        return text
    }

    /// Takes the tooltip down once the pointer has left.
    func dismissIfPointerLeft() {
        if let view, isPointerOver(view) { return }
        reinstall()
    }

    private func watchPointer() {
        pointerWatch?.invalidate()
        let timer = Timer(timeInterval: 0.25, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.dismissIfPointerLeft() }
        }
        RunLoop.main.add(timer, forMode: .common)
        pointerWatch = timer
    }

    /// Removing the rect also hides its tooltip and cancels a pending one.
    private func reinstall() {
        pointerWatch?.invalidate()
        pointerWatch = nil
        if let tag { view?.removeToolTip(tag) }
        tag = nil
        guard text != nil, let view else { return }
        tag = view.addToolTip(view.bounds, owner: self, userData: nil)
    }

    /// Tests the window, not the button: a status item has a window of its own,
    /// and the button does not reach its top edge.
    static func isPointerOver(_ view: NSView) -> Bool {
        guard let window = view.window else { return false }
        return isPointer(NSEvent.mouseLocation, inside: window.frame)
    }

    /// `NSMouseInRect`, not `contains`: a pointer pushed against the top of the
    /// screen reads exactly `maxY`, which `contains` excludes.
    nonisolated static func isPointer(_ location: NSPoint, inside frame: NSRect) -> Bool {
        NSMouseInRect(location, frame, false)
    }
}
