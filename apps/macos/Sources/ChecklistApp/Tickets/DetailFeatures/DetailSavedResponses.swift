import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct DetailSavedResponses: View {
    let request: WatchValue
    let ticket: WatchID
    let selected: OpaqueID?
    let client: ChecklistClient

    var body: some View {
        section(selected == nil ? "Saved responses" : "Saved response") {
            if responses.isEmpty { Text("The referenced response is unavailable.").foregroundStyle(.secondary) }
            ForEach(Array(responses.enumerated()), id: \.offset) { _, response in responseCard(response) }
        }
    }

    private var responses: [WatchValue] {
        scopedSavedResponses(request, selected: selected)
    }

    private func responseCard(_ response: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let explanation = response.text("explanation", "text", "body") { DetailText(plain: explanation) }
            ForEach(Array(response["answers"].array.enumerated()), id: \.offset) { _, answer in
                answerRow(answer, form: response["form_revision"].integer)
            }
            facts(response, fields: ["action", "origin", "created_at", "form_revision"])
            if let message = response["continuation_message_id"].string, !message.isEmpty {
                DetailDeliveryView(subject: .ticket(ticket), message: message.opaqueID, client: client, connected: true)
            }
        }
        .checklistCard(padding: Spacing.control)
    }

    private func answerRow(_ answer: WatchValue, form: Int64?) -> some View {
        let questionID = answer["question_id"].string
        let current = form != nil && form == request["form_revision"].integer
        let questions = current ? request["questions"].array : historicalQuestions(form)
        let question = questions.first { $0["id"].string.opaqueID == questionID.opaqueID }
        let ids = answer["option_ids"].array.compactMap(\.string)
        let options = question?["options"].array ?? []
        let choices = ids.map { id in options.first { $0["id"].string.opaqueID == id.opaqueID }?.text("label", "title") ?? id }
        let values = [answer.text("text"), answer.text("custom_text"), answer.text("result")].compactMap { $0 } + choices
        return VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(question?.text("prompt", "title") ?? questionID ?? "Answer").checklistFont(.captionStrong)
            Text(values.joined(separator: " · ")).textSelection(.enabled)
        }
    }

    private func historicalQuestions(_ revision: Int64?) -> [WatchValue] {
        guard let revision else { return [] }
        let matches = request["form_history"].array.filter { $0["form_revision"].integer == revision }
        return matches.count == 1 ? matches[0]["questions"].array : []
    }
}

func scopedSavedResponses(_ request: WatchValue, selected: OpaqueID?) -> [WatchValue] {
    let rows = request["responses"].array
    guard let selected else { return rows }
    let matches = rows.filter { $0["id"].string.opaqueID == selected }
    guard matches.count == 1, matches[0]["origin"].string == "human_ui" else { return [] }
    return matches
}
