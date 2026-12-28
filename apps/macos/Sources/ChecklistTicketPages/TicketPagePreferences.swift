import ChecklistSharedWeb
import ChecklistWatchCore
import Foundation

/// Per-window scroll positions for the two tabs.
@MainActor
package final class TicketPagePreferences {
    package let tickets: PagePreference
    package let epics: PagePreference

    package init(window: UUID?, defaults: UserDefaults) {
        tickets = PagePreference(window: window, defaults: defaults, page: "tickets")
        epics = PagePreference(window: window, defaults: defaults, page: "epics")
    }

    package func preference(for tab: WatchTab) -> PagePreference {
        tab == .epics ? epics : tickets
    }

    package func leave() {
        tickets.leave()
        epics.leave()
    }
}
