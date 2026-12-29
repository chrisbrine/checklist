import AppKit

@MainActor package final class StripGuard {
    private final class Cleanup: @unchecked Sendable {
        var timer: Timer?
        var monitor: Any?
        var changes: [NSObjectProtocol] = []
        weak var surface: NSView?
        var tracking: NSTrackingArea?

        @MainActor private func clearNow() {
            changes.forEach(NotificationCenter.default.removeObserver)
            changes = []
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            timer?.invalidate()
            timer = nil
            if let tracking { surface?.removeTrackingArea(tracking) }
            tracking = nil
            surface = nil
        }

        func releaseAll() {
            if Thread.isMainThread { MainActor.assumeIsolated { clearNow() } }
            else { Task { @MainActor [self] in clearNow() } }
        }
    }

    private static var history = ClickHistory()
    private let visible: @MainActor (NSView) -> Bool
    package init(visible: @escaping @MainActor (NSView) -> Bool = StripVisibility.clear) { self.visible = visible }
    deinit { cleanup.releaseAll() }

    private let cleanup = Cleanup()
    private var input = StripInput()
    private var last: TimeInterval = 0
    private var focus: ObjectIdentifier?
    private var layout: [String: CGRect] = [:]
    private let controls = NSHashTable<DecisionButton>.weakObjects()
    private var keys: Set<UInt16> = []
    private var hovered = false
    private var idleRested = false
    private var held: Bool {
        if !keys.isEmpty || NSEvent.pressedMouseButtons != 0 { return true }
        return StripInput.keyHeld { CGEventSource.keyState(.combinedSessionState, key: $0) }
    }
    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }
    var isTimerRunning: Bool { cleanup.timer != nil }
    package weak var surface: NSView?
    package var shortcut: (String) -> Void = { _ in }
    package var handleKey: (NSEvent) -> Bool = { _ in false }
    package var scrolls = false
    package var focusedKey: String? { (surface?.window?.firstResponder as? DecisionButton)?.key }
    package var refused: () -> Void = {}
    package var current: () -> Bool = { false }

    func start(_ view: NSView) {
        stop()
        surface = view
        cleanup.surface = view
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                  owner: view, userInfo: nil)
        view.addTrackingArea(area)
        cleanup.tracking = area
        let interrupts = [NSApplication.didResignActiveNotification, NSWindow.didResignKeyNotification,
                          NSWindow.willBeginSheetNotification, NSWindow.didChangeOcclusionStateNotification]
        let wakes = [NSApplication.didBecomeActiveNotification, NSWindow.didBecomeKeyNotification,
                     NSWindow.didEndSheetNotification]
        cleanup.changes = interrupts.map { name in
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.interrupted() }
            }
        } + wakes.map { name in
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.wake() }
            }
        }
        cleanup.monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyUp, .keyDown, .leftMouseDown, .flagsChanged, .mouseEntered, .mouseExited]) { [weak self] event in
            let handled = MainActor.assumeIsolated { self?.handleEvent(event) ?? false }
            return handled ? nil : event
        }
        ensureTimer()
    }

    private func handleEvent(_ event: NSEvent) -> Bool {
        if event.type == .mouseEntered || event.type == .mouseExited {
            updateHover(event)
            return false
        }
        observe(event)
        guard event.type == .keyDown, let window = surface?.window,
              window === event.window, window.isKeyWindow, window.attachedSheet == nil else { return false }
        return handleKey(event)
    }

    private func updateHover(_ event: NSEvent) {
        guard let area = cleanup.tracking, event.trackingArea === area else { return }
        hovered = event.type == .mouseEntered
        if hovered { wake() }
    }

    private var needsActiveSampling: Bool {
        guard let surface, surface.window != nil, !surface.isHiddenOrHasHiddenAncestor, current() else { return false }
        if !input.resting(at: now) { return true }
        let actionFocused = focusedKey.map { $0 != "title" } ?? false
        if actionFocused || hovered { return true }
        return surface.bounds.contains(surface.convert(surface.window!.mouseLocationOutsideOfEventStream, from: nil))
    }

    private func ensureTimer() {
        guard cleanup.timer == nil, surface != nil else { return }
        let timer = Timer(timeInterval: 0.10, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
        RunLoop.main.add(timer, forMode: .common)
        cleanup.timer = timer
    }

    private func stopTimer() {
        cleanup.timer?.invalidate()
        cleanup.timer = nil
    }

    private func wake() {
        guard surface != nil else { return }
        if needsActiveSampling { ensureTimer() }
    }

    // Sample at 10 Hz only while settling or actively hovered/focused on an action button; stop completely when idle.
    private func tick() {
        guard sample() else {
            if !current() || surface?.window == nil || surface?.isHiddenOrHasHiddenAncestor == true { stopTimer() }
            return
        }
        if !needsActiveSampling {
            idleRested = input.resting(at: now)
            stopTimer()
        }
    }

    private func interrupted() {
        keys.removeAll()
        hovered = false
        reset()
        stopTimer()
    }

    func stop() {
        cleanup.releaseAll()
        surface = nil
        hovered = false
        reset()
    }

    package func reset() {
        idleRested = false
        input.reset(held: held)
        if surface != nil, needsActiveSampling { ensureTimer() }
    }

    func register(_ button: DecisionButton) { controls.add(button) }

    @discardableResult
    package func focus(_ key: String) -> Bool {
        guard let target = controls.allObjects.first(where: { $0.window != nil && $0.key == key && $0.isEnabled }) else { return false }
        if scrolls { target.scrollToVisible(target.bounds) }
        let focused = target.window?.makeFirstResponder(target) == true
        reset()
        return focused
    }

    package func neutral() { focus("title") }

    /// The strip comes to rest by itself: it has just appeared, or the state of its record changed. Nobody pressed anything, so a field in
    /// which somebody types keeps the keyboard, also one that is not in the strip.
    package func rest() { if !isTyping { neutral() } }
    /// Somebody types in a text of the window, on this strip or anywhere else.
    package var isTyping: Bool { (surface?.window?.firstResponder as? NSTextView)?.isEditable == true }
    package var receiptFocused: Bool { (surface?.window?.firstResponder as? DecisionButton)?.key == "previous" }

    private func observe(_ event: NSEvent) {
        if event.type == .keyDown, event.keyCode != 57 { keys.insert(event.keyCode) }
        if event.type == .keyUp { keys.remove(event.keyCode) }
        if event.type == .flagsChanged { reset() }
        if event.type == .leftMouseDown, let window = event.window, window === surface?.window {
            let point = window.convertPoint(toScreen: event.locationInWindow)
            let single = Self.history.single(at: point, time: event.timestamp, count: event.clickCount, interval: NSEvent.doubleClickInterval)
            lastClick = (event.timestamp, single)
        }
    }

    private var lastClick: (time: Double, single: Bool)?

    private func clipped(_ button: DecisionButton) -> Bool {
        scrolls && !button.visibleRect.contains(button.bounds)
    }

    private func controlFrames(in window: NSWindow) -> [String: CGRect]? {
        var frames = [String: CGRect]()
        for button in controls.allObjects where button.window === window {
            if clipped(button) { continue }
            guard button.hit, frames[button.key] == nil else { return nil }
            frames[button.key] = window.convertToScreen(button.convert(button.bounds, to: nil))
        }
        return frames
    }

    func sample(allowIdle: Bool = false) -> Bool {
        let time = now
        guard let surface, visible(surface), let window = surface.window, current(),
              let frames = controlFrames(in: window) else { reset(); return false }
        let position = window.firstResponder.map(ObjectIdentifier.init)
        let gapExpired = time - last > 0.12 && !(allowIdle && idleRested)
        if position != focus || layout != frames || gapExpired { reset() }
        (focus, layout, last) = (position, frames, time)
        input.presented(at: time, held: held)
        if input.resting(at: time) { idleRested = true }
        return true
    }

    private func trusted(_ event: NSEvent, on button: DecisionButton) -> Bool {
        guard event.window === button.window, let cg = event.cgEvent else { return false }
        guard NSApp.currentEvent === event else { return false }
        return cg.getIntegerValueField(.eventSourceUnixProcessID) == 0 &&
            cg.getIntegerValueField(.eventSourceStateID) == Int64(CGEventSourceStateID.hidSystemState.rawValue)
    }

    func down(_ event: NSEvent?, on button: DecisionButton, source: StripInput.Source) -> Bool {
        guard sample(allowIdle: true), button.isEnabled, button.hit else { return false }
        let single = source != .mouse || (lastClick?.time == event?.timestamp && lastClick?.single == true)
        let press = StripInput.Press(source: source, control: button.key, onset: event?.timestamp ?? now)
        return input.begin(press, trusted: event.map { trusted($0, on: button) } ?? (source == .accessibility),
                           focused: button.window?.firstResponder === button, single: single)
    }

    func up(_ event: NSEvent?, on button: DecisionButton, source: StripInput.Source) -> Bool {
        guard sample(allowIdle: true), button.isEnabled, button.hit,
              event.map({ trusted($0, on: button) }) ?? (source == .accessibility),
              input.consume(source, control: button.key, now: now) else { reset(); refused(); return false }
        reset()
        button.activate()
        return true
    }
}
