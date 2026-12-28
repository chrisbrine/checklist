import SwiftUI

/// Native destinations only. A web page cannot choose the project, session or presentation here.
package enum AdministrationPlace: Hashable, Sendable {
    case settings
    case storage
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

package typealias AdministrationPresenter = @MainActor (AdministrationRequest, AnyView) -> AnyView

package extension EnvironmentValues {
    @Entry var administrationPresenter: AdministrationPresenter? = nil
}

private struct AdministrationModifier: ViewModifier {
    let request: AdministrationRequest?
    @Environment(\.administrationPresenter) private var present

    func body(content: Content) -> some View {
        if let request, let present {
            present(request, AnyView(content))
        } else {
            content
        }
    }
}

package extension View {
    func administration(_ place: AdministrationPlace, client: AnyObject?, project: String?, sheet: Bool = false,
                        changed: @escaping @MainActor () -> Void = {}) -> some View {
        modifier(AdministrationModifier(request: client.map {
            AdministrationRequest(place: place, client: ObjectIdentifier($0), project: project, sheet: sheet, changed: changed)
        }))
    }
}
