import SwiftUI

/// Native destinations only. A web page cannot choose the project, session or presentation here.
package enum AdministrationPlace: Hashable, Sendable {
    case settings, requirements
    case storage
    case ticketCleanup(String)
    case reviewTypes
    case newRound(String?)
    case round(MediaRoundSheet, String, String?)
}

package struct AdministrationRequest {
    package let place: AdministrationPlace
    package let client: ObjectIdentifier
    package let project: String?
    package let sheet: Bool
    package let changed: @MainActor () -> Void
}

package typealias AdministrationPresenter = @MainActor (AdministrationRequest) -> AnyView

package extension EnvironmentValues {
    @Entry var administrationPresenter: AdministrationPresenter? = nil
}

package struct AdministrationView: View {
    let request: AdministrationRequest?
    let sheet: Bool
    @Environment(\.administrationPresenter) private var present
    @Environment(\.dismiss) private var dismiss

    package init(_ place: AdministrationPlace, client: AnyObject?, project: String?, sheet: Bool = false,
                 changed: @escaping @MainActor () -> Void = {}) {
        self.sheet = sheet
        request = client.map {
            AdministrationRequest(place: place, client: ObjectIdentifier($0), project: project, sheet: sheet, changed: changed)
        }
    }

    package var body: some View {
        VStack(alignment: .leading) {
            if let request, let present {
                present(request)
            } else {
                ContentUnavailableView("Connection unavailable", systemImage: "network.slash",
                                       description: Text("Reconnect this Mac in Settings and reopen this page."))
            }
            if sheet { Button("Done") { dismiss() }.keyboardShortcut(.cancelAction) }
        }
        .frame(minWidth: 560, minHeight: 440)
    }
}
