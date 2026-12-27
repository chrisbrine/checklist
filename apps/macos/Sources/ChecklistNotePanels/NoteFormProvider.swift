import ChecklistTicketPanels
import ChecklistTransport

/// Stub provider handed over from T0 to T4 (`ChecklistNotePanels`).
/// Returns no form until T4 implements the strip, note composer, file sheets, hand-out panel, and lookups.
@MainActor
package final class NoteFormProvider: TicketFormProvider {
    package let client: ChecklistClient
    package init(client: ChecklistClient) { self.client = client }
}
