/// The stable owner login or organization slug is also the first part of a scope's canonical ID.
public struct IntegrationOrganization: Decodable, Equatable, Identifiable, Sendable {
    public let id: String, displayName: String
    enum CodingKeys: String, CodingKey { case id, displayName = "display_name" }

    public init(id: String, displayName: String) {
        self.id = id
        self.displayName = displayName
    }
}

public struct IntegrationOrganizationsPage: Decodable, Equatable, Sendable {
    public let connectionID: String, providerID: String, organizations: [IntegrationOrganization]
    public let hasMore: Bool, nextCursor: String?

    enum CodingKeys: String, CodingKey {
        case organizations, connectionID = "connection_id", providerID = "provider_id"
        case hasMore = "has_more", nextCursor = "next_cursor"
    }

    public init(connectionID: String, providerID: String, organizations: [IntegrationOrganization] = [],
                hasMore: Bool = false, nextCursor: String? = nil) {
        self.connectionID = connectionID
        self.providerID = providerID
        self.organizations = organizations
        self.hasMore = hasMore
        self.nextCursor = nextCursor
    }
}
