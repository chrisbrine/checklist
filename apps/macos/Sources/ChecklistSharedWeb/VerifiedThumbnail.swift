import ChecklistTrustedControls
import ChecklistEvidence
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// The source of frame numbers is TakeReel. Only an actual native draw of that
/// frame can start its dwell. A WebKit canvas, timestamp or callback never can.
struct VisibleLoop {
    private var first: Double?
    private var until = 0.0
    private var next = 0
    private var finalFrame = false
    private var loop = false
    private var lastObservation = 0.0

    mutating func present(_ number: Int, last: Bool, seconds: Double, at time: Double, witnessed: Bool) {
        guard witnessed, seconds > 0, seconds.isFinite else { self = Self(); return }
        if next != number || time < until || time > until + 0.12 { self = Self() }
        guard next == number else { return }
        if first == nil { first = time }
        lastObservation = time
        loop = loop || finalFrame
        finalFrame = last
        next = last ? 0 : number + 1
        until = time + seconds
    }

    mutating func seen(at time: Double, visible: Bool) -> Bool {
        guard visible, time >= lastObservation, time <= lastObservation + 0.12, time <= until + 0.12 else {
            self = Self()
            return false
        }
        lastObservation = time
        guard let first else { return false }
        return time >= first + 1 && (loop || (finalFrame && time >= until))
    }
}

final class WitnessView: NSView {
    private enum Dwell { case next, done, hidden }
    private var pending: CGImage?
    private(set) var drawn: CGImage?
    private var loop = VisibleLoop()
    private var now: Double { ProcessInfo.processInfo.systemUptime }

    func clear() { (pending, drawn) = (nil, nil); needsDisplay = true }

    override func draw(_ dirtyRect: NSRect) {
        guard let image = pending, let context = NSGraphicsContext.current?.cgContext else { return }
        let scale = min(bounds.width / CGFloat(image.width), bounds.height / CGFloat(image.height))
        let width = CGFloat(image.width) * scale, height = CGFloat(image.height) * scale
        context.interpolationQuality = .none
        context.clear(bounds)
        context.draw(image, in: CGRect(x: bounds.midX - width / 2, y: bounds.midY - height / 2, width: width, height: height))
        drawn = image
    }

    /// Release large decoder pixel buffers while keeping a crisp small thumbnail on screen.
    private func retainThumb(_ image: CGImage) {
        let side = max(Int(ceil(max(bounds.width, bounds.height) * (window?.backingScaleFactor ?? 2))), 72)
        guard max(image.width, image.height) > side, let color = CGColorSpace(name: CGColorSpace.sRGB),
              let ctx = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0,
                                  space: color, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return }
        let scale = min(CGFloat(side) / CGFloat(image.width), CGFloat(side) / CGFloat(image.height))
        let width = CGFloat(image.width) * scale, height = CGFloat(image.height) * scale
        ctx.interpolationQuality = .none
        ctx.draw(image, in: CGRect(x: (CGFloat(side) - width) / 2, y: (CGFloat(side) - height) / 2, width: width, height: height))
        if let small = ctx.makeImage() { show(small) }
    }

    private func show(_ image: CGImage) { pending = image; drawn = nil; display() }

    func showPoster(_ url: URL) async throws {
        let reel = try await TakeReel.open(url)
        guard let first = try await reel.next(1).first else { return }
        try Task.checkCancellation()
        show(first.image); retainThumb(first.image)
    }

    func play(_ reel: TakeReel, rate: Double?, autoplay: Bool,
              isVisible: @MainActor (NSView) -> Bool = StripVisibility.clear) async throws -> Bool {
        loop = VisibleLoop()
        while !Task.isCancelled {
            guard let frame = try await reel.next(1).first else { return false }
            try Task.checkCancellation()
            show(frame.image)
            let duration = reel.isStill ? 1 : rate.map { 1 / $0 } ?? frame.seconds
            guard (autoplay || reel.isStill) && isVisible(self) else { retainThumb(frame.image); return false }
            let start = now
            loop.present(frame.number, last: frame.isLast, seconds: duration, at: start, witnessed: drawn === frame.image)
            let outcome = try await dwell(frame.image, to: start + duration, isVisible: isVisible)
            if outcome != .next { retainThumb(frame.image); return outcome == .done }
        }
        return false
    }

    private func dwell(_ image: CGImage, to end: Double, isVisible: @MainActor (NSView) -> Bool) async throws -> Dwell {
        repeat {
            try await Task.sleep(for: .seconds(min(0.040, max(end - now, 0))))
            let clear = drawn === image && isVisible(self)
            if loop.seen(at: now, visible: clear) { return .done }
            if !clear { return .hidden }
        } while now < end
        return .next
    }
}

struct VerifiedThumbnail: NSViewRepresentable {
    let file: MediaOriginal
    let client: ChecklistClient
    let rate: Double?
    let play: Bool
    /// The take of this picture can be seen on the page. A loop counts only as far as it ran meanwhile. A small movement does not end it.
    let onScreen: @MainActor () -> Bool
    /// The page rests, and its newest word is that it shows the take. Only then a loop that is over counts.
    let isSettled: @MainActor () -> Bool
    let finished: (Bool) -> Void
    final class Loader { var task: Task<Void, Never>? }
    func makeCoordinator() -> Loader { Loader() }

    func makeNSView(context: Context) -> WitnessView {
        let view = WitnessView()
        view.setAccessibilityElement(true)
        view.setAccessibilityRole(.image)
        view.setAccessibilityLabel("Verified original · " + StripText.plain(file.name))
        context.coordinator.task = Task {
            var step = PreviewLog.Step.reading
            do {
                let lease = try await readFile()
                defer { lease.discard() }
                step = .checking
                guard lease.version == file.objectVersion, lease.sha256 == file.sha256 else { throw WatchIssue.changed }
                step = .playing
                if try await watch(view, url: lease.url), !Task.isCancelled { finished(true) }
            } catch where !Task.isCancelled {
                PreviewLog.failed(step, error)
                finished(false)
            } catch {}
        }
        return view
    }

    /// Both can be seen: this picture in the strip, and its take on the page.
    @MainActor func isVisible(_ view: NSView, clear: @MainActor (NSView) -> Bool = StripVisibility.clear) -> Bool { onScreen() && clear(view) }

    private func readFile() async throws -> EvidenceFile {
        try await OwnerReadNamespace.$current.withValue("strip-" + UUID().uuidString) {
            do { return try await file.readOriginal(using: client) }
            catch WatchIssue.expired { try Task.checkCancellation(); return try await file.readOriginal(using: client) }
        }
    }

    private func watch(_ view: WitnessView, url: URL) async throws -> Bool {
        if isVisible(view) || !play {
            let reel = try await TakeReel.open(url)
            if try await counts(reel, in: view) { return true }
            guard play || reel.isStill else { return false }
        } else { try await view.showPoster(url) }
        while !Task.isCancelled {
            while !isVisible(view) { try await Task.sleep(for: .milliseconds(125)) }
            if try await counts(TakeReel.open(url), in: view) { return true }
        }
        return false
    }

    private func counts(_ reel: TakeReel, in view: WitnessView) async throws -> Bool {
        guard try await view.play(reel, rate: rate, autoplay: play, isVisible: { isVisible($0) }) else { return false }
        return try await settles(view)
    }

    /// Waits for the page after the loop. A take that leaves the screen meanwhile was not watched to the end.
    @MainActor func settles(_ view: NSView, clear: @MainActor (NSView) -> Bool = StripVisibility.clear) async throws -> Bool {
        while isVisible(view, clear: clear), !isSettled() { try await Task.sleep(for: .milliseconds(40)) }
        return isVisible(view, clear: clear)
    }

    func updateNSView(_ view: WitnessView, context: Context) {}
    static func dismantleNSView(_ view: WitnessView, coordinator: Loader) { coordinator.task?.cancel(); view.clear() }
}
