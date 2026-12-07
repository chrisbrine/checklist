import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

protocol OwnerInspectionTarget: Hashable, Sendable {
    var name: String { get }
    var objectVersion: Int64? { get }
    var sha256: String? { get }
    var inlineText: String? { get }
    var comparisonOnly: Bool { get }
    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile
}

extension OwnerInspectionTarget {
    var inlineText: String? { nil }
    var comparisonOnly: Bool { false }
}

extension EvidenceTarget: OwnerInspectionTarget {
    var comparisonOnly: Bool { retained != nil }
    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile {
        let reader = EvidenceReader(client: client)
        if let retained { return try await reader.readRetained(retained) }
        return try await reader.read(self, as: .original)
    }
}

public struct EvidencePlayback {
    let image: (@MainActor (URL) -> AnyView)?
    let comparison: (@MainActor ([URL]) -> AnyView?)?
    public init(image: (@MainActor (URL) -> AnyView)? = nil, comparison: (@MainActor ([URL]) -> AnyView?)? = nil) {
        self.image = image
        self.comparison = comparison
    }
}
public extension EnvironmentValues { @Entry var evidencePlayback = EvidencePlayback() }

struct OwnerInspectionView<Target: OwnerInspectionTarget>: View {
    let targets: [Target]
    let client: ChecklistClient
    @Binding var inspected: Set<Target>
    @Environment(\.evidencePlayback) private var playback
    @State private var selected: Target?
    @State private var shownInline: Target?
    @State private var files: [Target: EvidenceFile] = [:]
    @State private var comparing: [Target] = []
    @State private var issue: String?
    @State private var quickLookURL: URL?
    @State private var showComparison = false
    @State private var showFrames = false
    var body: some View {
        if !targets.isEmpty {
            VStack(alignment: .leading, spacing: Spacing.small) {
                Text("Exact evidence").checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
                ForEach(targets, id: \.self) { target in
                    evidenceRow(target)
                }
                if selected != nil { ProgressView("Verifying original…") }
                if let issue { OwnerIssueBanner(issue) }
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
                quickLookURL = nil
                shownInline = target
            }
        } else {
            Button("Inspect original") {
                shownInline = nil
                showFrames = false
                if let file = files[target] { quickLookURL = file.url }
                else { selected = target }
            }
        }
        if files[target] != nil || shownInline == target {
            if !target.comparisonOnly {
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
        guard let target = selected else { return }
        issue = nil
        do {
            let file = try await target.readOriginal(using: client)
            guard !Task.isCancelled, selected == target else { file.discard(); return }
            if files.count >= 2, let evicted = files.keys.first(where: { !comparing.contains($0) }) ?? files.keys.first {
                files.removeValue(forKey: evicted)?.discard()
                comparing.removeAll { $0 == evicted }
            }
            files[target] = file
            shownInline = nil
            showFrames = false
            quickLookURL = file.url
        } catch is CancellationError { return }
        catch {
            guard !Task.isCancelled, selected == target else { return }
            issue = ownerIssue(error)
        }
        selected = nil
    }
}
