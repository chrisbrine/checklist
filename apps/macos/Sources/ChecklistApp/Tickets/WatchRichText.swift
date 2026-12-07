import ChecklistDetailFeatures
import ChecklistStyle
import SwiftUI

struct WatchRichText: View {
    let text: String
    var role: TextRole = .callout
    var showsSource = false

    var body: some View {
        if showsSource { DetailText(text, role: role) }
        else { DetailText(plain: text, role: role) }
    }
}
