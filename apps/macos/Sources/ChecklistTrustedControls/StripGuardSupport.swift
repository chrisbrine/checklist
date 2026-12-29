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

final class StripGuardCleanup: @unchecked Sendable {
    var timer: Timer?
    var monitor: Any?
    var changes: [NSObjectProtocol] = []

    @MainActor private func clearNow() {
        changes.forEach(NotificationCenter.default.removeObserver)
        changes = []
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        timer?.invalidate()
        timer = nil
    }

    func releaseAll() {
        if Thread.isMainThread { MainActor.assumeIsolated { clearNow() } }
        else { Task { @MainActor [self] in clearNow() } }
    }
}

extension StripGuard {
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

    func observe(_ event: NSEvent) {
        if event.type == .keyDown, event.keyCode != 57 { keys.insert(event.keyCode) }
        if event.type == .keyUp { keys.remove(event.keyCode) }
        if event.type == .flagsChanged { reset() }
        if event.type == .leftMouseDown, let window = event.window, window === surface?.window {
            let point = window.convertPoint(toScreen: event.locationInWindow)
            let single = Self.history.single(at: point, time: event.timestamp, count: event.clickCount, interval: NSEvent.doubleClickInterval)
            lastClick = (event.timestamp, single)
        }
    }

    func controlFrames(in window: NSWindow) -> [String: CGRect]? {
        var frames = [String: CGRect]()
        for button in controls.allObjects where button.window === window {
            if scrolls && !button.visibleRect.contains(button.bounds) { continue }
            guard button.hit, frames[button.key] == nil else { return nil }
            frames[button.key] = window.convertToScreen(button.convert(button.bounds, to: nil))
        }
        return frames
    }

    func trusted(_ event: NSEvent, on button: DecisionButton) -> Bool {
        guard event.window === button.window, let cg = event.cgEvent else { return false }
        guard NSApp.currentEvent === event else { return false }
        return cg.getIntegerValueField(.eventSourceUnixProcessID) == 0 &&
            cg.getIntegerValueField(.eventSourceStateID) == Int64(CGEventSourceStateID.hidSystemState.rawValue)
    }
}
