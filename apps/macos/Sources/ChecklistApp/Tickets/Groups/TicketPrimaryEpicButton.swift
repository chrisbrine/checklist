import ChecklistOwner
import ChecklistTransport
import SwiftUI

package struct TicketPrimaryEpicButton: View {
    let id: WatchID
    let record: WatchValue
    let client: ChecklistClient
    let refresh: () -> Void

    @State private var isPresented = false

    package init(id: WatchID, record: WatchValue, client: ChecklistClient, refresh: @escaping () -> Void) {
        self.id = id
        self.record = record
        self.client = client
        self.refresh = refresh
    }

    package var body: some View {
        if let ticket = try? GroupTicket(id: id, value: record) {
            Button(ticket.epic == nil ? "Choose primary Epic…" : "Change primary Epic…") { isPresented = true }
                .sheet(isPresented: $isPresented) {
                    TicketPrimaryEpicSheet(ticket: ticket, gateway: .init(client: client, project: id.project),
                                           refresh: refresh)
                }
        }
    }
}
