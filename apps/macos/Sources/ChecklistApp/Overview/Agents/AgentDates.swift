import Foundation
import SwiftUI

@MainActor
package struct AgentDates {
    package struct Display: Equatable {
        package let short: String
        package let full: String
    }

    static let local = Self(calendar: .autoupdatingCurrent)

    let calendar: Calendar
    private let time: DateFormatter
    private let day: DateFormatter
    private let full: DateFormatter

    package init(calendar: Calendar) {
        self.calendar = calendar
        time = Self.formatter("h:mm a", calendar: calendar)
        day = Self.formatter("MMM d, h:mm a", calendar: calendar)
        full = Self.formatter("EEEE, MMMM d, yyyy 'at' h:mm:ss a z", calendar: calendar)
    }

    package func format(_ raw: String?, now: Date = .now) -> Display? {
        guard let date = AgentWireTime.date(raw) else { return nil }
        let short: String
        if calendar.isDate(date, inSameDayAs: now) {
            short = "Today " + time.string(from: date)
        } else if let yesterday = calendar.date(byAdding: .day, value: -1, to: now),
                  calendar.isDate(date, inSameDayAs: yesterday) {
            short = "Yesterday " + time.string(from: date)
        } else {
            short = day.string(from: date)
        }
        return Display(short: short, full: full.string(from: date))
    }

    private static func formatter(_ pattern: String, calendar: Calendar) -> DateFormatter {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.calendar = calendar
        formatter.timeZone = calendar.timeZone
        formatter.dateFormat = pattern
        return formatter
    }
}

package struct AgentTimestamp: View {
    let value: String?
    var prefix: String? = nil

    package init(value: String?, prefix: String? = nil) {
        self.value = value
        self.prefix = prefix
    }

    package var body: some View {
        if let date = AgentDates.local.format(value) {
            Text([prefix, date.short].compactMap { $0 }.joined(separator: " "))
                .help(date.full).accessibilityValue(date.full)
        }
    }
}
