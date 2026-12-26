import ChecklistOwner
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
            ForEach(Array(response["files"].array.enumerated()), id: \.offset) { _, file in
                fileDetails(file, in: response)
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
    private func form(for response: WatchValue) -> WatchValue? {
        guard let revision = response["form_revision"].integer else { return nil }
        let identity = response["form_identity"].string.opaqueID
        if revision == request.record["form_revision"].integer {
            guard identity == nil || identity == request.record["form_identity"].string.opaqueID else { return nil }
            return request.record["spec"] == .null ? request.record : request.record["spec"]
        }
        let historical = request.record["form_history"].array.filter {
            $0["form_revision"].integer == revision &&
                (identity == nil || $0["form_identity"].string.opaqueID == identity)
        }
        return historical.count == 1 ? historical[0] : nil
    }
    func question(for answer: WatchValue, in response: WatchValue) -> RequestQuestion? {
        guard let id = answer["question_id"].string.opaqueID else { return nil }
        let questions = form(for: response)?["questions"].array.filter { $0["id"].string.opaqueID == id } ?? []
        return questions.count == 1 ? try? RequestQuestion(questions[0]) : nil
    }
    func deliverySource(for response: WatchValue) -> OwnerResponseDelivery.Source? {
        let record = request.record
        guard let id = response["id"].string.opaqueID, let project = request.entry.id.project,
              let task = record["task_id"].string, response["origin"].string == "human_ui",
              let message = response["continuation_message_id"].string, !message.isEmpty,
              record["responses"].array.filter({ $0["id"].string.opaqueID == id }) == [response] else { return nil }
        return .init(ticket: WatchID(project, task), message: message.opaqueID)
    }

    @ViewBuilder private func fileDetails(_ file: WatchValue, in response: WatchValue) -> some View {
        let count = file["object_refs"].array.count + file["reference_refs"].array.count
        if let id = file["file_request_id"].string, count > 0 {
            let questions = form(for: response)?["file_requests"].array.filter { $0["id"].string.opaqueID == id.opaqueID } ?? []
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text(questions.count == 1 ? questions[0]["prompt"].string ?? id : id).checklistFont(.bodyStrong)
                Text("\(count) attached files").foregroundStyle(.secondary)
                if let explanation = file["explanation"].string, !explanation.isEmpty {
                    Text(explanation).textSelection(.enabled)
                }
            }
        }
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
