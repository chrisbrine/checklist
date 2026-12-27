import Foundation

/// Receives validated page intents without returning any client, command, or view.
@MainActor
package protocol TicketIntentSink: AnyObject {
    /// True while a native panel, sheet, or row menu is open (further requests are refused).
    var isPresentingControl: Bool { get }

    /// Hands one validated intent to the native router. Returns false when refused.
    func receive(_ intent: TicketIntent) -> Bool
}

/// Filters, open records, and saved views of one window.
@MainActor
package protocol TicketWindow: AnyObject {
    var query: TicketQuery { get }
    var opened: [OpenedRecord] { get }

    func remember(_ query: TicketQuery, opened: [OpenedRecord])
    func savedViews(for project: TicketID?) -> [SavedViewSummary]
}
