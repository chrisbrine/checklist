import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaItemActions: View {
    let api: MediaClient
    let header: WatchValue
    let item: WatchValue
    let changed: () -> Void

    @State private var command: MediaCommand?
    @State private var issue: String?

    var body: some View {
        if header["state"].string == "open", item["published"].bool == true {
            suggestions
            if item["decision"]["origin"].string.map({ ["human_ui", "owner_verified"].contains($0) }) == true,
               item["decision"]["disposition"].string != "withdrawn" {
                Button("Withdraw owner decision…") { prepare("media_decision_withdraw", title: "Withdraw owner decision") }
            }
            if let issue { MediaError(message: issue) }
            MediaRoundContext(api: api, header: header, changed: changed)
        }
        Color.clear.frame(height: 0)
            .sheet(isPresented: Binding(get: { command != nil }, set: { if !$0 { command = nil } })) {
                if let command {
                    MediaCommandDialog(api: api, command: command) { _ in self.command = nil; changed() }
                }
            }
    }

    @ViewBuilder private var suggestions: some View {
        let suggestions = item["agent_suggestions"].array
        if !suggestions.isEmpty {
            DisclosureGroup("Agent suggestions") {
                ForEach(Array(suggestions.enumerated()), id: \.offset) { _, suggestion in
                    suggestionRow(suggestion)
                }
            }
        }
    }

    @ViewBuilder private func suggestionRow(_ suggestion: WatchValue) -> some View {
        if let id = suggestion["id"].string { suggestionDetails(suggestion, id: id) }
    }

    private func suggestionDetails(_ suggestion: WatchValue, id: String) -> some View {
        VStack(alignment: .leading) {
            Text(mediaTitle(suggestion.text("disposition") ?? "Suggestion")).checklistFont(.bodyStrong)
            if let text = suggestion.text("note") { Text(text).textSelection(.enabled) }
            HStack {
                Button("Adopt…") { prepare("media_adopt_suggestion", title: "Adopt suggestion", suggestion: id) }
                Button("Dismiss…") { prepare("media_suggestion_dismiss", title: "Dismiss suggestion", suggestion: id) }
            }
        }.checklistCard(padding: Spacing.small)
    }

    private func prepare(_ method: String, title: String, suggestion: String? = nil) {
        do {
            let round = try header.requiredText("id")
            var fields = try method == "media_suggestion_dismiss"
                ? ["round_id": WatchValue.string(round)] : MediaRoundFence(header: header).manifest()
            if method != "media_suggestion_dismiss" { fields["items"] = .array([try selection()]) }
            fields["suggestion_id"] = suggestion.map(WatchValue.string)
            command = .init(title: title, method: method, subject: try item.requiredText("id"), fields: fields)
        } catch { issue = ownerIssue(error) }
    }

    private func selection() throws -> WatchValue {
        let target = item["target"]
        return .object([
            "item_id": .string(try item.requiredText("id")), "expected_revision": .integer(try item.requiredRevision()),
            "target_id": .string(try target.requiredText("id")),
            "review_basis_signature": .string(try target.requiredText("review_basis_signature"))
        ])
    }
}
