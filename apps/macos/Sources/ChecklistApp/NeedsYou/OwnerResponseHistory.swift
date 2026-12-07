import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct OwnerResponseHistory: View {
    let request: OwnerRequest
    var client: ChecklistClient? = nil
    var body: some View {
        let responses = request.record["responses"].array.filter { $0["id"].string != nil }
        if !responses.isEmpty {
            OwnerDetailSection(title: "Saved responses") {
                ForEach(Array(responses.enumerated()), id: \.offset) { _, response in
                    responseCard(response)
                }
            }
        }
    }
    private func responseCard(_ response: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Label(responseTitle(response), systemImage: "checkmark.bubble").checklistFont(.bodyStrong)
            if let explanation = response["explanation"].string, !explanation.isEmpty {
                Text(explanation).lineSpacing(Spacing.tight).textSelection(.enabled)
            }
            ForEach(Array(response["answers"].array.enumerated()), id: \.offset) { _, answer in
                answerDetails(answer, in: response)
            }
            DisclosureGroup("Response details") {
                facts(response, fields: ["id", "action", "created_at", "form_revision"])
                if let client, let source = deliverySource(for: response) {
                    OwnerResponseDelivery(client: client, source: source).id(source)
                } else {
                    Text("Delivery details unavailable for this response.").foregroundStyle(.secondary)
                }
            }
            .checklistFont(.caption)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
    }
    func question(for answer: WatchValue, in response: WatchValue) -> RequestQuestion? {
        guard let revision = response["form_revision"].integer,
              let questionID = answer["question_id"].string.opaqueID else { return nil }
        let identity = response["form_identity"].string.opaqueID
        if revision == request.record["form_revision"].integer {
            guard identity == nil || identity == request.record["form_identity"].string.opaqueID else { return nil }
            return request.questions.first { $0.id.opaqueID == questionID }
        }
        let historical = request.record["form_history"].array.filter {
            $0["form_revision"].integer == revision &&
                (identity == nil || $0["form_identity"].string.opaqueID == identity)
        }
        guard historical.count == 1 else { return nil }
        let questions = historical[0]["questions"].array.filter { $0["id"].string.opaqueID == questionID }
        guard questions.count == 1 else { return nil }
        return try? RequestQuestion(questions[0])
    }
    func deliverySource(for response: WatchValue) -> OwnerResponseDelivery.Source? {
        let record = request.record
        guard let id = response["id"].string, let project = request.entry.id.project,
              let task = record["task_id"].string, response["origin"].string == "human_ui" else { return nil }
        let latest = record["responses"].array.last?["id"].string.opaqueID == id.opaqueID
        guard let message = response["continuation_message_id"].string ??
            (latest ? record["continuation_message_id"].string : nil) else { return nil }
        return .init(ticket: WatchID(project, task), message: message.opaqueID)
    }
    private func answerDetails(_ answer: WatchValue, in response: WatchValue) -> some View {
        let question = question(for: answer, in: response)
        let prompt = question?.prompt ?? answer["question_id"].string ?? "Answer"
        let result = answer["result"].string
        let resultTitle = question?.options.first { $0.id.opaqueID == result.opaqueID }?.title ?? result.map(label)
        let choiceTitles = answer["option_ids"].array.compactMap(\.string).map { id in
            question?.options.first { $0.id.opaqueID == id.opaqueID }?.title ?? id
        }
        let values = [answer["text"].string, resultTitle, answer["custom_text"].string].compactMap { $0 } + choiceTitles
        return VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(prompt).checklistFont(.bodyStrong).fixedSize(horizontal: false, vertical: true)
            Text(values.joined(separator: ", ")).textSelection(.enabled)
        }
    }
    private func responseTitle(_ response: WatchValue) -> String {
        if response["complete"].bool == true { return "Answer saved" }
        if response["complete"].bool == false { return "Incomplete response saved" }
        return "Response saved"
    }
}
