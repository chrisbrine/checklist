import UniformTypeIdentifiers

/// Why a place has no picture, and how the owner can look at its file instead.
package struct TakeGap: Hashable, Sendable {
    let reason: String
    /// Without a step there is nothing to open, so the decision does not wait for this place.
    let step: String?
    var text: String { [reason, step].compactMap { $0 }.joined(separator: " ") }
}

/// A file of an item, as the server describes it.
package struct TakeFile<File: Hashable & Sendable> {
    let file: File
    let name: String
    /// The place and the label of its slot in the layout, when that is a slot for references.
    var reference: (place: Int, label: String)?
    /// Whether it stands in the slot of the take itself. Nil when the layout does not name that slot.
    package var isOwn: Bool?
    /// Its name among several takes that the owner chooses from.
    let candidate: String?
    /// Why the file cannot be opened at all.
    let issue: String?

    package init(_ file: File, name: String, reference: (place: Int, label: String)?, candidate: String?, issue: String?) {
        (self.file, self.name, self.reference, self.candidate, self.issue) = (file, name, reference, candidate, issue)
    }

    var asTake: Self {
        var take = self
        take.reference = nil
        return take
    }

    var gap: TakeGap? {
        if let issue { return TakeGap(reason: issue, step: nil) }
        guard TakeKind(name: name) == nil else { return nil }
        let isSound = UTType(filenameExtension: (name as NSString).pathExtension)?.conforms(to: .audio) == true
        let short = name.count > 60 ? "\(name.prefix(40))…\(name.suffix(16))" : name
        return TakeGap(reason: isSound ? "“\(short)” is a sound and has no picture." : "This page cannot draw “\(short)”.",
                       step: "Open it with Inspect original.")
    }
}

/// Which files of an item stand side by side: its takes in the order of the server, then the one comparison piece (CL-421).
/// The first video reference wins, because the owner compares takes. Without one it is the first picture in layout order.
/// A take that cannot be drawn or has no file keeps its place, so that nobody takes the earlier take for the new one (CL-843).
/// Any other file that cannot be drawn, such as the sound of a clip, takes no place. When the layout does not name the slot of
/// the take, a file has a place without a picture only when nothing else of its candidate can be drawn.
/// The web page follows the same rule. Both run the cases of Tests/Shared/take-pieces.json.
package struct TakeArrangement<File: Hashable & Sendable> {
    package struct Piece: Sendable {
        package let file: File?
        package let label: String
        package let gap: TakeGap?
    }

    package let main: [Piece]
    package let others: [Piece]

    package init(_ listed: [TakeFile<File>]) {
        // One file can stand in the slot of the take and in that of a reference. It is the take when no other file is.
        let hasTake = listed.contains { $0.reference == nil && $0.isOwn == true }
        let files = hasTake ? listed : listed.map { $0.isOwn == true ? $0.asTake : $0 }
        let references = files.filter { $0.reference != nil && $0.gap == nil }.sorted { ($0.reference?.place ?? 0) < ($1.reference?.place ?? 0) }
        let compared = (references.first { TakeKind(name: $0.name) == .movie } ?? references.first)?.file
        let shown = files.filter { $0.reference == nil && $0.gap == nil }
        let takes = files.filter { file in
            file.reference == nil && (file.gap == nil || file.isOwn ?? !shown.contains { $0.candidate == file.candidate })
        }.map {
            Piece(file: $0.file, label: $0.candidate ?? (compared == nil ? "Take" : "New take"), gap: $0.gap)
        }
        let missing = Piece(file: nil, label: "New take", gap: TakeGap(reason: "This item came without a separate file of the new take. An agent must add it.", step: nil))
        let named = references.map { Piece(file: $0.file, label: $0.reference?.label ?? "", gap: nil) }
        main = (takes.isEmpty && !files.isEmpty ? [missing] : takes) + named.filter { $0.file == compared }
        others = named.filter { $0.file != compared }
    }
}
