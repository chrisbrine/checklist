import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct MediaRoundFence {
    let header: WatchValue
    package init(header: WatchValue) { self.header = header }
    package func revision(idKey: String = "round_id") throws -> [String: WatchValue] {
        [idKey: .string(try header.requiredText("id")),
         "expected_revision": .integer(try header.requiredRevision())]
    }

    package func manifest(idKey: String = "round_id") throws -> [String: WatchValue] {
        var fields = try revision(idKey: idKey)
        fields["observed_context_token"] = .string(try header.requiredText("observed_context_token"))
        fields["manifest_id"] = .string(try header["manifest"].requiredText("id"))
        fields["manifest_digest"] = .string(try header["manifest"].requiredText("digest"))
        return fields
    }
}

struct MediaPublicationSheet: View {
    let api: MediaClient
    let round: String
    let changed: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var ready: MediaReadySet?
    @State private var issue: String?
    @State private var status = MediaCommandState()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Publish ready items").checklistFont(.title)
            if let ready {
                Text("\(ready.titles.count) items in the verified ready set")
                List(Array(ready.titles.enumerated()), id: \.offset) { _, title in Text(title) }
                    .frame(height: 225)
                OwnerStepButton("Publish this ready set", blocked: status.blocked, prominent: true) { send(ready) }
            } else if issue == nil {
                ProgressView("Checking ready items…")
            }
            if let issue { MediaError(message: issue) }
            MediaCommandFeedback(status: status, recover: recover)
            Button("Close", role: .cancel) { dismiss() }.disabled(status.running)
        }
        .padding(Spacing.page).frame(width: 555)
        .task { await load() }
        .interactiveDismissDisabled(status.running || status.hasPending)
    }

    private func send(_ ready: MediaReadySet) { Task { await publish(ready) } }

    private func recover(_ retry: Bool) {
        Task { if await status.recover(using: api, retry: retry) != nil { changed() } }
    }

    private func load() async {
        do { ready = try await MediaReadySet.read(api.client, project: api.project, round: round) }
        catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    private func publish(_ ready: MediaReadySet) async {
        let result = await status.send(using: api) { try await ready.action(api.client, project: api.project) }
        if result != nil { changed() }
    }
}

struct MediaRoundCommandView: View {
    let api: MediaClient
    let header: WatchValue
    let option: MediaRoundSheet
    let committed: () -> Void
    @State private var delivery: WatchValue?

    var body: some View {
        if option == .close, let id = header["id"].string {
            MediaRoundCloseView(api: api, round: id, committed: committed)
        } else if let delivery {
            MediaResultReceipt(data: delivery) { committed() }
        } else if let command = try? command() {
            MediaCommandDialog(api: api, command: command) { data in
                if option == .send { delivery = data }
                else { committed() }
            }
        } else {
            MediaFeedbackSheet(title: "Round action", message: "The exact round observation is unavailable.")
        }
    }

    private func command() throws -> MediaCommand {
        let fence = MediaRoundFence(header: header)
        let id = try header.requiredText("id")
        switch option {
        case .archive: return .init(title: "Archive round", method: "media_round_archive", subject: id, fields: try fence.revision())
        case .send: return .init(title: "Send round result", method: "media_round_send_result", subject: id, fields: try fence.revision())
        default: throw ClientError.invalidRequest
        }
    }
}

struct MediaResultReceipt: View {
    let data: WatchValue
    var title = "Round result recorded"
    let dismiss: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(title).checklistFont(.title)
            if !data["sends"].array.isEmpty { destinations }
            DisclosureGroup("Receipt details") {
                ScrollView { Text(mediaJSON(data)).checklistFont(.codeCallout).textSelection(.enabled) }
                    .frame(maxHeight: 300)
            }
            Button("Done", action: dismiss)
        }.padding(Spacing.page).frame(width: 540)
    }

    private var destinations: some View {
        ForEach(Array(data["sends"].array.enumerated()), id: \.offset) { _, send in
            let destination = send.text("task_key", "task_id") ?? "Linked ticket"
            let outcome = mediaTitle(send.text("delivery_state") ?? "Receipt recorded")
            LabeledContent(destination, value: outcome)
        }
    }
}

struct MediaFeedbackSheet: View {
    let title: String
    let message: String
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(title).checklistFont(.title)
            MediaError(message: message)
            Button("Close", role: .cancel) { dismiss() }
        }.padding(Spacing.page).frame(width: 385)
    }
}
