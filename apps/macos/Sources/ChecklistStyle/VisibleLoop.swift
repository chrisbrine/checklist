import Foundation

/// Tracks one continuous witnessed draw loop of a `TakeReel` without depending on WebKit.
package struct VisibleLoop: Sendable {
    private var first: Double?
    private var until = 0.0
    private var next = 0
    private var finalFrame = false
    private var loop = false
    private var lastObservation = 0.0

    package init() {}

    package mutating func present(_ number: Int, last: Bool, seconds: Double, at time: Double, witnessed: Bool) {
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

    package mutating func seen(at time: Double, visible: Bool) -> Bool {
        guard visible, time >= lastObservation, time <= lastObservation + 0.12, time <= until + 0.12 else {
            self = Self()
            return false
        }
        lastObservation = time
        guard let first else { return false }
        return time >= first + 1 && (loop || (finalFrame && time >= until))
    }
}
