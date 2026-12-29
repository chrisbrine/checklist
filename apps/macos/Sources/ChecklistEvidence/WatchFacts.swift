import ChecklistTransport
import SwiftUI

public func label(_ key: String) -> String { key.replacingOccurrences(of: "_", with: " ").capitalized }

@ViewBuilder
public func facts(_ value: WatchValue, fields: [String]) -> some View {
    if let text = value.display { Text(text).textSelection(.enabled) }
    else {
        VStack(alignment: .leading, spacing: 3) {
            ForEach(fields, id: \.self) { key in
                fact(key, text: value[key].display)
            }
        }
    }
}

@ViewBuilder
private func fact(_ key: String, text: String?) -> some View {
    if let text {
        ViewThatFits(in: .horizontal) {
            LabeledContent(label(key), value: text).fixedSize(horizontal: true, vertical: false)
            VStack(alignment: .leading) {
                Text(label(key)).foregroundStyle(.secondary)
                Text(text)
            }
        }
        .textSelection(.enabled)
    }
}
