import ChecklistStyle
import Foundation
import SwiftUI

@MainActor
package struct AgentDates {
    package struct Display: Equatable {
        package let short: String
        package let full: String
    }

    static let local = Self(calendar: .autoupdatingCurrent, autoupdatingTimeZone: true)

    let calendar: Calendar
    private let autoupdatingTimeZone: Bool

    package init(calendar: Calendar, autoupdatingTimeZone: Bool = false) {
        self.calendar = calendar
        self.autoupdatingTimeZone = autoupdatingTimeZone
    }

    private var activeTimeZone: TimeZone {
        autoupdatingTimeZone ? .autoupdatingCurrent : calendar.timeZone
    }

    package func format(_ raw: String?, now: Date = .now) -> Display? {
        guard let date = AgentWireTime.date(raw) else { return nil }
        let zone = activeTimeZone
        let short: String
        if calendar.isDate(date, inSameDayAs: now) {
            short = "Today " + CachedDateFormat.format(date, pattern: "h:mm a", timeZone: zone, calendar: calendar)
        } else if let yesterday = calendar.date(byAdding: .day, value: -1, to: now),
                  calendar.isDate(date, inSameDayAs: yesterday) {
            short = "Yesterday " + CachedDateFormat.format(date, pattern: "h:mm a", timeZone: zone, calendar: calendar)
        } else {
            short = CachedDateFormat.format(date, pattern: "MMM d, h:mm a", timeZone: zone, calendar: calendar)
        }
        let full = CachedDateFormat.format(date, pattern: "EEEE, MMMM d, yyyy 'at' h:mm:ss a z", timeZone: zone, calendar: calendar)
        return Display(short: short, full: full)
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
