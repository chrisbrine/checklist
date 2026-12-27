import ChecklistProjectSettings
import ChecklistWatchCore
import SwiftUI

package struct RemoteProjectIcon: View {
    let project: WatchRow
    var reader: ProjectIconReader?

    package init(project: WatchRow, reader: ProjectIconReader? = nil) {
        self.project = project
        self.reader = reader
    }

    package var body: some View {
        ProjectIconView(project: project.value, reader: reader)
    }
}
