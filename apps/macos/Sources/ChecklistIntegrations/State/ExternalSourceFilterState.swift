import Foundation

/// Filter selection for ticket list source & external state (§4, §7.3).
public struct TicketSourceFilterSelection: Codable, Equatable, Hashable, Sendable {
    public static let noneValue = "none"
    public var sourceProvider: String?, externalState: ExternalStateFilter?

    public init(sourceProvider: String? = nil, externalState: ExternalStateFilter? = nil) {
        self.sourceProvider = sourceProvider
        self.externalState = sourceProvider != nil && sourceProvider != Self.noneValue ? externalState : nil
    }

    public var isActive: Bool { sourceProvider != nil || externalState != nil }
    public var allowsExternalState: Bool { sourceProvider != nil && sourceProvider != Self.noneValue }

    public mutating func setSourceProvider(_ value: String?) {
        sourceProvider = value
        if !allowsExternalState { externalState = nil }
    }

    public mutating func reset() { sourceProvider = nil; externalState = nil }
}

/// Pure helpers governing source-filter visibility, labels, backward-compatible query encoding, and hiding redundant `source:` tags (§0 #7, §4, §7.3).
public enum ExternalSourceFilterLogic {
    public static func shouldShowFilter(facet: SourcesFacet?, selection: TicketSourceFilterSelection) -> Bool {
        if selection.isActive { return true }
        return facet.map { !$0.isEmpty } ?? false
    }

    public static func activeFilterLabel(selection: TicketSourceFilterSelection, facet: SourcesFacet?) -> String? {
        guard let provider = selection.sourceProvider else { return nil }
        let label = provider == TicketSourceFilterSelection.noneValue
            ? "No external source" : (facet?.entries.first(where: { $0.id == provider })?.name ?? provider)
        if let state = selection.externalState, selection.allowsExternalState { return "Source: \(label) · \(state.label)" }
        return "Source: \(label)"
    }

    /// Emits `source_provider`/`external_state` only when the server returned a `sources` facet (§7.3).
    public static func wireViewFields(selection: TicketSourceFilterSelection, serverReturnedSourcesFacet: Bool) -> [String: String] {
        guard serverReturnedSourcesFacet else { return [:] }
        var fields: [String: String] = [:]
        if let sourceProvider = selection.sourceProvider { fields["source_provider"] = sourceProvider }
        if let externalState = selection.externalState, selection.allowsExternalState { fields["external_state"] = externalState.rawValue }
        return fields
    }

    public static func visibleTags(_ tags: [String], hasStructuredSource: Bool) -> [String] {
        hasStructuredSource ? tags.filter { !$0.lowercased().hasPrefix("source:") } : tags
    }
}
