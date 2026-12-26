import ChecklistTransport

/// Where the owner is on the shared page, in the page's own words. A dropped connection closes the page, and the
/// one that the window builds afterwards gets this note back. The app never reads it: it grants nothing, and the new
/// page reads every record again. The note stays in memory, for one project of one connection.
@MainActor
final class KeptPlace {
    /// The longest note in UTF-8 bytes (`noteBytes` of the page).
    nonisolated static let limit = 8_000

    private weak var client: ChecklistClient?
    private var project: OpaqueID?
    private var note: String?

    func keep(_ note: String, project: String, client: ChecklistClient) {
        (self.note, self.project, self.client) = (note, project.opaqueID, client)
    }

    func note(project: String, client: ChecklistClient) -> String {
        guard self.client === client, self.project == project.opaqueID else { return "" }
        return note ?? ""
    }

    func forget() { (note, project, client) = (nil, nil, nil) }
}
