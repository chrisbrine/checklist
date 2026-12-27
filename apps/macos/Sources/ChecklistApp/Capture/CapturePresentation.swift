import AppKit
import ChecklistOwner
import Foundation

public struct CaptureProject: Identifiable, Sendable {
    public let id: String
    public let title: String
    public let archived: Bool
    let defaults: CaptureDefaults

    public init(id: String, title: String, archived: Bool = false, captureDefaults: WatchValue = .null) {
        self.id = id
        self.title = title
        self.archived = archived
        defaults = CaptureDefaults(captureDefaults)
    }
}

@MainActor
public final class CaptureLifecycle {
    public var requestClose: (() -> Void)?
    public var requestSubmit: (() -> Void)?
    public var saveForQuit: (() async -> Bool)?
    public var didProcessInput: ((UUID) -> Void)?
    var binding: UUID?

    public init() {}
}

public struct CapturePresentation {
    let initialProject: String?
    let initialEpic: String?
    let inputs: [CaptureInput]
    let draftID: String?
    let lifecycle: CaptureLifecycle?
    public init(initialProject: String? = nil, initialEpic: String? = nil, inputs: [CaptureInput] = [],
                draftID: String? = nil, lifecycle: CaptureLifecycle? = nil) {
        self.initialProject = initialProject
        self.initialEpic = initialEpic
        self.inputs = inputs
        self.draftID = draftID
        self.lifecycle = lifecycle
    }
}

public struct CaptureInput: Identifiable, Equatable, Sendable {
    public let id = UUID()
    let selections: [CaptureSelection]

    public init(files: [URL]) { selections = files.filter(\.isFileURL).map(CaptureSelection.file) }

    private init(image: Data) { selections = [.image(image)] }

    public var files: [URL] {
        selections.compactMap { if case .file(let url) = $0 { url } else { nil } }
    }

    public static func == (lhs: Self, rhs: Self) -> Bool { lhs.id == rhs.id }

    public func stage() async throws -> [StagedTicketAttachment] {
        var staged: [StagedTicketAttachment] = []
        do {
            for selection in selections { staged.append(try await selection.stage(in: .application)) }
            return staged
        } catch {
            staged.forEach { $0.discard() }
            throw error
        }
    }

    @MainActor public static func clipboard() -> Self? {
        let board = NSPasteboard.general
        if let files = board.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
           !files.isEmpty { return Self(files: files) }
        return (board.data(forType: .png) ?? board.data(forType: .tiff)).map(Self.init(image:))
    }
}
