import ChecklistTicketPanels
import ChecklistTransport

/// Stub provider handed over from T0 to T5 (`ChecklistEditPanels`).
/// Returns no form until T5 implements quick panels, edit, links, archive, and New Ticket sheets.
@MainActor
package final class EditFormProvider: TicketFormProvider {
    package let client: ChecklistClient
    package init(client: ChecklistClient) { self.client = client }
}
