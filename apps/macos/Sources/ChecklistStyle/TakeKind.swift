import Foundation
import UniformTypeIdentifiers

/// The kind of a picture that the page draws, by the name of its file.
package enum TakeKind {
    case movie, image

    package init?(name: String) {
        let type = UTType(filenameExtension: (name as NSString).pathExtension)
        if type?.conforms(to: .movie) == true { self = .movie }
        else if type?.conforms(to: .image) == true { self = .image }
        else { return nil }
    }

    /// The names of the candidates of an item, by their place. A picture goes by its file name when that is plain words, such as
    /// “Painted theater.png”. The names must tell all candidates apart, else each one has its number.
    package static func names(of count: Int, _ pictures: [(place: Int?, file: String)]) -> [String] {
        let named = pictures.sorted { ($0.place ?? -1) < ($1.place ?? -1) }, names = named.compactMap { plainName($0.file) }
        let isClear = named.map(\.place) == Array(0..<count) && Set(names.map { $0.lowercased() }).count == count
        return isClear ? names : (0..<count).map { "Candidate \($0 + 1)" }
    }

    private static func plainName(_ file: String) -> String? {
        let name = (file as NSString).deletingPathExtension
        guard Self(name: file) == .image, name.count <= 40, name.contains(" ") else { return nil }
        return name.allSatisfy { $0.isLetter || $0 == " " } ? name : nil
    }
}

/// Lets a few tasks run at a time, the newest first: on a page that scrolls, that is the one in view.
@MainActor package final class TakeTurns {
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
