import ChecklistTransport
import SwiftUI

/// The wait for a file. A transfer cannot go on where it broke off, so the second try begins from zero. With a long file that takes its
/// time: the owner reads it, and can stop.
package struct FileProgress: View {
    private let words: String
    private let isRepeated: Bool
    private let size: Int64
    private let stop: (() -> Void)?

    /// `size`: zero when nobody knows it before the file is there.
    package init(_ words: String, isRepeated: Bool, size: Int64 = 0, stop: (() -> Void)? = nil) {
        (self.words, self.isRepeated, self.size, self.stop) = (words, isRepeated, size, stop)
    }

    private var again: String {
        let what = size > 0 ? "all " + size.formatted(.byteCount(style: .file)) : "it"
        return "The file did not arrive the first time. Checklist reads \(what) once more, from the start…"
    }

    package var body: some View {
        if isRepeated {
            ProgressView(again)
            if let stop { Button("Stop", action: stop) }
        } else { ProgressView(words) }
    }
}

/// What the owner reads when a file could not be opened, and whether another try can help.
package struct FileIssue: Equatable {
    package let text: String
    package let canRetry: Bool

    /// `isRepeated`: the second try had begun. `words` names what another try cannot change.
    package init(_ error: any Error, isRepeated: Bool, words: (any Error) -> String = ownerIssue) {
        let isRefused = if case ClientError.refused = error { true } else { false }
        canRetry = switch WatchIssue(error) {
        case .expired, .stale: true
        case .failed: !isRefused
        default: false
        }
        text = isRepeated && canRetry ? "The file did not arrive. Checklist tried twice." : words(error)
    }
}
