import AppKit
import ChecklistTransport
import ImageIO
import SwiftUI

protocol OwnerInspectionTarget: Hashable, Sendable {
    var name: String { get }
    var objectVersion: Int64? { get }
    var sha256: String? { get }
    var inlineText: String? { get }
    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile
}

extension OwnerInspectionTarget {
    var inlineText: String? { nil }
}

extension EvidenceTarget: OwnerInspectionTarget {
    func readOriginal(using client: ChecklistClient) async throws -> EvidenceFile {
        try await EvidenceReader(client: client).read(self, as: .original)
    }
}

struct OwnerInspectionView<Target: OwnerInspectionTarget>: View {
    let targets: [Target]
    let client: ChecklistClient
    @Binding var inspected: Set<Target>
    @State private var selected: Target?
    @State private var shownInline: Target?
    @State private var files: [Target: EvidenceFile] = [:]
    @State private var comparing: [Target] = []
    @State private var issue: String?
    @State private var quickLookURL: URL?

    var body: some View {
        if !targets.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                Text("Exact evidence").font(.headline)
                ForEach(targets, id: \.self) { target in
                    VStack(alignment: .leading) {
                        Text(target.name)
                        Text([(files[target]?.version ?? target.objectVersion).map { "Version \($0)" }, target.sha256].compactMap { $0 }
                            .joined(separator: " · "))
                            .font(.caption.monospaced()).textSelection(.enabled)
                        HStack {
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
                                    if let file = files[target] { quickLookURL = file.url }
                                    else { selected = target }
                                }
                            }
                            if files[target] != nil || shownInline == target {
                                Button(inspected.contains(target) ? "Inspected" : "Mark inspected") {
                                    inspected.insert(target)
                                }
                                .disabled(inspected.contains(target))
                                if files[target] != nil, targets.count > 1 {
                                    Toggle("Compare", isOn: Binding(
                                        get: { comparing.contains(target) },
                                        set: { show in
                                            comparing.removeAll { $0 == target }
                                            if show { comparing = Array((comparing + [target]).suffix(2)) }
                                        }
                                    ))
                                    .toggleStyle(.checkbox)
                                }
                            }
                        }
                    }
                }
                if selected != nil { ProgressView("Verifying original…") }
                if let issue { Text(issue).foregroundStyle(.secondary) }
                if let text = shownInline?.inlineText {
                    ScrollView {
                        Text(verbatim: text)
                            .font(.body.monospaced())
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 260)
                }
                if let quickLookURL {
                    EvidenceQuickLook(url: quickLookURL).frame(height: 320).id(quickLookURL)
                }
                if comparing.count == 2 {
                    HStack(alignment: .top) {
                        ForEach(comparing, id: \.self) { target in
                            VStack(alignment: .leading) {
                                if let url = files[target]?.url, let image = thumbnail(url) {
                                    Image(nsImage: image).resizable().scaledToFit()
                                        .accessibilityLabel(target.name)
                                        .frame(maxHeight: 230)
                                } else if let url = files[target]?.url {
                                    Button("Quick Look \(target.name)") { quickLookURL = url }
                                }
                                Text(target.name).font(.caption)
                            }
                            .frame(maxWidth: .infinity)
                        }
                    }
                }
            }
            .task(id: selected) {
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
                    quickLookURL = file.url
                } catch is CancellationError { return }
                catch {
                    guard !Task.isCancelled, selected == target else { return }
                    issue = ownerIssue(error)
                }
                selected = nil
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

    private func thumbnail(_ url: URL) -> NSImage? {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceThumbnailMaxPixelSize: 540,
                kCGImageSourceCreateThumbnailWithTransform: true,
              ] as CFDictionary) else { return nil }
        return NSImage(cgImage: image, size: .zero)
    }
}
