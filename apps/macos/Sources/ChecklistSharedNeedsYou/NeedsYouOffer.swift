import SwiftUI

/// An action that VoiceOver asked for on the page. The app saw no event of the owner, so nothing happened yet.
package struct NeedsYouOffer: Identifiable {
    package let id = UUID()
    package let title: String
    package let action: @MainActor () -> Void
    package init(title: String, action: @escaping @MainActor () -> Void) { (self.title, self.action) = (title, action) }
}

/// The place for that action while the strip has no buttons: beside Your tickets, in a list, and for a request that can only be read.
package struct NeedsYouOfferBar: View {
    let offer: NeedsYouOffer
    let close: () -> Void
    @FocusState private var isFocused: Bool
    @AccessibilityFocusState private var isHeard: Bool

    /// `close`: the offer goes, with the press and without it.
    package init(_ offer: NeedsYouOffer, close: @escaping () -> Void) { (self.offer, self.close) = (offer, close) }

    package var body: some View {
        HStack {
            Button(offer.title) { close(); offer.action() }
                .buttonStyle(.borderedProminent).focused($isFocused).accessibilityFocused($isHeard)
            Button("Not now", action: close).keyboardShortcut(.cancelAction)
            Spacer(minLength: 0)
        }
        .padding(12)
        .onAppear { (isFocused, isHeard) = (true, true) }
    }
}
