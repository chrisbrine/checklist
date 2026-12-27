import ChecklistSharedWeb
import ChecklistWatchCore
import Foundation
import Observation

/// Per-window Shared|Native switch state for Tickets and Epics.
/// Both switches default to Native (`shared == false`). With all switches on Native no web view or web process is created.
@MainActor @Observable
package final class TicketPagePreferences {
    package let tickets: PagePreference
    package let epics: PagePreference

    package init(window: UUID?, defaults: UserDefaults) {
        tickets = PagePreference(window: window, defaults: defaults, page: "tickets")
        epics = PagePreference(window: window, defaults: defaults, page: "epics")
    }

    package var anyShared: Bool { tickets.shared || epics.shared }

    package func preference(for tab: WatchTab) -> PagePreference {
        tab == .epics ? epics : tickets
    }

    package func pageTitle(for tab: WatchTab) -> String {
        tab == .epics ? "Epics" : "Tickets"
    }

    package func leave() {
        tickets.leave()
        epics.leave()
    }
}
