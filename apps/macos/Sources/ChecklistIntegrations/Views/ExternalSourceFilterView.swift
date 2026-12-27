import SwiftUI

/// Provider-neutral **Source** submenu for the ticket list Filters menu (§4, §7.3).
public struct ExternalSourceFilterView: View {
    public let facet: SourcesFacet?, selection: TicketSourceFilterSelection
    public let onChange: (TicketSourceFilterSelection) -> Void

    public init(facet: SourcesFacet?, selection: TicketSourceFilterSelection, onChange: @escaping (TicketSourceFilterSelection) -> Void) {
        self.facet = facet; self.selection = selection; self.onChange = onChange
    }

    public var body: some View {
        if ExternalSourceFilterLogic.shouldShowFilter(facet: facet, selection: selection) {
            Menu("Source") { menuContent }.accessibilityIdentifier("integrations.sourceFilter")
        }
    }

    @ViewBuilder private var menuContent: some View {
        sourceChoiceButton("Any source", value: nil)
        sourceChoiceButton("No external source", value: TicketSourceFilterSelection.noneValue)
        if let entries = facet?.entries, !entries.isEmpty {
            Divider()
            ForEach(entries) { entry in sourceChoiceButton("\(entry.name) (\(entry.count))", value: entry.id) }
        }
        if selection.allowsExternalState { Divider(); externalStateMenu }
    }

    private var externalStateMenu: some View {
        Menu("External state") {
            stateChoiceButton("Any", state: nil)
            ForEach(ExternalStateFilter.allCases, id: \.self) { stateChoiceButton($0.label, state: $0) }
        }
    }

    private func sourceChoiceButton(_ title: String, value: String?) -> some View {
        Button {
            var next = selection; next.setSourceProvider(value); onChange(next)
        } label: {
            if selection.sourceProvider == value { Label(title, systemImage: "checkmark") } else { Text(title) }
        }
    }

    private func stateChoiceButton(_ title: String, state: ExternalStateFilter?) -> some View {
        Button {
            var next = selection; next.externalState = state; onChange(next)
        } label: {
            if selection.externalState == state { Label(title, systemImage: "checkmark") } else { Text(title) }
        }
    }
}
