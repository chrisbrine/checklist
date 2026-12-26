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

/// A visibility bit alone is insufficient. Use the WindowServer's front-to-back order,
/// including windows from other processes and transient menus, in global screen coordinates.
@MainActor enum StripVisibility {
    private static func foreground(_ window: NSWindow) -> Bool {
        NSApp.isActive && window.isKeyWindow && window.isOnActiveSpace && window.isVisible &&
            !window.isMiniaturized && window.attachedSheet == nil && window.alphaValue == 1 &&
            window.occlusionState.contains(.visible)
    }

    static func clear(_ view: NSView) -> Bool {
        guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
              session["CGSSessionScreenIsLocked"] as? Bool != true,
              let window = view.window, foreground(window), !view.isHiddenOrHasHiddenAncestor,
              !view.bounds.isEmpty, view.visibleRect.contains(view.bounds),
              let top = NSScreen.screens.first?.frame.maxY else { return false }
        let rect = window.convertToScreen(view.convert(view.bounds, to: nil))
        guard NSScreen.screens.contains(where: { $0.frame.contains(rect) }),
              let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] else { return false }
        let flipped = CGRect(x: rect.minX, y: top - rect.maxY, width: rect.width, height: rect.height)
        return uncovered(flipped, window: window.windowNumber, windows: windows)
    }

    static func uncovered(_ rect: CGRect, window: Int, windows: [[String: Any]]) -> Bool {
        for row in windows {
            guard let number = row[kCGWindowNumber as String] as? Int else { return false }
            if number == window { return true }
            guard let bounds = row[kCGWindowBounds as String] as? NSDictionary,
                  let frame = CGRect(dictionaryRepresentation: bounds) else { return false }
            if frame.intersects(rect), (row[kCGWindowAlpha as String] as? Double) != 0 { return false }
        }
        return false
    }
}

@MainActor final class StripGuard {
    private static var history = ClickHistory()
    private let visible: @MainActor (NSView) -> Bool
    init(visible: @escaping @MainActor (NSView) -> Bool = StripVisibility.clear) { self.visible = visible }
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
        return (0..<128).contains { CGEventSource.keyState(.combinedSessionState, key: CGKeyCode($0)) }
    }
    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }
    weak var surface: NSView?
    var shortcut: (String) -> Void = { _ in }
    var refused: () -> Void = {}
    var current: () -> Bool = { false }

    func start(_ view: NSView) {
        stop()
        surface = view
        let timer = Timer(timeInterval: 1 / 30, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { _ = self?.sample() }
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
            MainActor.assumeIsolated { self?.observe(event) }
            return event
        }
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

    func reset() { input.reset(held: held) }
    func register(_ button: DecisionButton) { controls.add(button) }

    func focus(_ key: String) {
        guard let target = controls.allObjects.first(where: { $0.window != nil && $0.key == key && $0.isEnabled }) else { return }
        target.window?.makeFirstResponder(target)
        reset()
    }

    func neutral() { focus("title") }
    var receiptFocused: Bool { (surface?.window?.firstResponder as? DecisionButton)?.key == "previous" }

    private func observe(_ event: NSEvent) {
        if event.type == .keyDown { keys.insert(event.keyCode) }
        if event.type == .keyUp { keys.remove(event.keyCode) }
        if event.type == .flagsChanged { reset() }
        if event.type == .leftMouseDown, let window = event.window, window === surface?.window {
            let point = window.convertPoint(toScreen: event.locationInWindow)
            let single = Self.history.single(at: point, time: event.timestamp, count: event.clickCount, interval: NSEvent.doubleClickInterval)
            lastClick = (event.timestamp, single)
        }
    }

    private var lastClick: (time: Double, single: Bool)?

    func sample() -> Bool {
        let time = now
        guard let surface, visible(surface), let window = surface.window, current() else {
            reset()
            return false
        }
        let position = window.firstResponder.map(ObjectIdentifier.init)
        var frames = [String: CGRect]()
        for button in controls.allObjects where button.window === window {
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
