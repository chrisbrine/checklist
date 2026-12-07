#if canImport(ChecklistProjectSettings)
import ChecklistProjectSettings
#endif
import SwiftUI

struct RemoteProjectIcon: View {
    let project: WatchRow
    var reader: ProjectIconReader? = nil

    var body: some View {
        ProjectIconView(project: project.value, reader: reader)
    }
}
