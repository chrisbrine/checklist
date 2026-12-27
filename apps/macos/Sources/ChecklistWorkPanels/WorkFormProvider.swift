import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import SwiftUI

/// Callbacks supplied to Review sheet hosts without exceeding Swift's 5-argument initializer ceiling.
@MainActor
package struct ReviewSheetCallbacks {
    package let onChanged: () -> Void
    package let onOpenRequirements: ((WatchID) -> Void)?
    package let close: () -> Void

    package init(
        onChanged: @escaping () -> Void = {},
        onOpenRequirements: ((WatchID) -> Void)? = nil,
        close: @escaping () -> Void
    ) {
        self.onChanged = onChanged
        self.onOpenRequirements = onOpenRequirements
        self.close = close
    }
}

/// Native panel provider for CL-864 T7 (`ChecklistWorkPanels`).
/// Handles owner work, review preparation/waiver/release, and provider continuation/access sheets.
/// Never imports WebKit or shared web modules; never exposes independent verdict submission or per-ticket requirement edits.
@MainActor
package final class WorkFormProvider: TicketFormProvider {
    private let client: ChecklistClient
    private let onChanged: () -> Void
    private let onOpenRequirements: ((WatchID) -> Void)?

    package init(
        client: ChecklistClient,
        onChanged: @escaping () -> Void = {},
        onOpenRequirements: ((WatchID) -> Void)? = nil
    ) {
        self.client = client
        self.onChanged = onChanged
        self.onOpenRequirements = onOpenRequirements
    }

    package var forms: Set<TicketFormKind> { [.workForm, .reviewForm, .handoffForm] }

    package func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? {
        switch intent {
        case .workForm(let request):
            return AnyView(WorkSheetHost(client: client, intent: request, entry: entry, onChanged: onChanged, close: close))
        case .reviewForm(let request):
            let callbacks = ReviewSheetCallbacks(onChanged: onChanged, onOpenRequirements: onOpenRequirements, close: close)
            return AnyView(ReviewSheetHost(client: client, intent: request, entry: entry, callbacks: callbacks))
        case .handoffForm(let request):
            return AnyView(HandoffSheetHost(client: client, intent: request, entry: entry, close: close))
        default:
            return nil
        }
    }
}
