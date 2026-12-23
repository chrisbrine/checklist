import ChecklistTransport
import SwiftUI

package struct MediaDecisionDraftInput {
    package let client: ChecklistClient
    package let item: WatchID
    package let fence: WatchValue?
    package let note, winner: Binding<String>
    package let committed: Bool
    /// A new value reads the saved decision again, because another view of the same item may have changed it.
    package let visit: UUID?
}
package typealias MediaDecisionDraftRead = @MainActor @Sendable (ChecklistClient, WatchID) async throws -> [OpaqueID: WatchValue]

package final class MediaDecisionDraftHooks: Equatable, Sendable {
    package typealias Editor = @MainActor @Sendable (MediaDecisionDraftInput) -> AnyView
    package let editor: Editor
    package let read: MediaDecisionDraftRead
    package init(editor: @escaping Editor, read: @escaping MediaDecisionDraftRead) {
        self.editor = editor
        self.read = read
    }
    package static func == (lhs: MediaDecisionDraftHooks, rhs: MediaDecisionDraftHooks) -> Bool { lhs === rhs }
}
package extension EnvironmentValues {
    @Entry var mediaDecisionDrafts: MediaDecisionDraftHooks? = nil
}
