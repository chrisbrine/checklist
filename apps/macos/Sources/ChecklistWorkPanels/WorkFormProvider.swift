import ChecklistTicketPanels
import ChecklistTransport

/// Stub provider handed over from T0 to T7 (`ChecklistWorkPanels`).
/// Returns no form until T7 implements work, review, finding, and handoff sheets.
@MainActor
package final class WorkFormProvider: TicketFormProvider {
    package let client: ChecklistClient
    package init(client: ChecklistClient) { self.client = client }
}
