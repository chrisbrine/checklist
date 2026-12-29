import Combine
import CryptoKit
import Foundation
import os

/// Holds a lazily created value inside SwiftUI `@StateObject`, avoiding eager `@State(initialValue:)` allocations
/// on every parent `body` re-evaluation.
@MainActor
package final class RetainedState<Value>: ObservableObject {
    @Published package var value: Value

    package init(_ value: Value) { self.value = value }
}

/// Coalesces rapid triggers into a single debounced, serialized async drain loop.
@MainActor
package final class CoalescedSaver {
    package var delay: Duration
    private var debounce: Task<Void, Never>?
    private var active: Task<Void, Never>?
    private var scheduled = false
    private var ready = false
    private var cancelled = false

    package init(delay: Duration) { self.delay = delay }

    package func schedule(immediate: Bool = false, work: @escaping @MainActor () async -> Void) {
        guard !cancelled else { return }
        if immediate || delay == .zero {
            scheduled = false
            ready = true
            debounce?.cancel(); debounce = nil
            start(work)
            return
        }
        scheduled = true
        debounce?.cancel()
        let wait = delay
        debounce = Task {
            do { try await Task.sleep(for: wait) } catch { return }
            guard !self.cancelled else { return }
            self.debounce = nil
            self.scheduled = false
            self.ready = true
            self.start(work)
        }
    }

    package func flush(work: @escaping @MainActor () async -> Void) async {
        debounce?.cancel(); debounce = nil
        if !cancelled, scheduled || ready {
            scheduled = false
            ready = true
            start(work)
        }
        while let running = active { await running.value }
    }

    package func cancel() {
        cancelled = true
        resetState()
    }

    package func reset() {
        cancelled = false
        resetState()
    }

    private func resetState() {
        scheduled = false
        ready = false
        debounce?.cancel(); debounce = nil
    }

    private func start(_ work: @escaping @MainActor () async -> Void) {
        guard active == nil else { return }
        active = Task {
            defer { self.active = nil }
            while !self.cancelled, self.ready {
                self.ready = false
                await work()
            }
        }
    }
}

/// Shared Unicode bidirectional control stripping for untrusted display text.
package enum BidiText {
    package static func isBidiControl(_ scalar: UnicodeScalar) -> Bool {
        let value = scalar.value
        return (0x202A...0x202E).contains(value)
            || (0x2066...0x2069).contains(value)
            || value == 0x200E || value == 0x200F || value == 0x061C
    }

    package static func stripBidi(_ text: String) -> String {
        guard text.unicodeScalars.contains(where: isBidiControl) else { return text }
        return String(text.unicodeScalars.filter { !isBidiControl($0) })
    }
}

/// Thread-safe cached `DateFormatter` pool avoiding per-call formatter instantiation while honoring autoupdating time zones and calendars.
package enum CachedDateFormat {
    private struct Key: Hashable {
        let pattern: String
        let localeID: String
        let timeZoneID: String
        let isAutoupdating: Bool
        let calendarID: String
    }

    private final class Store: @unchecked Sendable {
        var formatters: [Key: DateFormatter] = [:]
    }

    private static let cache = OSAllocatedUnfairLock(initialState: Store())

    package static func format(
        _ date: Date,
        pattern: String,
        timeZone: TimeZone = .autoupdatingCurrent,
        locale: Locale = Locale(identifier: "en_US_POSIX"),
        calendar: Calendar? = nil
    ) -> String {
        let autoupdating = timeZone == TimeZone.autoupdatingCurrent
        let key = Key(
            pattern: pattern,
            localeID: locale.identifier,
            timeZoneID: autoupdating ? "__autoupdating__" : timeZone.identifier,
            isAutoupdating: autoupdating,
            calendarID: calendar.map { String(describing: $0.identifier) } ?? ""
        )
        return cache.withLock { store in
            let formatter: DateFormatter
            if let existing = store.formatters[key] {
                formatter = existing
            } else {
                if store.formatters.count >= 64 { store.formatters.removeAll() }
                let created = DateFormatter()
                created.locale = locale
                created.dateFormat = pattern
                store.formatters[key] = created
                formatter = created
            }
            let resolvedZone = autoupdating ? TimeZone.autoupdatingCurrent : timeZone
            if var calendar {
                calendar.timeZone = resolvedZone
                formatter.calendar = calendar
            }
            formatter.timeZone = resolvedZone
            return formatter.string(from: date)
        }
    }
}

/// Shared fast lowercase hex and SHA-256 helpers for `ChecklistStyle` and `ChecklistIntegrations`.
package enum HexCodec {
    private static let digits: [UInt8] = Array("0123456789abcdef".utf8)

    package static func lowerHex<S: Sequence>(_ bytes: S) -> String where S.Element == UInt8 {
        var output: [UInt8] = []
        output.reserveCapacity(bytes.underestimatedCount * 2)
        for byte in bytes {
            output.append(digits[Int(byte >> 4)])
            output.append(digits[Int(byte & 15)])
        }
        return String(decoding: output, as: UTF8.self)
    }

    package static func sha256(_ data: Data) -> String {
        lowerHex(SHA256.hash(data: data))
    }
}
