import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// The kind of a picture that the page draws, by the name of its file.
package enum TakeKind {
    case movie, image

    package init?(name: String) {
        let type = UTType(filenameExtension: (name as NSString).pathExtension)
        if type?.conforms(to: .movie) == true { self = .movie }
        else if type?.conforms(to: .image) == true { self = .image }
        else { return nil }
    }

    /// The names of the candidates of an item, by their place. A picture goes by its file name when that is plain words, such as
    /// “Painted theater.png”. The names must tell all candidates apart, else each one has its number.
    package static func names(of count: Int, _ pictures: [(place: Int?, file: String)]) -> [String] {
        let named = pictures.sorted { ($0.place ?? -1) < ($1.place ?? -1) }, names = named.compactMap { plainName($0.file) }
        let isClear = named.map(\.place) == Array(0..<count) && Set(names.map { $0.lowercased() }).count == count
        return isClear ? names : (0..<count).map { "Candidate \($0 + 1)" }
    }

    private static func plainName(_ file: String) -> String? {
        let name = (file as NSString).deletingPathExtension
        guard Self(name: file) == .image, name.count <= 40, name.contains(" ") else { return nil }
        return name.allSatisfy { $0.isLetter || $0 == " " } ? name : nil
    }
}

/// What a picture still waits for before it counts as watched.
package enum TakeWatch: Equatable, Sendable { case loading, paused, partly, inactive, running, watched }

/// What a picture knows about its window. Tests replace it, because their windows never open.
@MainActor struct TakeSight {
    var isSeen: (NSWindow) -> Bool = { $0.isVisible && $0.occlusionState.contains(.visible) }
    /// A sheet covers the picture, so its window does not count then.
    var isActive: (NSWindow) -> Bool = { NSApp.isActive && ($0.isKeyWindow || $0.isMainWindow) && $0.attachedSheet == nil }
    static var current = TakeSight()
}

/// Starts the pictures of one card together, again when another one becomes ready later.
@MainActor final class TakeClock {
    private let pictures = NSHashTable<TakeCanvas>.weakObjects()

    fileprivate func add(_ picture: TakeCanvas) {
        pictures.add(picture)
        let start = CACurrentMediaTime() + 0.08
        for member in pictures.allObjects { member.begin(at: start) }
    }

    fileprivate func remove(_ picture: TakeCanvas) { pictures.remove(picture) }
}

/// Draws a verified original in a loop while it is in view, without sound and with sharp pixels.
struct TakePicture: NSViewRepresentable {
    let url: URL
    let clock: TakeClock
    let framesPerSecond: Double?
    let paused: Bool
    let watched: Bool
    /// The size of the picture, and whether it is a still one.
    let sized: (CGSize, Bool) -> Void
    let watch: (TakeWatch) -> Void
    let finished: () -> Void
    let failed: (any Error) -> Void

    func makeNSView(context: Context) -> TakeCanvas { TakeCanvas() }
    func updateNSView(_ view: TakeCanvas, context: Context) { view.show(self) }
    static func dismantleNSView(_ view: TakeCanvas, coordinator: ()) { view.stop() }
}

@MainActor final class TakeCanvas: NSView {
    private static let ahead = 6

    private var picture: TakePicture?
    private var reel: TakeReel?
    private var ready: [TakeFrame] = []
    /// A new number ends the reads and the timer of the time before.
    private var visit = 0
    private var opening = false, filling = false
    private var timer: Timer?
    private(set) var shown: TakeFrame?
    var holdsPictures: Bool { reel != nil }
    private var due = 0.0
    private var starvedSince: Double?
    /// The picture was wholly in view of an active window since its first frame.
    private var complete = false
    private var told: TakeWatch?

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layerContentsRedrawPolicy = .never
    }

    @available(*, unavailable) required init?(coder: NSCoder) { nil }

    override func makeBackingLayer() -> CALayer {
        let layer = CALayer()
        layer.contentsGravity = .resize
        layer.magnificationFilter = .nearest
        layer.minificationFilter = .trilinear
        return layer
    }

    func show(_ next: TakePicture) {
        let last = picture
        picture = next
        if last?.url != next.url { stop(); layer?.contents = nil }
        // A cleared inspection needs a new whole loop.
        if last?.watched == true, !next.watched { complete = false }
        look()
        if last?.paused != next.paused { advance() }
    }

    func stop() {
        visit += 1
        timer?.invalidate()
        (timer, reel, shown, starvedSince) = (nil, nil, nil, nil)
        (ready, opening, filling, complete) = ([], false, false, false)
        picture?.clock.remove(self)
    }

    /// The clock starts all pictures of a card at one time, each with its first frame.
    fileprivate func begin(at start: Double) {
        visit += 1
        (ready, filling, shown, complete, due) = ([], false, nil, false, start)
        refill(again: true)
        schedule(at: start)
    }

    // MARK: In view

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        let center = NotificationCenter.default
        center.removeObserver(self)
        guard let window else { return stop() }
        for name in [NSWindow.didChangeOcclusionStateNotification, NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification,
                     NSWindow.didBecomeMainNotification, NSWindow.didResignMainNotification, NSWindow.willBeginSheetNotification,
                     NSWindow.didEndSheetNotification, NSWindow.didResizeNotification] {
            center.addObserver(self, selector: #selector(changed), name: name, object: window)
        }
        center.addObserver(self, selector: #selector(closing), name: NSWindow.willCloseNotification, object: window)
        for name in [NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification] {
            center.addObserver(self, selector: #selector(changed), name: name, object: nil)
        }
        if let scroll = enclosingScrollView {
            scroll.contentView.postsBoundsChangedNotifications = true
            center.addObserver(self, selector: #selector(changed), name: NSView.boundsDidChangeNotification, object: scroll.contentView)
            // SwiftUI places the cards a moment after the page scrolled, so every view between the picture and the page counts.
            for view in sequence(first: self as NSView, next: \.superview) {
                view.postsFrameChangedNotifications = true
                center.addObserver(self, selector: #selector(changed), name: NSView.frameDidChangeNotification, object: view)
                if view === scroll.documentView { break }
            }
        }
        look()
    }

    override func viewDidHide() { super.viewDidHide(); look() }
    override func viewDidUnhide() { super.viewDidUnhide(); look() }

    override func setFrameSize(_ size: NSSize) {
        super.setFrameSize(size)
        look()
    }

    @objc private func changed() { look() }
    @objc private func closing() { stop() }

    private var isSeen: Bool {
        guard let window, !bounds.isEmpty, !isHiddenOrHasHiddenAncestor else { return false }
        return TakeSight.current.isSeen(window) && !inView.isEmpty
    }

    /// A still picture has nothing to pause, so the page's pause never keeps the owner from looking at it.
    private var isPaused: Bool { picture?.paused == true && reel?.isStill != true }

    /// The part of the picture that is in view. `visibleRect` alone is larger: a view that does not clip reports everything around it too.
    private var inView: CGRect { visibleRect.intersection(bounds) }
    private var isWhole: Bool { inView.width >= bounds.width - 1 && inView.height >= bounds.height - 1 }

    /// Reads and plays only in view. Otherwise the decoded pictures go away; the last one stays drawn where nobody sees it.
    private func look() {
        guard let picture else { return }
        guard isSeen else {
            if reel != nil || opening { stop() }
            return tell(picture.watched ? .watched : .partly)
        }
        if reel == nil, !opening { open(picture.url) }
        let active = window.map(TakeSight.current.isActive) == true
        if !isWhole || !active { complete = false }
        tell(waiting(picture, active))
    }

    private func waiting(_ picture: TakePicture, _ active: Bool) -> TakeWatch {
        if picture.watched { return .watched }
        if shown == nil { return .loading }
        if isPaused { return .paused }
        guard isWhole else { return .partly }
        return active ? .running : .inactive
    }

    /// SwiftUI may be updating now, so its state changes a moment later.
    private func tell(_ watch: TakeWatch) {
        guard told != watch, let report = picture?.watch else { return }
        told = watch
        DispatchQueue.main.async { report(watch) }
    }

    // MARK: Pictures

    private func open(_ url: URL) {
        opening = true
        let visit = visit
        Task { [weak self] in
            do {
                let reel = try await TakeReel.open(url)
                guard let self, self.visit == visit else { return }
                self.opening = false
                self.reel = reel
                self.picture?.sized(reel.size, reel.isStill)
                self.picture?.clock.add(self)
            } catch { self?.fail(error, in: visit) }
        }
    }

    private func refill(again: Bool = false) {
        guard let reel, !filling, ready.count < Self.ahead else { return }
        filling = true
        let visit = visit, count = Self.ahead - ready.count
        Task { [weak self] in
            do {
                let frames = try await reel.next(count, again: again)
                guard let self, self.visit == visit else { return }
                self.filling = false
                self.ready += frames
                if self.starvedSince != nil { self.advance() }
            } catch { self?.fail(error, in: visit) }
        }
    }

    private func fail(_ error: any Error, in visit: Int) {
        guard self.visit == visit, let picture else { return }
        stop()
        layer?.contents = nil
        self.picture = nil
        told = nil
        picture.failed(error)
    }

    private func schedule(at time: Double) {
        timer?.invalidate()
        let next = Timer(timeInterval: max(0.001, time - CACurrentMediaTime()), repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.advance() }
        }
        // Common modes: scrolling does not stop the pictures.
        RunLoop.main.add(next, forMode: .common)
        timer = next
    }

    private func advance() {
        look()
        guard let picture, reel != nil else { return }
        // A paused picture still draws its first frame. The card says that it is paused.
        if isPaused, shown != nil { complete = false; timer?.invalidate(); return }
        let now = CACurrentMediaTime()
        guard now >= due - 0.002 else { return schedule(at: due) }
        if shown?.isLast == true, complete, !picture.watched {
            complete = false
            picture.finished()
        }
        guard !ready.isEmpty else { return starve(now) }
        starvedSince = nil
        draw(ready.removeFirst(), now, picture)
        refill()
        look()
        if !isPaused { schedule(at: due) }
    }

    private func draw(_ frame: TakeFrame, _ now: Double, _ picture: TakePicture) {
        if frame.number == 0 { complete = true }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer?.contents = frame.image
        CATransaction.commit()
        let seconds = reel?.isStill == true ? frame.seconds : picture.framesPerSecond.map { 1 / $0 } ?? frame.seconds
        // The own rate counts from the last due time. After a long stop it starts again instead of rushing.
        due = (now - due > 0.25 ? now : due) + seconds
        shown = frame
    }

    /// The decoder is late. The last picture stays, but not for long without a word.
    private func starve(_ now: Double) {
        let since = starvedSince ?? now
        starvedSince = since
        complete = false
        guard now - since < 10 else { return fail(MediaPlaybackBudget.Refusal.timeout, in: visit) }
        refill()
        schedule(at: now + 0.05)
    }
}
