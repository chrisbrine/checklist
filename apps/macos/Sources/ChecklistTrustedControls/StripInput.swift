import AppKit

@MainActor package final class StripGuard {
    static var history = ClickHistory()
    private static let activeInterval: TimeInterval = 0.06
    private static let watchInterval: TimeInterval = 0.25
    private let visible: @MainActor (NSView) -> Bool
    private let systemVisibility: Bool
    package init(visible: (@MainActor (NSView) -> Bool)? = nil) {
        systemVisibility = visible == nil
        self.visible = visible ?? StripVisibility.clear
    }
    deinit { cleanup.releaseAll() }

    private let cleanup = StripGuardCleanup()
    private var input = StripInput()
    private var last: TimeInterval = 0
    private var focus: ObjectIdentifier?
    private var layout: [String: CGRect] = [:]
    let controls = NSHashTable<DecisionButton>.weakObjects()
    var keys: Set<UInt16> = []
    var lastClick: (time: Double, single: Bool)?
    private var suspended = false
    private var timerInterval: TimeInterval = 0
    private var held: Bool {
        if !keys.isEmpty || NSEvent.pressedMouseButtons != 0 { return true }
        return StripInput.keyHeld { CGEventSource.keyState(.combinedSessionState, key: $0) }
    }
    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }
    var isTimerRunning: Bool { cleanup.timer != nil }
    var activeTimerInterval: TimeInterval { timerInterval }
    package weak var surface: NSView?
    package var shortcut: (String) -> Void = { _ in }
    package var handleKey: (NSEvent) -> Bool = { _ in false }
    package var scrolls = false
    package var focusedKey: String? { (surface?.window?.firstResponder as? DecisionButton)?.key }
    package var refused: () -> Void = {}
    package var current: () -> Bool = { false } { didSet { wake() } }

    func start(_ view: NSView) {
        stop()
        surface = view
        suspended = false
        installObservers()
        cleanup.monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyUp, .keyDown, .leftMouseDown, .flagsChanged]) { [weak self] event in
            let handled = MainActor.assumeIsolated { self?.handleEvent(event) ?? false }
            return handled ? nil : event
        }
        wake()
    }

    private func installObservers() {
        let center = NotificationCenter.default
        let appDown = [NSApplication.didResignActiveNotification]
        let winDown = [NSWindow.didResignKeyNotification, NSWindow.willBeginSheetNotification]
        let appUp = [NSApplication.didBecomeActiveNotification]
        let winUp = [NSWindow.didBecomeKeyNotification, NSWindow.didEndSheetNotification]
        cleanup.changes = appDown.map { name in
            center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.interrupted(windowID: nil) }
            }
        } + winDown.map { name in
            center.addObserver(forName: name, object: nil, queue: .main) { [weak self] note in
                let id = note.object.map { ObjectIdentifier($0 as AnyObject) }
                MainActor.assumeIsolated { self?.interrupted(windowID: id) }
            }
        } + appUp.map { name in
            center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.resumed(windowID: nil) }
            }
        } + winUp.map { name in
            center.addObserver(forName: name, object: nil, queue: .main) { [weak self] note in
                let id = note.object.map { ObjectIdentifier($0 as AnyObject) }
                MainActor.assumeIsolated { self?.resumed(windowID: id) }
            }
        } + [center.addObserver(forName: NSWindow.didChangeOcclusionStateNotification, object: nil, queue: .main) { [weak self] note in
            let id = note.object.map { ObjectIdentifier($0 as AnyObject) }
            MainActor.assumeIsolated { self?.occlusionChanged(windowID: id) }
        }]
    }

    private func handleEvent(_ event: NSEvent) -> Bool {
        observe(event)
        guard event.type == .keyDown, let window = surface?.window,
              window === event.window, window.isKeyWindow, window.attachedSheet == nil else { return false }
        return handleKey(event)
    }

    private var canMonitor: Bool {
        guard let surface, let window = surface.window, !surface.isHiddenOrHasHiddenAncestor, !suspended else { return false }
        return !systemVisibility || StripVisibility.foreground(window)
    }

    private func scheduleTimer(interval: TimeInterval) {
        guard surface != nil else { return }
        if cleanup.timer != nil, timerInterval == interval { return }
        stopTimer()
        timerInterval = interval
        let timer = Timer(timeInterval: interval, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
        RunLoop.main.add(timer, forMode: .common)
        cleanup.timer = timer
    }

    private func stopTimer() {
        cleanup.timer?.invalidate()
        cleanup.timer = nil
        timerInterval = 0
    }

    func wake() {
        guard canMonitor else { input.reset(held: held); stopTimer(); return }
        if current() {
            scheduleTimer(interval: Self.activeInterval)
            _ = sample()
        } else {
            scheduleTimer(interval: Self.watchInterval)
        }
    }

    /// Active ~10.5 Hz visibility sampling runs ONLY while foreground, unobstructed-eligible, and `current() == true`.
    /// When `current() == false`, checks only the in-memory closure (zero WindowServer/sysctl calls).
    /// When backgrounded, non-key, occluded, or sheet-covered, stops the timer completely (0 Hz).
    private func tick() {
        guard canMonitor else { reset(); stopTimer(); return }
        guard current() else {
            input.reset(held: held)
            scheduleTimer(interval: Self.watchInterval)
            return
        }
        scheduleTimer(interval: Self.activeInterval)
        _ = sample()
    }

    private func matchesWindow(_ windowID: ObjectIdentifier?) -> Bool {
        windowID == nil || windowID == surface?.window.map(ObjectIdentifier.init)
    }

    private func interrupted(windowID: ObjectIdentifier?) {
        guard matchesWindow(windowID) else { return }
        keys.removeAll()
        suspended = true
        input.reset(held: held)
        stopTimer()
    }

    private func resumed(windowID: ObjectIdentifier?) {
        guard matchesWindow(windowID) else { return }
        suspended = false
        wake()
    }

    private func occlusionChanged(windowID: ObjectIdentifier?) {
        guard let surfaceWindow = surface?.window, windowID == ObjectIdentifier(surfaceWindow) else { return }
        input.reset(held: held)
        if surfaceWindow.occlusionState.contains(.visible) {
            suspended = false
            wake()
        } else {
            suspended = true
            stopTimer()
        }
    }

    func stop() {
        cleanup.releaseAll()
        surface = nil
        suspended = false
        timerInterval = 0
        input.reset(held: held)
    }

    package func reset() {
        input.reset(held: held)
        if canMonitor {
            scheduleTimer(interval: current() ? Self.activeInterval : Self.watchInterval)
        } else {
            stopTimer()
        }
    }

    func register(_ button: DecisionButton) { controls.add(button) }

    func sample() -> Bool {
        let time = now
        guard let surface, let window = surface.window, !surface.isHiddenOrHasHiddenAncestor,
              current(), visible(surface), let frames = controlFrames(in: window) else {
            input.reset(held: held)
            return false
        }
        let position = window.firstResponder.map(ObjectIdentifier.init)
        if position != focus || layout != frames || time - last > 0.12 { input.reset(held: held) }
        (focus, layout, last) = (position, frames, time)
        input.presented(at: time, held: held)
        return true
    }

    func down(_ event: NSEvent?, on button: DecisionButton, source: StripInput.Source) -> Bool {
        guard sample(), button.isEnabled, button.hit else { return false }
        let single = source != .mouse || (lastClick?.time == event?.timestamp && lastClick?.single == true)
        let press = StripInput.Press(source: source, control: button.key, onset: event?.timestamp ?? now)
        return input.begin(press, trusted: event.map { trusted($0, on: button) } ?? (source == .accessibility),
                           focused: button.window?.firstResponder === button, single: single)
    }

    func up(_ event: NSEvent?, on button: DecisionButton, source: StripInput.Source) -> Bool {
        guard sample(), button.isEnabled, button.hit,
              event.map({ trusted($0, on: button) }) ?? (source == .accessibility),
              input.consume(source, control: button.key, now: now) else { reset(); refused(); return false }
        reset()
        button.activate()
        return true
    }
}
