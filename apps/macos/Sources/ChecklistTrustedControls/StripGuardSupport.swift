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
