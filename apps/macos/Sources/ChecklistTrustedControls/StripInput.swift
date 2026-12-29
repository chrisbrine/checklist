import AppKit

/// One continuous timeline for all controls, including ones replaced under a held button.
struct StripInput {
    enum Source: Equatable {
        case mouse, key(UInt16), accessibility
    }

    struct Press: Equatable {
        let source: Source
        let control: String
        let onset: TimeInterval
    }

    private var since: TimeInterval?
    private var pending: Press?
    private var requireRelease = false

    func resting(at time: TimeInterval) -> Bool {
        guard let since else { return false }
        return pending == nil && time >= since + 0.4
    }

    static func keyHeld(_ down: (CGKeyCode) -> Bool) -> Bool {
        (0..<128).contains { $0 != 57 && down(CGKeyCode($0)) }
    }

    mutating func reset(held: Bool) {
        since = nil
        pending = nil
        requireRelease = held
    }

    mutating func presented(at now: TimeInterval, held: @autoclosure () -> Bool) {
        guard since == nil else { return }
        if requireRelease && held() { return }
        requireRelease = false
        since = now
    }

    mutating func begin(_ input: Press, trusted: Bool, focused: Bool, single: Bool) -> Bool {
        guard pending == nil else { pending = nil; return false }
        guard trusted, single, !requireRelease, let since,
              input.onset >= since + 0.400,
              focused || input.source == .mouse else { return false }
        pending = input
        return true
    }

    mutating func consume(_ source: Source, control: String, now: TimeInterval) -> Bool {
        defer { pending = nil }
        guard let pending, pending.source == source, pending.control == control else { return false }
        return now >= pending.onset && now <= pending.onset + 0.500
    }
}

struct ClickHistory {
    private var previous: (time: TimeInterval, point: CGPoint)?

    mutating func single(at point: CGPoint, time: TimeInterval, count: Int, interval: TimeInterval) -> Bool {
        defer { previous = (time, point) }
        guard count == 1 else { return false }
        guard let previous, time <= previous.time + interval else { return true }
        return hypot(point.x - previous.point.x, point.y - previous.point.y) > 8
    }
}

@MainActor package final class StripGuard {
    private static var history = ClickHistory()
    private let visible: @MainActor (NSView) -> Bool
    package init(visible: @escaping @MainActor (NSView) -> Bool = StripVisibility.clear) { self.visible = visible }
    private var input = StripInput()
    private var last: TimeInterval = 0
    private var focus: ObjectIdentifier?
    private var layout: [String: CGRect] = [:]
    private let controls = NSHashTable<DecisionButton>.weakObjects()
    private var timer: Timer?
    private var monitor: Any?
    private var changes: [NSObjectProtocol] = []
    private var keys: Set<UInt16> = []
    private var held: Bool {
        if !keys.isEmpty || NSEvent.pressedMouseButtons != 0 { return true }
        return StripInput.keyHeld { CGEventSource.keyState(.combinedSessionState, key: $0) }
    }
    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }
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
        let timer = Timer(timeInterval: 1 / 30, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
        RunLoop.main.add(timer, forMode: .common)
        self.timer = timer
        let events = [NSApplication.didResignActiveNotification, NSWindow.didResignKeyNotification,
                      NSWindow.willBeginSheetNotification, NSWindow.didChangeOcclusionStateNotification]
        changes = events.map { name in
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.interrupted() }
            }
        }
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyUp, .keyDown, .leftMouseDown, .flagsChanged]) { [weak self] event in
            let handled = MainActor.assumeIsolated {
                self?.observe(event)
                guard let self, event.type == .keyDown, let window = self.surface?.window,
                      window === event.window, window.isKeyWindow, window.attachedSheet == nil else { return false }
                return self.handleKey(event)
            }
            if handled { return nil }
            return event
        }
    }

    // Keep sampling below the 120 ms continuity limit. Input always samples synchronously.
    private func tick() {
        if now - last < 0.08, input.resting(at: now), let surface, let window = surface.window,
           (window.firstResponder as? DecisionButton)?.key ?? "title" == "title",
           !surface.bounds.contains(surface.convert(window.mouseLocationOutsideOfEventStream, from: nil)) { return }
        _ = sample()
    }

    private func interrupted() {
        keys.removeAll()
        reset()
    }

    func stop() {
        changes.forEach(NotificationCenter.default.removeObserver)
        changes = []
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        timer?.invalidate()
        surface = nil
        reset()
    }

    package func reset() { input.reset(held: held) }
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

    func sample() -> Bool {
        let time = now
        guard let surface, visible(surface), let window = surface.window, current() else {
            reset()
            return false
        }
        let position = window.firstResponder.map(ObjectIdentifier.init)
        var frames = [String: CGRect]()
        for button in controls.allObjects where button.window === window {
            if clipped(button) { continue }
            guard button.hit, frames[button.key] == nil else { reset(); return false }
            frames[button.key] = window.convertToScreen(button.convert(button.bounds, to: nil))
        }
        if position != focus || layout != frames || time - last > 0.12 { reset() }
        (focus, layout, last) = (position, frames, time)
        input.presented(at: time, held: held)
        return true
    }

    private func trusted(_ event: NSEvent, on button: DecisionButton) -> Bool {
        guard event.window === button.window, let cg = event.cgEvent else { return false }
        guard NSApp.currentEvent === event else { return false }
        return cg.getIntegerValueField(.eventSourceUnixProcessID) == 0 &&
            cg.getIntegerValueField(.eventSourceStateID) == Int64(CGEventSourceStateID.hidSystemState.rawValue)
    }

    func down(_ event: NSEvent?, on button: DecisionButton, source: StripInput.Source) -> Bool {
        guard sample(), button.isEnabled, button.hit else { return false }
        let single = source != .mouse || (lastClick?.time == event?.timestamp && lastClick?.single == true)
        let press = StripInput.Press(source: source, control: button.key, onset: event?.timestamp ?? now)
        return input.begin(press, trusted: event.map { trusted($0, on: button) } ?? (source == .accessibility),
                           focused: button.window?.firstResponder === button, single: single)
    }

    func up(_ event: NSEvent?, on button: DecisionButton, source: StripInput.Source) -> Bool {
        guard sample(), button.isEnabled, button.hit, event.map({ trusted($0, on: button) }) ?? (source == .accessibility),
              input.consume(source, control: button.key, now: now) else { reset(); refused(); return false }
        reset()
        button.activate()
        return true
    }
}
