import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct WorkRecordFacts: View {
    let value: WatchValue
    let keys: [String]

    var body: some View {
        ForEach(keys, id: \.self) { key in
            if let fact = value[key].display {
                LabeledContent(key.workLabel, value: fact).checklistFont(.caption).textSelection(.enabled)
            }
        }
    }
}
