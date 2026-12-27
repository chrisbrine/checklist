import ChecklistTicketPanels
import ChecklistTransport

/// Stub provider handed over from T0 to T6 (`ChecklistGroupPanels`).
/// Returns no form until T6 implements Epic, Triage, and bulk sheets.
@MainActor
package final class GroupFormProvider: TicketFormProvider {
    package let client: ChecklistClient
    package init(client: ChecklistClient) { self.client = client }
}
