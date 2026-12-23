import AVFoundation
import Foundation
import Observation

/// One picture that a card can show. `read` loads and verifies its original.
package struct TakePiece: Identifiable {
    /// A verified copy on this Mac.
    package struct File: Sendable {
        let url: URL
        let discard: @Sendable () -> Void

        package init(url: URL, discard: @escaping @Sendable () -> Void) {
            self.url = url
            self.discard = discard
        }
    }

    package let id: AnyHashable
    let label: String
    let name: String
    /// Why its place has no picture. Then nothing is loaded.
    let gap: TakeGap?
    let read: @Sendable () async throws -> File
    var kind: TakeKind? { TakeKind(name: name) }
    /// Nobody can look at a file that is missing.
    var canBeSeen: Bool { gap == nil || gap?.step != nil }

    package init(id: AnyHashable, label: String, name: String, gap: TakeGap? = nil, read: @escaping @Sendable () async throws -> File) {
        self.id = id
        self.label = label
        self.name = name
        self.gap = gap
        self.read = read
    }
}

/// Why a picture does not show, in plain words, and whether another try can help.
struct TakeIssue {
    private static let broken: Set<AVError.Code> = [.fileFormatNotRecognized, .fileFailedToParse, .decodeFailed]
    let text: String
    let canRetry: Bool

    init(_ error: any Error, describe: (any Error) -> String) {
        switch error {
        case let error as MediaPlaybackBudget.Refusal: (text, canRetry) = (error.localizedDescription, error.canRetry)
        case let error as AVError:
            text = [error.localizedDescription, (error as NSError).localizedFailureReason].compactMap { $0?.trimmingCharacters(in: ["."]).appending(".") }
                .joined(separator: " ")
            canRetry = !Self.broken.contains(error.code)
        default: (text, canRetry) = (describe(error), true)
        }
    }
}

/// Lets a few tasks run at a time, the newest first: on a page that scrolls, that is the one in view.
@MainActor package final class TakeTurns {
    /// The client allows two downloads at a time, in all windows together.
    static let downloads = TakeTurns(2)
    private var free: Int
    private var waiting: [CheckedContinuation<Void, Never>] = []

    package init(_ count: Int) { free = count }

    package func take<Value>(_ work: () async throws -> Value) async throws -> Value {
        if free > 0 { free -= 1 }
        else { await withCheckedContinuation { waiting.append($0) } }
        defer {
            if let next = waiting.popLast() { next.resume() } else { free += 1 }
        }
        try Task.checkCancellation()
        return try await work()
    }
}

/// What the cards of one page share: the verified copies, the pause and the room for a picture.
@MainActor @Observable package final class TakePage {
    /// What to do after a failed read: a change ended it, another read was in the way, or it failed for good.
    package enum Failure { case ended, busy, final }

    package var paused = false
    /// The visible part of the page.
    package var room = CGSize.zero
    /// Counts how often the page opened. Closing it removes the copies, so a card asks for them again at the next visit.
    private(set) var visit = 0
    @ObservationIgnored let judge: (any Error) -> Failure
    @ObservationIgnored let describe: (any Error) -> String
    @ObservationIgnored private var files: [AnyHashable: TakePiece.File] = [:]
    @ObservationIgnored private var closed = false

    package init(judge: @escaping (any Error) -> Failure, describe: @escaping (any Error) -> String) {
        self.judge = judge
        self.describe = describe
    }

    func file(for piece: TakePiece) async throws -> URL {
        if let file = files[piece.id] { return file.url }
        return try await TakeTurns.downloads.take {
            if let file = files[piece.id] { return file.url }
            let file = try await read(piece)
            guard !closed else { file.discard(); throw CancellationError() }
            files[piece.id] = file
            return file.url
        }
    }

    /// A read that a change ended is no failure: it runs again. One that was in the way of others waits a moment.
    private func read(_ piece: TakePiece) async throws -> TakePiece.File {
        var busy = 0
        while true {
            do { return try await piece.read() } catch {
                try Task.checkCancellation()
                switch judge(error) {
                case .ended: try await Task.sleep(for: .milliseconds(50))
                case .busy where busy < 5:
                    busy += 1
                    try await Task.sleep(for: .milliseconds(200 << busy))
                default: throw error
                }
            }
        }
    }

    /// Retry reads and verifies the original again.
    func forget(_ piece: TakePiece) { files.removeValue(forKey: piece.id)?.discard() }

    package func open() {
        if closed { visit += 1 }
        closed = false
    }

    package func close() {
        closed = true
        files.values.forEach { $0.discard() }
        files = [:]
    }
}
