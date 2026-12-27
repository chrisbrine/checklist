import ChecklistSharedWeb
import Foundation
import Observation

/// Per-page, per-window Shared|Native switches for the four CL-865 workspace pages.
/// Every switch defaults to Native (`shared == false`) so Native remains the initial experience.
@MainActor @Observable
package final class WorkspacePagePreferences {
    package let agents: PagePreference
    package let activity: PagePreference
    package let overview: PagePreference
    package let projectInfo: PagePreference

    package init(window: UUID?, defaults: UserDefaults) {
        agents = PagePreference(window: window, defaults: defaults, page: "agents")
        activity = PagePreference(window: window, defaults: defaults, page: "activity")
        overview = PagePreference(window: window, defaults: defaults, page: "overview")
        projectInfo = PagePreference(window: window, defaults: defaults, page: "project_info")
    }

    /// Clear transient kept places across all four workspace pages (e.g. on revocation).
    package func leaveAll() {
        agents.leave()
        activity.leave()
        overview.leave()
        projectInfo.leave()
    }
}
