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
    private var pending: CGImage?
    private var drawn: CGImage?
    private var loop = VisibleLoop()
    private var now: Double { ProcessInfo.processInfo.systemUptime }

    override func draw(_ dirtyRect: NSRect) {
        guard let image = pending, let context = NSGraphicsContext.current?.cgContext else { return }
        let scale = min(bounds.width / CGFloat(image.width), bounds.height / CGFloat(image.height))
        let width = CGFloat(image.width) * scale, height = CGFloat(image.height) * scale
        context.interpolationQuality = .none
        context.clear(bounds)
        context.draw(image, in: CGRect(x: bounds.midX - width / 2, y: bounds.midY - height / 2, width: width, height: height))
        drawn = image
    }

    func play(_ reel: TakeReel, rate: Double?, autoplay: Bool) async throws -> Bool {
        loop = VisibleLoop()
        while !Task.isCancelled {
            guard let frame = try await reel.next(1).first else { return false }
            try Task.checkCancellation()
            pending = frame.image
            drawn = nil
            display()
            let duration = reel.isStill ? 1 : rate.map { 1 / $0 } ?? frame.seconds
            guard autoplay || reel.isStill else { return false }
            let visible = StripVisibility.clear(self)
            let start = now
            loop.present(frame.number, last: frame.isLast, seconds: duration, at: start,
                         witnessed: visible && drawn === frame.image)
            if try await dwell(frame.image, to: start + duration) { return true }
            if !visible { try await Task.sleep(for: .milliseconds(125)) }
        }
        return false
    }

    private func dwell(_ image: CGImage, to end: Double) async throws -> Bool {
        repeat {
            try await Task.sleep(for: .seconds(min(0.040, max(end - now, 0))))
            let visible = drawn === image && StripVisibility.clear(self)
            if loop.seen(at: now, visible: visible) { return true }
        } while now < end
        return false
    }
}

struct VerifiedThumbnail: NSViewRepresentable {
    let file: MediaOriginal
    let client: ChecklistClient
    let rate: Double?
    let play: Bool
    let finished: (Bool) -> Void
    final class Loader { var task: Task<Void, Never>? }
    func makeCoordinator() -> Loader { Loader() }

    func makeNSView(context: Context) -> WitnessView {
        let view = WitnessView()
        view.setAccessibilityElement(true)
        view.setAccessibilityRole(.image)
        view.setAccessibilityLabel("Verified original · " + StripText.plain(file.name))
        context.coordinator.task = Task {
            do {
                let lease = try await file.readOriginal(using: client)
                defer { lease.discard() }
                guard lease.version == file.objectVersion, lease.sha256 == file.sha256 else { throw WatchIssue.changed }
                let reel = try await TakeReel.open(lease.url)
                if try await view.play(reel, rate: rate, autoplay: play), !Task.isCancelled { finished(true) }
            } catch { if !Task.isCancelled { finished(false) } }
        }
        return view
    }

    func updateNSView(_ view: WitnessView, context: Context) {}
    static func dismantleNSView(_ view: WitnessView, coordinator: Loader) { coordinator.task?.cancel() }
}
