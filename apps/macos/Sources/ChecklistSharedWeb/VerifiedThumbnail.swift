import ChecklistTrustedControls
import ChecklistEvidence
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

typealias VisibleLoop = ChecklistStyle.VisibleLoop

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
        let reel = try await TakeReel.open(url, limit: MediaPlaybackBudget.comparison)
        guard let first = try await reel.next(1).first else { throw WatchIssue.unsupported }
        try Task.checkCancellation()
        show(first.image); retainThumb(first.image)
    }

    func play(_ reel: TakeReel, rate: Double?, autoplay: Bool,
              isVisible: @MainActor (NSView) -> Bool = StripVisibility.clear) async throws -> Bool {
        loop = VisibleLoop()
        while !Task.isCancelled {
            guard let frame = try await reel.next(1).first else { throw WatchIssue.unsupported }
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

    @MainActor final class Loader {
        var task: Task<Void, Never>?
        private(set) var play = false
        private var waiter: CheckedContinuation<Void, any Error>?

        func setPlay(_ next: Bool) {
            play = next
            if next { resume(with: .success(())) }
        }

        func waitForPlay() async throws {
            if play { return }
            try await withTaskCancellationHandler {
                try await withCheckedThrowingContinuation { continuation in
                    if play { continuation.resume() }
                    else if Task.isCancelled { continuation.resume(throwing: CancellationError()) }
                    else { waiter = continuation }
                }
            } onCancel: {
                Task { @MainActor [weak self] in self?.resume(with: .failure(CancellationError())) }
            }
        }

        func cancel() {
            task?.cancel()
            task = nil
            resume(with: .failure(CancellationError()))
        }

        private func resume(with result: Result<Void, any Error>) {
            guard let pending = waiter else { return }
            waiter = nil
            pending.resume(with: result)
        }
    }

    func makeCoordinator() -> Loader { Loader() }

    func makeNSView(context: Context) -> WitnessView {
        let view = WitnessView()
        view.setAccessibilityElement(true)
        view.setAccessibilityRole(.image)
        view.setAccessibilityLabel("Verified original · " + StripText.plain(file.name))
        let loader = context.coordinator
        loader.setPlay(play)
        loader.task = Task {
            var step = PreviewLog.Step.reading
            do {
                let lease = try await readFile()
                defer { lease.discard() }
                step = .checking
                guard lease.version == file.objectVersion, lease.sha256 == file.sha256 else { throw WatchIssue.changed }
                step = .playing
                if try await watch(view, url: lease.url, loader: loader), !Task.isCancelled { finished(true) }
            } catch where !Task.isCancelled {
                PreviewLog.failed(step, error)
                finished(false)
            } catch {}
        }
        return view
    }

    /// Both can be seen: this picture in the strip, and its take on the page.
    @MainActor func isVisible(_ view: NSView, clear: @MainActor (NSView) -> Bool = StripVisibility.clear) -> Bool { onScreen() && clear(view) }

    func readFile() async throws -> EvidenceFile {
        let needsRelease: Bool = if case .attachment = file { true } else { false }
        let fetch: @Sendable () async throws -> EvidenceFile = { [file, client, needsRelease] in
            let loaded = try await readTwice {
                try await OwnerReadNamespace.$current.withValue("strip-" + UUID().uuidString) {
                    try await file.readOriginal(using: client)
                }
            }
            if needsRelease, !loaded.released { loaded.discard(); throw WatchIssue.changed }
            return loaded
        }
        guard let project = file.projectID, let version = file.objectVersion, let digest = file.sha256 else {
            return try await fetch()
        }
        let scope = try await client.currentProjectScope(project)
        let ext = URL(fileURLWithPath: file.name).pathExtension
        let key = SharedEvidenceCache.Key(client: client, scope: scope, project: project,
                                          object: (version, digest, file.size, ext))
        return try await SharedEvidenceCache.shared.acquire(key: key, requiresReleased: needsRelease, fetch: fetch)
    }

    private func watch(_ view: WitnessView, url: URL, loader: Loader) async throws -> Bool {
        let reel = try await TakeReel.open(url, limit: MediaPlaybackBudget.comparison)
        if !loader.play && !reel.isStill {
            _ = try await view.play(reel, rate: rate, autoplay: false, isVisible: { isVisible($0) })
            try await loader.waitForPlay()
            _ = try await reel.next(0, again: true)
        } else if !isVisible(view) {
            try await view.showPoster(url)
        }
        while !Task.isCancelled {
            if !loader.play && !reel.isStill { try await loader.waitForPlay(); continue }
            guard isVisible(view) else { try await Task.sleep(for: .milliseconds(125)); continue }
            if try await counts(reel, in: view, loader: loader) { return true }
            _ = try await reel.next(0, again: true)
            if loader.play || reel.isStill { try await Task.sleep(for: .milliseconds(125)) }
        }
        return false
    }

    private func counts(_ reel: TakeReel, in view: WitnessView, loader: Loader) async throws -> Bool {
        let active: @MainActor (NSView) -> Bool = { isVisible($0) && (reel.isStill || loader.play) }
        guard try await view.play(reel, rate: rate, autoplay: loader.play, isVisible: active) else { return false }
        return try await settles(view)
    }

    /// Waits for the page after the loop. A take that leaves the screen meanwhile was not watched to the end.
    @MainActor func settles(_ view: NSView, clear: @MainActor (NSView) -> Bool = StripVisibility.clear) async throws -> Bool {
        while isVisible(view, clear: clear), !isSettled() { try await Task.sleep(for: .milliseconds(40)) }
        return isVisible(view, clear: clear)
    }

    func updateNSView(_ view: WitnessView, context: Context) { context.coordinator.setPlay(play) }
    static func dismantleNSView(_ view: WitnessView, coordinator: Loader) { coordinator.cancel(); view.clear() }
}
