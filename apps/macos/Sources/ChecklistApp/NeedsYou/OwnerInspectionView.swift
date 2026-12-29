import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

package protocol OwnerInspectionTarget: Hashable, Sendable {
    var name: String { get }
    var objectVersion: Int64? { get }
    var sha256: String? { get }
    var inlineText: String? { get }
    var comparisonOnly: Bool { get }
    /// Zero when nobody knows it before the file is there.
    var size: Int64 { get }
    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile
}

extension OwnerInspectionTarget {
    package var inlineText: String? { nil }
    package var comparisonOnly: Bool { false }
    package var size: Int64 { 0 }
}

extension EvidenceTarget: OwnerInspectionTarget {
    package var comparisonOnly: Bool { retained != nil }
    package var size: Int64 { retained?.bytes ?? 0 }
    package func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile {
        try await EvidenceReader(client: client).read(self, as: .original)
    }
}

extension MediaOriginal {
    package var size: Int64 {
        switch self {
        case .attachment(_, let target): target.bytes
        case .managed(_, _, _, _, _, let bytes): bytes
        case .unversionedAttachment, .inline: 0
        }
    }

    package var projectID: String? {
        switch self {
        case .attachment(_, let target): target.project.rawValue
        case .managed(_, let target, _, _, _, _): target.project.rawValue
        case .unversionedAttachment, .inline: nil
        }
    }
}

package struct OwnerInspectionView<Target: OwnerInspectionTarget>: View {
    let targets: [Target]
    let client: ChecklistClient
    @Binding var inspected: Set<Target>
    @Environment(\.evidencePlayback) private var playback
    @State private var selected: Target?
    @State private var shownInline: Target?
    @State private var files: [Target: EvidenceFile] = [:]
    @State private var comparing: [Target] = []
    @State private var issue: FileIssue?
    /// The file that `issue` speaks of.
    @State private var missed: Target?
    @State private var isRepeated = false
    @State private var quickLookURL: URL?
    @State private var showComparison = false
    @State private var showFrames = false
    private let optionalReader: Bool
    private let openingInspects: Bool

    package init(targets: [Target], client: ChecklistClient, inspected: Binding<Set<Target>>, optionalReader: Bool = false,
                 openingInspects: Bool = false) {
        self.targets = targets
        self.client = client
        _inspected = inspected
        self.optionalReader = optionalReader
        self.openingInspects = openingInspects
    }

    package var body: some View {
        if !targets.isEmpty {
            VStack(alignment: .leading, spacing: Spacing.small) {
                Text("Exact evidence").checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
                ForEach(targets, id: \.self) { target in
                    evidenceRow(target)
                }
                if let selected {
                    FileProgress("Verifying original…", isRepeated: isRepeated, size: selected.size) { self.selected = nil }
                }
                if let issue { OwnerIssueBanner(issue.text, retry: issue.canRetry ? { selected = missed } : nil) }
                if let text = shownInline?.inlineText {
                    ScrollView {
                        Text(verbatim: text)
                            .font(.body.monospaced())
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 260)
                }
                originalPreview
                if comparing.count == 2 {
                    Button("Open comparison") { showComparison = true }.keyboardShortcut(.space, modifiers: [])
                }
            }
            .sheet(isPresented: $showComparison) { comparison }
            .task(id: selected) {
                await loadOriginal()
            }
            .onDisappear {
                selected = nil
                issue = nil
                missed = nil
                shownInline = nil
                quickLookURL = nil
                files.values.forEach { $0.discard() }
                files = [:]
                comparing = []
            }
        }
    }
    @ViewBuilder private var originalPreview: some View {
        if let quickLookURL {
            if let imagePlayback = playback.image, UTType(filenameExtension: quickLookURL.pathExtension)?.conforms(to: .image) == true {
                Toggle("Frames and sprite sheet", isOn: $showFrames)
                if showFrames { imagePlayback(quickLookURL).id(quickLookURL) }
            }
            if !showFrames { EvidenceQuickLook(url: quickLookURL).frame(height: 320).id(quickLookURL) }
        }
    }
    private func evidenceRow(_ target: Target) -> some View {
        VStack(alignment: .leading) {
            Text(comparisonName(target))
            Text([(files[target]?.version ?? target.objectVersion).map { "Version \($0)" }, target.sha256].compactMap { $0 }
                .joined(separator: " · "))
                .checklistFont(.codeCaption).textSelection(.enabled)
            HStack {
                inspectionActions(target)
            }
        }
    }
    @ViewBuilder private func inspectionActions(_ target: Target) -> some View {
        if target.inlineText != nil {
            Button("Inspect text") {
                selected = nil
                issue = nil
                missed = nil
                quickLookURL = nil
                shownInline = target
                opened(target)
            }
        } else {
            Button("Inspect original") {
                shownInline = nil
                showFrames = false
                if let file = files[target] {
                    selected = nil
                    issue = nil
                    missed = nil
                    quickLookURL = file.url
                    opened(target)
                } else {
                    quickLookURL = nil
                    selected = target
                }
            }
        }
        if openingInspects, inspected.contains(target) { Label("Inspected", systemImage: "checkmark") }
        if files[target] != nil || shownInline == target {
            if !target.comparisonOnly, !openingInspects {
                Button(inspected.contains(target) ? "Inspected" : "Mark inspected") {
                    inspected.insert(target)
                }
                .disabled(inspected.contains(target))
            }
            if files[target] != nil, targets.count > 1 {
                comparisonToggle(target)
            }
        }
    }
    /// Showing a verified original counts as inspecting it where `openingInspects` is set.
    private func opened(_ target: Target) {
        if openingInspects, !target.comparisonOnly { inspected.insert(target) }
    }
    private func comparisonToggle(_ target: Target) -> some View {
        Toggle("Compare", isOn: Binding(
            get: { comparing.contains(target) },
            set: { show in
                comparing.removeAll { $0 == target }
                if show { comparing = Array((comparing + [target]).suffix(2)) }
            }
        ))
        .toggleStyle(.checkbox)
    }
    private var comparison: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            HStack {
                heading("Compare originals")
                Spacer()
                Button("Done") { showComparison = false }.keyboardShortcut(.cancelAction)
            }
            if let player = playback.comparison?(comparing.compactMap { files[$0]?.url }) {
                Text(comparing.map(comparisonName).joined(separator: "  ·  ")).checklistFont(.captionStrong)
                player
            } else { comparisonPreviews }
        }
        .padding(Spacing.page)
        .frame(minWidth: 720)
    }
    private func comparisonName(_ target: Target) -> String {
        target.comparisonOnly ? "\(target.name) · Previous" : target.name
    }
    private var comparisonPreviews: some View {
        HStack(alignment: .top) { ForEach(comparing, id: \.self, content: comparisonTile) }
    }

    @ViewBuilder private func comparisonTile(_ target: Target) -> some View {
        if let url = files[target]?.url {
            VStack {
                EvidenceQuickLook(url: url).frame(height: 320)
                Text(comparisonName(target))
            }
        }
    }
    private func loadOriginal() async {
        isRepeated = false
        guard let target = selected else { return }
        issue = nil
        missed = nil
        do {
            let file = try await readTwice { try await target.readOriginal(using: client) } before: { isRepeated = true }
            guard !Task.isCancelled, selected == target else { file.discard(); return }
            if files.count >= 2, let evicted = files.keys.first(where: { !comparing.contains($0) }) ?? files.keys.first {
                files.removeValue(forKey: evicted)?.discard()
                comparing.removeAll { $0 == evicted }
            }
            files[target] = file
            shownInline = nil
            showFrames = false
            quickLookURL = file.url
            opened(target)
        } catch ClientError.refused(404, nil) where optionalReader {}
        catch ClientError.refused(501, _) where optionalReader {}
        catch {
            guard !Task.isCancelled, selected == target else { return }
            issue = FileIssue(error, isRepeated: isRepeated)
            missed = target
        }
        selected = nil
    }
}
