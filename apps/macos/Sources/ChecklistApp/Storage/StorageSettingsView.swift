public struct StorageProject: Identifiable, Hashable, Sendable {
    public let id: String
    public let name: String
    public let archived: Bool

    public init(id: String, name: String, archived: Bool = false) {
        self.id = id; self.name = name; self.archived = archived
    }
}

public enum StorageLink: Codable, Hashable, Sendable {
    case ticket(project: String, id: String)
    case request(project: String, id: String)
    case note(project: String, ticket: String, id: String)
    case delivery(DeliveryAlertAddress)
    case ownerInbox(project: String, kind: String, id: String)
    /// One request, and the review that it belonged to when the alert was made.
    case needsYou(project: String, request: String, review: String?)
    case settingsStorage
    case settingsIntegrations
}
