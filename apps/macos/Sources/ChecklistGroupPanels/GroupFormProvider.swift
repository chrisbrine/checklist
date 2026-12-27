import ChecklistGroups
import ChecklistListOptions
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import SwiftUI

/// Shared error-and-retry notice used by group and bulk sheet hosts while hydrating read-only records.
struct PanelRetryNotice: View {
    let message: String
    let retry: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(message).foregroundStyle(Color.checklistSecondaryText)
            Button("Retry", action: retry)
        }
    }
}

/// Native form provider for `ChecklistGroupPanels` (CL-864 T6: rows 64-66, 104-116).
/// Routes validated `group_form` and `bulk_form` intents to the existing native group and bulk sheets
/// behind `TicketPanelFrame` / `CommitButton` guards. Never imports WebKit or shared web modules.
@MainActor
package final class GroupFormProvider: TicketFormProvider {
    private let client: ChecklistClient
    private let onCompleted: @MainActor () -> Void

    package init(client: ChecklistClient, onCompleted: @escaping @MainActor () -> Void = {}) {
        self.client = client
        self.onCompleted = onCompleted
    }

    package var forms: Set<TicketFormKind> { [.groupForm, .bulkForm] }

    package func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? {
        switch intent {
        case .groupForm(let request):
            return groupFormView(request, entry: entry, close: close)
        case .bulkForm(let request):
            return bulkFormView(request, entry: entry, close: close)
        default:
            return nil
        }
    }

    private func groupFormView(
        _ request: GroupFormIntent,
        entry: FormEntry,
        close: @escaping () -> Void
    ) -> AnyView? {
        guard let route = GroupFormRoute.resolve(request) else { return nil }
        return AnyView(GroupSheetHostView(
            client: client,
            route: route,
            entry: entry,
            onCompleted: onCompleted,
            close: close
        ))
    }

    private func bulkFormView(
        _ request: BulkFormIntent,
        entry: FormEntry,
        close: @escaping () -> Void
    ) -> AnyView? {
        guard let route = BulkFormRoute.resolve(request) else { return nil }
        return AnyView(BulkSheetHostView(
            client: client,
            route: route,
            entry: entry,
            onCompleted: onCompleted,
            close: close
        ))
    }
}
