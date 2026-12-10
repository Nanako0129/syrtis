/*
 StatusItemAnimationSurface.swift
 Syrtis

 Adapted and modified for Syrtis from RunCat Neo's status-item rendering
 architecture.

 Copyright 2026 Kyome22 (Takuto Nakamura)
 Copyright 2026 Nanako

 Licensed under the Apache License, Version 2.0 (the "License");
 you may not use this file except in compliance with the License.
 You may obtain a copy of the License at

 http://www.apache.org/licenses/LICENSE-2.0

 Unless required by applicable law or agreed to in writing, software
 distributed under the License is distributed on an "AS IS" BASIS,
 WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 See the License for the specific language governing permissions and
 limitations under the License.
 */

import AppKit
import CoreImage.CIFilterBuiltins
import QuartzCore

@MainActor
final class StatusItemAnimationSurface {
    struct PauseReason: OptionSet {
        let rawValue: Int
        static let itemHidden = PauseReason(rawValue: 1 << 0)
        static let screenAsleep = PauseReason(rawValue: 1 << 1)
        static let sessionInactive = PauseReason(rawValue: 1 << 2)
    }

    private weak var button: NSStatusBarButton?
    private let cutoutLayer = StatusItemStaticCutoutLayer()
    private let runnerLayer = StatusItemRunnerLayer()
    private let workspaceNotificationCenter: NotificationCenter
    private var workspaceObservers: [NSObjectProtocol] = []
    private var layoutTask: Task<Void, Never>?
    private var appearanceObservation: NSKeyValueObservation?
    private var backingObserver: NSObjectProtocol?
    private weak var backingWindow: NSWindow?
    private var layoutGeneration = 0
    private var isAnimated = false
    private var pauseReasons: PauseReason = []
    private var tornDown = false

    var onAppearanceChange: (() -> Void)?

    var isTickingForTesting: Bool { runnerLayer.isTicking }

    /// Verifies that seeding frames at the display's backing scale followed by
    /// the matching layout pass rasterizes and tints once instead of 1x -> 2x,
    /// while a real scale change (2x -> 1x) still triggers a rebuild.
    nonisolated static func singlePassRetinaMetricsForTesting(
        _ frame: NSImage
    ) -> (initialRebuilds: Int, initialTints: Int, afterSameScaleRebuilds: Int, afterScaleChangeRebuilds: Int, finalScale: CGFloat) {
        let layer = StatusItemRunnerLayer()
        defer { layer.stop() }
        layer.setFrames([frame, frame], speed: 1, scale: 2, color: NSColor.white.cgColor)
        let initialRebuilds = layer.rebuildCountForTesting
        let initialTints = layer.tintCountForTesting
        layer.setColor(NSColor.white.cgColor)
        layer.update(frame: CGRect(x: 0, y: 0, width: 18, height: 18), contentsScale: 2)
        let afterSameScaleRebuilds = layer.rebuildCountForTesting
        layer.update(frame: CGRect(x: 0, y: 0, width: 18, height: 18), contentsScale: 1)
        return (
            initialRebuilds,
            initialTints,
            afterSameScaleRebuilds,
            layer.rebuildCountForTesting,
            layer.rasterScaleForTesting
        )
    }

#if DEBUG
    nonisolated static func rasterizedFrameMetricsForTesting(
        _ source: NSImage,
        scale: CGFloat
    ) -> (pixelSize: CGSize, alphaBounds: CGRect)? {
        guard let mask = StatusItemRunnerLayer.rasterizedFrame(
            source,
            scale: scale
        ), let frame = StatusItemRunnerLayer.tintedFrame(
            mask,
            color: NSColor.white.cgColor
        ) else { return nil }

        let rep = NSBitmapImageRep(cgImage: frame)
        var alphaBounds = CGRect.null
        for y in 0 ..< rep.pixelsHigh {
            for x in 0 ..< rep.pixelsWide
            where (rep.colorAt(x: x, y: y)?.alphaComponent ?? 0) > 0.01 {
                alphaBounds = alphaBounds.union(
                    CGRect(x: x, y: y, width: 1, height: 1)
                )
            }
        }
        guard !alphaBounds.isNull else { return nil }
        return (
            CGSize(width: frame.width, height: frame.height),
            alphaBounds
        )
    }

    /// Frame-timer state after: frames set, paused, a speed change while
    /// paused, new frames while paused, and resume.
    nonisolated static func pauseTimerStatesForTesting(_ frame: NSImage) -> [Bool] {
        let layer = StatusItemRunnerLayer()
        defer { layer.stop() }
        layer.setFrames([frame, frame], speed: 1)
        var states = [layer.isTicking]
        layer.setPaused(true)
        states.append(layer.isTicking)
        layer.setSpeed(4)
        states.append(layer.isTicking)
        layer.stop()
        layer.setFrames([frame, frame], speed: 2)
        states.append(layer.isTicking)
        layer.setPaused(false)
        states.append(layer.isTicking)
        return states
    }
#endif

    init(
        button: NSStatusBarButton,
        workspaceNotificationCenter: NotificationCenter = NSWorkspace.shared.notificationCenter
    ) {
        self.button = button
        self.workspaceNotificationCenter = workspaceNotificationCenter
        button.wantsLayer = true
        button.layerUsesCoreImageFilters = true
        cutoutLayer.isHidden = true
        runnerLayer.isHidden = true
        button.layer?.addSublayer(cutoutLayer)
        button.layer?.addSublayer(runnerLayer)
        appearanceObservation = button.observe(
            \.effectiveAppearance, options: [.new]
        ) { [weak self] button, _ in
            MainActor.assumeIsolated {
                self?.buttonAppearanceDidChange(button)
            }
        }
        let sleepWakeBindings: [(Notification.Name, Bool, PauseReason)] = [
            (NSWorkspace.screensDidSleepNotification, true, .screenAsleep),
            (NSWorkspace.screensDidWakeNotification, false, .screenAsleep),
            (NSWorkspace.sessionDidResignActiveNotification, true, .sessionInactive),
            (NSWorkspace.sessionDidBecomeActiveNotification, false, .sessionInactive),
        ]
        workspaceObservers = sleepWakeBindings.map { name, paused, reason in
            workspaceNotificationCenter.addObserver(
                forName: name, object: nil, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated {
                    self?.setPaused(paused, reason: reason)
                }
            }
        }
        updateAppearance(button.effectiveAppearance)
    }

    private func resolvedBackingScale(for button: NSStatusBarButton) -> CGFloat {
        max(1, button.window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2)
    }

    private func resolvedTintColor(for appearance: NSAppearance?) -> CGColor {
        let appearance = appearance ?? button?.effectiveAppearance ?? NSApp.effectiveAppearance
        var tint = NSColor.textColor.cgColor
        appearance.performAsCurrentDrawingAppearance {
            tint = NSColor.textColor.cgColor
        }
        return tint
    }

    func showAnimated(frames: [NSImage], speed: Float) {
        guard !tornDown, let button, let first = frames.first else { return }
        layoutGeneration += 1
        layoutTask?.cancel()
        cutoutLayer.isHidden = true
        runnerLayer.isHidden = true
        runnerLayer.stop()

        let staticImage = first.copy() as? NSImage ?? first
        staticImage.size = first.size
        staticImage.isTemplate = true
        staticImage.accessibilityDescription = "Syrtis"
        button.image = staticImage
        button.layoutSubtreeIfNeeded()

        let animationFrames = frames.map { frame -> NSImage in
            let image = frame.copy() as? NSImage ?? frame
            image.size = frame.size
            image.isTemplate = false
            return image
        }
        let scale = resolvedBackingScale(for: button)
        let tint = resolvedTintColor(for: button.effectiveAppearance)
        runnerLayer.setFrames(animationFrames, speed: speed, scale: scale, color: tint)
        isAnimated = true
        scheduleLayout()
    }

    func setSpeed(_ speed: Float) {
        guard !tornDown, isAnimated else { return }
        runnerLayer.setSpeed(speed)
    }

    /// Stops the frame timer while the item is hidden, keeping frames and
    /// speed so showing the item resumes the same animation.
    func setPaused(_ paused: Bool) {
        setPaused(paused, reason: .itemHidden)
    }

    func setPaused(_ paused: Bool, reason: PauseReason) {
        guard !tornDown else { return }
        let wasPaused = !pauseReasons.isEmpty
        if paused {
            pauseReasons.insert(reason)
        } else {
            pauseReasons.remove(reason)
        }
        let nowPaused = !pauseReasons.isEmpty
        guard nowPaused != wasPaused else { return }
        runnerLayer.setPaused(nowPaused)
        // Frames swapped in while hidden or asleep wait for a layout pass,
        // which an off-screen button may not have had.
        if !nowPaused { scheduleLayout() }
    }

    func showStatic(_ image: NSImage, isTemplate: Bool) {
        guard !tornDown, let button else { return }
        layoutGeneration += 1
        layoutTask?.cancel()
        isAnimated = false
        runnerLayer.stop()
        runnerLayer.isHidden = true
        cutoutLayer.isHidden = true

        let staticImage = image.copy() as? NSImage ?? image
        staticImage.size = image.size
        staticImage.isTemplate = isTemplate
        staticImage.accessibilityDescription = "Syrtis"
        button.image = staticImage
        button.layoutSubtreeIfNeeded()
    }

    func stopAnimation() {
        guard !tornDown else { return }
        layoutGeneration += 1
        layoutTask?.cancel()
        isAnimated = false
        runnerLayer.stop()
        runnerLayer.isHidden = true
        cutoutLayer.isHidden = true
    }

    private func observeBackingChanges(for window: NSWindow?) {
        guard backingWindow !== window else { return }
        if let backingObserver {
            NotificationCenter.default.removeObserver(backingObserver)
        }
        backingObserver = nil
        backingWindow = window
        guard let window else { return }
        backingObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.didChangeBackingPropertiesNotification,
            object: window,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.scheduleLayout()
            }
        }
    }

    func scheduleLayout() {
        guard !tornDown, isAnimated else { return }
        layoutGeneration += 1
        let generation = layoutGeneration
        layoutTask?.cancel()
        layoutTask = Task { @MainActor [weak self] in
            await Task.yield()
            guard let self, !Task.isCancelled,
                  !self.tornDown, self.isAnimated,
                  generation == self.layoutGeneration,
                  let button = self.button
            else { return }
            button.layoutSubtreeIfNeeded()
            self.observeBackingChanges(for: button.window)
            guard let rect = button.cell?.imageRect(forBounds: button.bounds),
                  rect.width > 0, rect.height > 0
            else { return }
            let scale = self.resolvedBackingScale(for: button)
            self.cutoutLayer.update(frame: rect, contentsScale: scale)
            self.runnerLayer.update(frame: rect, contentsScale: scale)
            self.cutoutLayer.isHidden = false
            self.runnerLayer.isHidden = false
        }
    }

    func updateAppearance(_ appearance: NSAppearance? = nil) {
        guard !tornDown else { return }
        runnerLayer.setColor(resolvedTintColor(for: appearance))
    }

    func tearDown() {
        guard !tornDown else { return }
        tornDown = true
        layoutGeneration += 1
        layoutTask?.cancel()
        layoutTask = nil
        onAppearanceChange = nil
        appearanceObservation?.invalidate()
        appearanceObservation = nil
        for observer in workspaceObservers {
            workspaceNotificationCenter.removeObserver(observer)
        }
        workspaceObservers.removeAll()
        if let backingObserver {
            NotificationCenter.default.removeObserver(backingObserver)
        }
        backingObserver = nil
        backingWindow = nil
        runnerLayer.stop()
        runnerLayer.removeFromSuperlayer()
        cutoutLayer.backgroundFilters = nil
        cutoutLayer.removeFromSuperlayer()
    }

    private func buttonAppearanceDidChange(_ button: NSStatusBarButton) {
        guard !tornDown, self.button === button else { return }
        updateAppearance(button.effectiveAppearance)
        scheduleLayout()
        onAppearanceChange?()
    }
}

private final class StatusItemStaticCutoutLayer: CALayer {
    override init() {
        super.init()
        contentsGravity = .left
        masksToBounds = true
        contentsScale = 2
        let filter = CIFilter.sourceOutCompositing()
        let rect = CGRect(x: 0, y: 0, width: 600, height: 22)
        filter.backgroundImage = CIImage(color: CIColor.blue).cropped(to: rect)
        backgroundFilters = [filter]
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    func update(frame: CGRect, contentsScale: CGFloat) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        self.frame = frame
        self.contentsScale = contentsScale
        CATransaction.commit()
    }
}

private final class StatusItemRunnerLayer: CALayer {
    private static let frameSize = NSSize(width: 18, height: 18)

    private var sourceImages: [NSImage] = []
    private var frameMasks: [CGImage] = []
    private var frames: [CGImage] = []
    private var frameIndex = 0
    private var rasterScale: CGFloat = 0
    private(set) var rebuildCountForTesting = 0
    private(set) var tintCountForTesting = 0
    private var frameTimer: DispatchSourceTimer?
    private var frameInterval = 0.5
    private var frameSpeed: Float = 1
    private var isPaused = false
    private var tintColor = NSColor.textColor.cgColor
    private var appliedTintColor: CGColor?

    var isTicking: Bool { frameTimer != nil }
    var rasterScaleForTesting: CGFloat { rasterScale }

    override init() {
        super.init()
        contentsGravity = .left
        masksToBounds = true
        contentsScale = 2
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    fileprivate static func rasterizedFrame(
        _ source: NSImage,
        scale: CGFloat
    ) -> CGImage? {
        let pixelSize = NSSize(
            width: frameSize.width * scale,
            height: frameSize.height * scale)
        guard let sourceRep = source.representations.max(by: {
            $0.pixelsWide * $0.pixelsHigh < $1.pixelsWide * $1.pixelsHigh
        }), sourceRep.pixelsWide > 0, sourceRep.pixelsHigh > 0 else { return nil }
        let sourceSize = NSSize(
            width: sourceRep.pixelsWide,
            height: sourceRep.pixelsHigh)
        let fit = min(
            frameSize.width / sourceSize.width,
            frameSize.height / sourceSize.height)
        let drawSize = NSSize(
            width: sourceSize.width * fit,
            height: sourceSize.height * fit)
        let drawRect = NSRect(
            x: (frameSize.width - drawSize.width) / 2,
            y: (frameSize.height - drawSize.height) / 2,
            width: drawSize.width,
            height: drawSize.height)

        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: Int(pixelSize.width.rounded()),
            pixelsHigh: Int(pixelSize.height.rounded()),
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bitmapFormat: [],
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else { return nil }
        rep.size = frameSize
        guard let context = NSGraphicsContext(bitmapImageRep: rep)
        else { return nil }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = context
        context.imageInterpolation = .high
        source.draw(
            in: drawRect,
            from: NSRect(origin: .zero, size: source.size),
            operation: .copy,
            fraction: 1,
            respectFlipped: false,
            hints: nil)
        context.flushGraphics()
        NSGraphicsContext.restoreGraphicsState()
        return rep.cgImage
    }

    fileprivate static func tintedFrame(_ mask: CGImage, color: CGColor) -> CGImage? {
        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: mask.width,
            pixelsHigh: mask.height,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bitmapFormat: [],
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else { return nil }
        rep.size = frameSize
        guard let context = NSGraphicsContext(bitmapImageRep: rep)
        else { return nil }
        let rect = CGRect(origin: .zero, size: frameSize)
        let cgContext = context.cgContext
        cgContext.setFillColor(color)
        cgContext.fill(rect)
        cgContext.setBlendMode(.destinationIn)
        cgContext.draw(mask, in: rect)
        context.flushGraphics()
        return rep.cgImage
    }

    private func rebuildFrames(scale: CGFloat) {
        let normalizedScale = max(1, scale)
        let masks = sourceImages.compactMap {
            Self.rasterizedFrame($0, scale: normalizedScale)
        }
        guard masks.count == sourceImages.count else { return }
        rebuildCountForTesting += 1
        rasterScale = normalizedScale
        frameMasks = masks
        appliedTintColor = nil
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        contentsScale = normalizedScale
        CATransaction.commit()
        applyTint()
    }

    private func applyTint() {
        guard !frameMasks.isEmpty else { return }
        let tinted = frameMasks.compactMap {
            Self.tintedFrame($0, color: tintColor)
        }
        guard tinted.count == frameMasks.count else { return }
        appliedTintColor = tintColor
        tintCountForTesting += 1
        frames = tinted
        if frameTimer == nil { setSpeed(frameSpeed) }
        guard frames.indices.contains(frameIndex) else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        contents = frames[frameIndex]
        CATransaction.commit()
    }

    func setFrames(
        _ images: [NSImage],
        speed: Float,
        scale: CGFloat? = nil,
        color: CGColor? = nil
    ) {
        guard !images.isEmpty else { return }
        sourceImages = images
        frameIndex = 0
        frameSpeed = speed
        if let color { tintColor = color }
        let targetScale = max(1, scale ?? (rasterScale > 0 ? rasterScale : 2))
        rebuildFrames(scale: targetScale)
        setSpeed(speed)
    }

    func setSpeed(_ speed: Float) {
        frameSpeed = speed
        guard !frames.isEmpty, !isPaused else { return }
        let interval = 0.5 / Double(max(speed, 1))
        guard frameTimer == nil || abs(interval - frameInterval) > 0.000_001 else { return }
        frameInterval = interval
        frameTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(
            deadline: .now() + interval,
            repeating: interval,
            leeway: .milliseconds(1))
        timer.setEventHandler { [weak self] in
            guard let self, !self.frames.isEmpty else { return }
            self.frameIndex = (self.frameIndex + 1) % self.frames.count
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            self.contents = self.frames[self.frameIndex]
            CATransaction.commit()
        }
        frameTimer = timer
        timer.resume()
    }

    func setPaused(_ paused: Bool) {
        guard paused != isPaused else { return }
        isPaused = paused
        if paused {
            frameTimer?.cancel()
            frameTimer = nil
        } else {
            setSpeed(frameSpeed)
        }
    }

    func setColor(_ color: CGColor) {
        tintColor = color
        guard !frameMasks.isEmpty, appliedTintColor != color else { return }
        applyTint()
    }

    func update(frame: CGRect, contentsScale: CGFloat) {
        let normalizedScale = max(1, contentsScale)
        if !sourceImages.isEmpty, abs(normalizedScale - rasterScale) > 0.01 {
            rebuildFrames(scale: normalizedScale)
        } else if !frameMasks.isEmpty, appliedTintColor != tintColor {
            applyTint()
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        self.frame = frame
        self.contentsScale = rasterScale > 0 ? rasterScale : normalizedScale
        CATransaction.commit()
    }

    func stop() {
        frameTimer?.cancel()
        frameTimer = nil
        sourceImages = []
        frameMasks = []
        frames = []
        frameIndex = 0
        appliedTintColor = nil
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        contents = nil
        CATransaction.commit()
    }
}
