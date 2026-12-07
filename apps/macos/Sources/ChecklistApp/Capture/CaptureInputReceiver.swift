import Foundation
import Observation

@MainActor @Observable
final class CaptureInputReceiver {
    var inputs: [CaptureInput]
    private(set) var draining = false
    private var attempted = Set<UUID>()

    init(inputs: [CaptureInput]) { self.inputs = inputs }

    var hasUnattemptedInputs: Bool { inputs.contains { !attempted.contains($0.id) } }

    func drain(using editor: CaptureEditor, acknowledged: (UUID) -> Void) async {
        guard !draining, editor.canEdit, hasUnattemptedInputs else { return }
        draining = true
        defer { draining = false }
        while let input = inputs.first(where: { !attempted.contains($0.id) }), editor.canEdit {
            attempted.insert(input.id)
            await editor.addFiles(input.selections, inputID: input.id, activeInputs: Set(inputs.map(\.id)))
            if editor.draft.processedInputs?.contains(input.id) == true { acknowledged(input.id) }
        }
    }
}
