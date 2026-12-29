import ChecklistOwner
import Foundation

public enum CaptureKind: String, Codable, CaseIterable, Identifiable, Sendable {
    case work, bug, asset, playtest, question

    public var id: Self { self }
    public var title: String { rawValue.capitalized }

    public var fields: [CaptureStarterField] {
        switch self {
        case .bug: [
            .init(key: "reproduction", label: "Steps to reproduce", prompt: "1. Open… 2. Press… 3. See…", bytes: 16_000, lines: 4),
            .init(key: "expected", label: "Expected result", prompt: "What should happen", bytes: 4_000),
            .init(key: "actual", label: "Actual result", prompt: "What happens instead", bytes: 4_000),
        ]
        case .playtest: [
            .init(key: "build", label: "Build", prompt: "Build number, version or file", bytes: 500),
            .init(key: "platform", label: "Platform", prompt: "For example macOS, iPhone or Steam Deck", bytes: 200),
            .init(key: "clip", label: "Clip", prompt: "Link or file name", bytes: 2_000),
        ]
        default: []
        }
    }

    public func parameters(_ values: [String: String]) throws -> [String: String] {
        var result: [String: String] = [:]
        for field in fields {
            guard let value = values[field.key], !value.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                continue
            }
            guard value.utf8.count <= field.bytes else { throw CaptureInputError.longField(field.label, field.bytes) }
            result[field.key] = value
        }
        return result
    }
}

public struct CaptureStarterField: Identifiable, Sendable {
    public let key: String
    public let label: String
    public let prompt: String
    public let bytes: Int
    public var lines: Int = 1
    public var id: String { key }
}

struct CaptureDefaults: Sendable {
    let kinds: [CaptureKind]
    let initialKind: CaptureKind
    private let hints: [CaptureKind: [String]]

    init(_ value: WatchValue) {
        let rawKinds = value["enabled_kinds"].array.compactMap { $0.string.flatMap(CaptureKind.init(rawValue:)) }
        let available = Set(rawKinds)
        kinds = available.contains(.work) ? CaptureKind.allCases.filter(available.contains) : CaptureKind.allCases
        let rawDefault = value["default_kind"].string.flatMap(CaptureKind.init(rawValue:))
        initialKind = rawDefault.flatMap { available.contains($0) ? $0 : nil } ?? .work
        var decoded: [CaptureKind: [String]] = [:]
        for row in value["starter_overrides"].array {
            guard let kind = row["kind"].string.flatMap(CaptureKind.init(rawValue:)), decoded[kind] == nil else { continue }
            decoded[kind] = ["brief_hint", "outcome_hint"].compactMap { row[$0].string }.filter { !$0.isEmpty }
        }
        hints = decoded
    }

    func hint(for kind: CaptureKind) -> String? {
        let text = hints[kind]?.joined(separator: " · ")
        return text?.isEmpty == false ? text : nil
    }
}

enum CaptureInputError: LocalizedError {
    case longField(String, Int), invalidFile, tooManyFiles, noClipboardItem, transferUnavailable

    var errorDescription: String? {
        switch self {
        case let .longField(label, count): "\(label) can contain at most \(count.formatted()) bytes."
        case .invalidFile: "Choose a regular local file within the upload size limit."
        case .tooManyFiles: "Choose at most 20 files per ticket."
        case .noClipboardItem: "The clipboard has no local file or image."
        case .transferUnavailable: "No upload grant is available. Try the file again."
        }
    }
}
