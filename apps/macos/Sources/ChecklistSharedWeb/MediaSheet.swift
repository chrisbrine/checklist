import ChecklistMedia
import ChecklistEvidence
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

enum MediaSheet: Identifiable, Equatable, Sendable {
    case reviewTypes, newRound
    case round(MediaRoundSheet, String, String?)
    case inspect([DesktopOriginal])

    var id: String {
        switch self {
        case .newRound: "new_round"
        case .reviewTypes: "review_types"
        case .round(let option, _, _): option.rawValue
        case .inspect: "closer_look"
        }
    }

    static var names: [String] {
        [MediaSheet.newRound.id, MediaSheet.reviewTypes.id] +
            MediaRoundSheet.allCases.filter { $0 != .group }.map(\.rawValue)
    }
}

extension DisplayedMedia {
    func selection(_ fields: [String: String], optionalItem: Bool = false) throws -> (String, String?) {
        guard let round = fields["round"], header["id"].string.opaqueID == round.opaqueID,
              let id = fields["item"] else { throw WatchIssue.denied }
        if id.isEmpty { return (round, nil) }
        guard NativeProjection.identifierValid(id) else { throw WatchIssue.denied }
        // A live change can remove the current card from a filtered list.
        // Never offer that card as a link target or block a round action on it.
        guard item(id.opaqueID)?.round == round.opaqueID else {
            if optionalItem { return (round, nil) }
            throw WatchIssue.denied
        }
        return (round, id)
    }

    func sheet(_ fields: [String: String]) throws -> MediaSheet {
        guard let name = fields["sheet"] else { throw WatchIssue.denied }
        if name == "new_round" || name == "review_types" {
            if fields["round"] != "" || fields["item"] != "" { _ = try selection(fields, optionalItem: true) }
            return name == "new_round" ? .newRound : .reviewTypes
        }
        let (round, item) = try selection(fields, optionalItem: true)
        guard let action = MediaRoundSheet(rawValue: name), action.permits(header["state"].string ?? ""),
              header["type_retired"].bool == false, action != .linkItem || item != nil else { throw WatchIssue.denied }
        return .round(action, round, item)
    }

    func inspect(_ fields: [String: String], project: String) throws -> MediaSheet {
        guard let round = fields["round"], let id = fields["item"], let target = fields["target"],
              let ref = fields["reference"], let row = find(round: round.opaqueID, id: id.opaqueID, target: target.opaqueID)
        else { throw WatchIssue.denied }
        let matches = row.files.filter { ref.isEmpty || $0["reference_id"].string.opaqueID == ref.opaqueID }
        var targets = try matches.map { try DesktopOriginal(project: project, row: row, file: $0) }
        if ref.isEmpty {
            targets += try row.texts.map { try DesktopOriginal(project: project, text: $0) }
        }
        guard !targets.isEmpty else { throw WatchIssue.denied }
        return .inspect(targets)
    }
}

/// Inspection is native and comparison-only. The page supplies no paths,
/// transfer credentials, size, digest, filename or inspection credit.
struct DesktopOriginal: OwnerInspectionTarget {
    let project: OpaqueID
    let key: AssetKey?
    let name: String
    let size: Int64
    let inlineText: String?
    var comparisonOnly: Bool { true }
    var sha256: String? { key?.digest }
    var objectVersion: Int64? { key?.version }

    init(project: String, text: WatchValue) throws {
        guard let value = text["text"].string, let truncated = text["truncated"].bool else { throw WatchIssue.denied }
        self.project = project.opaqueID
        name = try text.requiredText("label") + (truncated ? " (excerpt)" : "")
        inlineText = value
        key = nil
        size = Int64(value.utf8.count)
    }

    init(project: String, row: DisplayedMedia.Item, file: WatchValue) throws {
        guard let size = Int64(file["size"].string ?? ""), (0...Int64(VerifiedAsset.byteLimit)).contains(size)
        else { throw WatchIssue.denied }
        self.project = project.opaqueID
        self.size = size
        inlineText = nil
        key = try AssetKey(row: row, file: file, project: project.opaqueID)
        name = try file.requiredText("filename")
    }

    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile {
        guard let key else { throw WatchIssue.denied }
        let assets = NativeAssets(client: client, project: project.rawValue, view: UUID().uuidString)
        return try await assets.inspection(key, size: size)
    }
}

struct DesktopInspection: View {
    let targets: [DesktopOriginal]
    let client: ChecklistClient
    let done: () -> Void
    @State private var inspected = Set<DesktopOriginal>()

    var body: some View {
        VStack {
            Text("Closer look").checklistFont(.title)
            ScrollView {
                OwnerInspectionView(targets: targets, client: client, inspected: $inspected, optionalReader: true)
            }.frame(height: 420)
            Button("Done", action: done).keyboardShortcut(.cancelAction)
        }.padding().frame(width: 680)
    }
}

struct DesktopRoundForm: View {
    let workspace: MediaWorkspace
    let option: MediaRoundSheet
    let round: String
    let item: String?
    var result: WatchValue? = nil
    let done: () -> Void
    @State private var form: AnyView?
    @State private var issue: String?
    @State private var linkItem = false
    @State private var linkPending = false
    private var selected: MediaRoundSheet { linkItem ? .linkItem : option }

    var body: some View {
        VStack {
            if option == .close {
                if let count = result?["unsent"].string, count != "0" {
                    Text("\(count) decisions are unsent. Send the result before closing to reach the linked tickets.").padding()
                } else if result == nil {
                    Text("A closed round cannot send its result. Check for unsent decisions before closing.").padding()
                }
            }
            if option == .link, item != nil {
                Picker("Link ticket to", selection: $linkItem) {
                    Text("Round").tag(false)
                    Text("Selected item").tag(true)
                }.pickerStyle(.segmented).padding().disabled(linkPending)
            }
            if let form { form.id(selected) }
            else if let issue {
                Text(issue).padding()
                Button("Done", action: done).keyboardShortcut(.cancelAction)
            } else { ProgressView("Opening round…").padding() }
        }
        .onPreferenceChange(MediaLinkPending.self) { linkPending = $0 }
        .task(id: selected) { await load(selected) }
    }

    private func load(_ action: MediaRoundSheet) async {
        form = nil
        issue = nil
        do {
            let view = try await workspace.form(action, round: round, item: item, done: done)
            try Task.checkCancellation()
            form = AnyView(view)
        } catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }
}
