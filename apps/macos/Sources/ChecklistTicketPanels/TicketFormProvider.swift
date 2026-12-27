import ChecklistTicketIntents
import SwiftUI

/// Implemented by each of the four native panel modules (`ChecklistNotePanels`, `ChecklistEditPanels`,
/// `ChecklistGroupPanels`, `ChecklistWorkPanels`). Never imports WebKit or shared web modules.
@MainActor
package protocol TicketFormProvider {
    var forms: Set<TicketFormKind> { get }
    func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView?
}

extension TicketFormProvider {
    package var forms: Set<TicketFormKind> { [] }
    package func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? { nil }
}

/// Interface of the bottom native strip shown below the shared ticket page.
@MainActor
package protocol TicketStripPort: AnyObject {
    var selection: TicketSelectionIntent? { get }
    func select(_ selection: TicketSelectionIntent)
    func deselect()
    func focusNote(project: TicketID, target: TicketSelectionTarget)
    var stripView: AnyView? { get }
}
