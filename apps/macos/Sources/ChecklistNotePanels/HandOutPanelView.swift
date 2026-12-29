import ChecklistEvidence
import ChecklistOwner
import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistTrustedControls
import Foundation
import Observation
import SwiftUI

/// State and verified-file lifecycle for the native hand-out panel (Quick Look, Open in…, Finder, links, Copy).
/// Opening this panel launches NOTHING, downloads NOTHING, and writes NOTHING to the pasteboard.
@MainActor @Observable
package final class HandOutPanelModel {
    package let intent: HandOutIntent
    private let client: ChecklistClient
    private let performer: any HandOutPerforming

    package private(set) var metadata: WatchValue?
    package private(set) var verifiedFile: EvidenceFile?
    package private(set) var showingQuickLook = false
    package private(set) var busy = false
    /// The file did not arrive, and the panel reads it once more.
    package private(set) var isRepeated = false
    package private(set) var issue: String?
    package private(set) var copied = false

    package init(intent: HandOutIntent, client: ChecklistClient, performer: any HandOutPerforming = LiveHandOutPerformer()) {
        self.intent = intent
        self.client = client
        self.performer = performer
    }

    package var displayName: String {
        switch intent.target {
        case .file(let target):
            TicketPanelText.plain(metadata?.text("name", "filename") ?? target.attachment.rawValue)
        case .link(_, _, let link):
            HandOutLinkDisplay.format(link).host
        }
    }

    /// Read-only metadata lookup for a file target; downloads zero bytes and launches nothing.
    package func loadFileMetadata() async {
        guard case .file(let target) = intent.target, metadata == nil else { return }
        do {
            let evidence = try Self.evidenceTarget(for: target, name: target.attachment.rawValue)
            metadata = try await EvidenceReader(client: client).metadata(evidence, representation: .original)
        } catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }

    /// Triggered ONLY by a fresh guarded press on `Quick Look`.
    package func performQuickLook() async {
        guard let file = await verifySelectedFile() else { return }
        verifiedFile = file
        showingQuickLook = true
    }

    /// Triggered ONLY by a fresh guarded press on `Open in…`.
    package func performOpenIn(application: URL? = nil) async {
        guard let file = await verifySelectedFile() else { return }
        performer.openFile(file.url, application: application)
    }

    /// Triggered ONLY by a fresh guarded press on `Show in Finder`.
    package func performRevealInFinder() async {
        guard let file = await verifySelectedFile() else { return }
        performer.revealInFinder(file.url)
    }

    /// Triggered ONLY by a fresh guarded press on `Open link`.
    package func performOpenLink() {
        guard case .link(_, _, let link) = intent.target else { return }
        performer.openURL(link.url)
    }

    /// Triggered ONLY by a fresh guarded press on `Copy`.
    package func performCopy() {
        switch intent.target {
        case .file:
            performer.copyText(displayName)
        case .link(_, _, let link):
            performer.copyText(link.url.absoluteString)
        }
        copied = true
    }

    /// Releases the verified temporary copy once when the panel or Quick Look closes (908a96b9).
    package func releaseFile() {
        showingQuickLook = false
        verifiedFile?.discard()
        verifiedFile = nil
    }

    private func verifySelectedFile() async -> EvidenceFile? {
        guard case .file(let target) = intent.target, !busy else { return nil }
        if let verifiedFile { return verifiedFile }
        busy = true
        defer { (busy, isRepeated) = (false, false) }
        issue = nil
        do {
            let evidence = try Self.evidenceTarget(for: target, name: displayName)
            let file = try await readTwice { try await EvidenceReader(client: client).read(evidence, as: .original) } before: { isRepeated = true }
            verifiedFile = file
            return file
        } catch {
            issue = FileIssue(error, isRepeated: isRepeated).text
            return nil
        }
    }

    package static func evidenceTarget(for file: DisplayedFileTarget, name: String) throws -> EvidenceTarget {
        guard let version = Int64(file.version.rawValue), version > 0,
              let target = EvidenceTarget.displayedFile(
                  ticket: WatchID(file.project.rawValue, file.task.rawValue),
                  attachment: file.attachment.rawValue,
                  object: (version: version, digest: file.digest.rawValue),
                  name: name
              ) else {
            throw ClientError.invalidRequest
        }
        return target
    }
}

/// Native hand-out panel opened by `hand_out`. Has NO default button; every action (including Copy)
/// is a guarded `CommitButton` requiring a fresh native press after `StripGuard` settles.
package struct HandOutPanelView: View {
    @StateObject private var modelState: RetainedState<HandOutPanelModel>
    private let entry: FormEntry
    private let close: () -> Void

    private var model: HandOutPanelModel { modelState.value }

    package init(
        intent: HandOutIntent,
        client: ChecklistClient,
        entry: FormEntry = .page,
        performer: any HandOutPerforming = LiveHandOutPerformer(),
        close: @escaping () -> Void
    ) {
        _modelState = StateObject(wrappedValue: RetainedState(HandOutPanelModel(intent: intent, client: client, performer: performer)))
        self.entry = entry
        self.close = close
    }

    private var commitEntry: CommitEntry { entry == .page ? .page : .native }

    package var body: some View {
        TicketPanelFrame(key: panelKind, title: model.displayName, entry: entry, close: closeAndRelease) {
            VStack(alignment: .leading, spacing: Spacing.group) {
                switch model.intent.target {
                case .file(let file): fileBody(file)
                case .link(_, _, let link): linkBody(link)
                }
                if let issue = model.issue {
                    Text(verbatim: issue).foregroundStyle(Color.checklistSecondaryText)
                }
                if model.copied {
                    Text("Copied.").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
                }
            }
        }
        .frame(minWidth: 460)
        .task { await model.loadFileMetadata() }
        .onDisappear { model.releaseFile() }
    }

    private var panelKind: String {
        switch model.intent.target {
        case .file: "File"
        case .link: "Link"
        }
    }

    @ViewBuilder
    private func fileBody(_ file: DisplayedFileTarget) -> some View {
        let size = model.metadata?["size"].integer.map { "\($0) bytes" } ?? ""
        let mime = model.metadata?["mime_type"].string ?? ""
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(verbatim: "Version \(file.version.rawValue)" + (size.isEmpty ? "" : " · \(size)") + (mime.isEmpty ? "" : " · \(mime)"))
                .checklistFont(.caption)
                .foregroundStyle(Color.checklistSecondaryText)
            if model.busy {
                FileProgress("Verifying file…", isRepeated: model.isRepeated, size: model.metadata?["size"].integer ?? 0)
            }
            fileActionsRow
            if model.showingQuickLook, let verified = model.verifiedFile {
                EvidenceQuickLook(url: verified.url)
                    .frame(height: 320)
                    .id(verified.url)
                    .accessibilityLabel("Quick Look preview of \(model.displayName)")
            }
        }
    }

    private var fileActionsRow: some View {
        HStack(spacing: Spacing.small) {
            CommitButton("Quick Look", key: "handout-ql", entry: commitEntry, style: (false, false, !model.busy)) {
                Task { await model.performQuickLook() }
            }
            CommitButton("Open in…", key: "handout-open", entry: commitEntry, style: (false, false, !model.busy)) {
                chooseApplication()
            }
            CommitButton("Show in Finder", key: "handout-finder", entry: commitEntry, style: (false, false, !model.busy)) {
                Task { await model.performRevealInFinder() }
            }
            CommitButton("Copy", key: "handout-copy", entry: commitEntry, style: (false, false, true)) {
                model.performCopy()
            }
        }
    }

    private func linkBody(_ link: VerifiedLink) -> some View {
        let parts = HandOutLinkDisplay.format(link)
        return VStack(alignment: .leading, spacing: Spacing.small) {
            (Text(verbatim: parts.scheme) + Text(verbatim: parts.host).bold() + Text(verbatim: parts.remainder))
                .textSelection(.enabled)
            if let ascii = parts.asciiEncoded {
                Text(verbatim: "Encoded: \(ascii)")
                    .checklistFont(.codeCaption)
                    .foregroundStyle(Color.checklistSecondaryText)
                    .textSelection(.enabled)
            }
            HStack(spacing: Spacing.small) {
                CommitButton("Open link", key: "handout-url", entry: commitEntry, style: (false, false, true)) {
                    model.performOpenLink()
                }
                CommitButton("Copy", key: "handout-copy", entry: commitEntry, style: (false, false, true)) {
                    model.performCopy()
                }
            }
        }
    }

    private func chooseApplication() {
        EvidenceAppChooser.pick { app in
            Task { await model.performOpenIn(application: app) }
        }
    }

    private func closeAndRelease() {
        model.releaseFile()
        close()
    }
}
