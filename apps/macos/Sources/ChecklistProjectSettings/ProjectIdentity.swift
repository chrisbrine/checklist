import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct ProjectIdentity: Equatable {
    package static let symbols = ["folder", "checklist", "gamecontroller", "app", "leaf", "tram", "sparkles", "hammer",
                          "moon.stars", "film"]
    package static let accents = ["system", "teal", "blue", "purple", "orange", "green", "pink"]

    package var name: String
    package var prefix: String
    package var symbol: String
    package var accent: String

    package init(_ project: WatchValue = .null) {
        name = project["name"].string ?? ""
        prefix = project["key_prefix"].string ?? ""
        symbol = project["icon"].string ?? "folder"
        accent = project["accent"].string ?? "teal"
    }

    package var valid: Bool {
        !cleanName.isEmpty && cleanName.utf8.count <= 200 && (1...12).contains(cleanPrefix.utf8.count) &&
            cleanPrefix.utf8.first.map { (65...90).contains($0) } == true &&
            cleanPrefix.utf8.allSatisfy { (65...90).contains($0) || (48...57).contains($0) }
    }

    private var cleanName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var cleanPrefix: String { prefix.trimmingCharacters(in: .whitespacesAndNewlines).uppercased() }

    package func edits(from observed: Self) -> [String: WatchValue] {
        let previous = observed.fields
        return fields.filter { previous[$0.key] != $0.value }
    }

    var fields: [String: WatchValue] {
        ["name": .string(cleanName), "key_prefix": .string(cleanPrefix), "icon": .string(symbol),
         "accent": .string(accent)]
    }
}

struct ProjectIdentityFields: View {
    @Binding var identity: ProjectIdentity

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            LabeledContent("Project name") {
                TextField("Project name", text: $identity.name).labelsHidden()
            }
            LabeledContent("Future ticket key prefix") {
                TextField("Future ticket key prefix", text: $identity.prefix).labelsHidden()
            }
            HStack(spacing: Spacing.group) {
                symbolPicker
                accentPicker
            }
        }
        .textFieldStyle(.roundedBorder)
    }

    private var symbolPicker: some View {
        Picker("Symbol", selection: $identity.symbol) {
            ForEach(symbols, id: \.self) { Label($0, systemImage: $0).tag($0) }
        }
    }

    private var accentPicker: some View {
        Picker("Accent", selection: $identity.accent) {
            ForEach(accents, id: \.self) { color in
                Label(color.capitalized, systemImage: "circle.fill").foregroundStyle(Color.named(color)).tag(color)
            }
        }
    }

    private var symbols: [String] { options(ProjectIdentity.symbols, including: identity.symbol) }
    private var accents: [String] { options(ProjectIdentity.accents, including: identity.accent) }

    private func options(_ known: [String], including selected: String) -> [String] {
        known.contains(selected) ? known : [selected] + known
    }
}
