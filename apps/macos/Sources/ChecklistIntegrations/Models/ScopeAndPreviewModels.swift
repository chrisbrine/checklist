import CryptoKit
import Darwin
import Foundation

public struct IntegrationScopeEntry: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { "\(host)::\(canonicalID)" }
    public var canonicalID: String, displayName: String, visibility: ExternalVisibility = .private
    public var host = "", linkedProjectID: String?, linkedProjectName: String?
    enum CodingKeys: String, CodingKey {
        case visibility, host, canonicalID = "canonical_id", displayName = "display_name"
        case linkedProjectID = "linked_project_id", linkedProjectName = "linked_project_name"
    }
    public init(canonicalID: String, displayName: String, visibility: ExternalVisibility = .private) {
        self.canonicalID = canonicalID; self.displayName = displayName; self.visibility = visibility
    }
    public var isAlreadyLinked: Bool { linkedProjectID != nil || linkedProjectName != nil }
}

/// Decodes server `ScopeSuggestion` (`canonical_id`, `display_name`, `reason`, `remote_name`) + optional link fields.
public struct IntegrationSuggestion: Decodable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { "\(connectionID ?? "")::\(scopeCanonicalID)::\(projectID ?? "")" }
    public var scopeCanonicalID: String, scopeDisplay: String, reason: String
    public var remoteName: String?, connectionID: String?, providerID: String?
    public var projectID: String?, projectName: String?, visibility: ExternalVisibility = .unknown
    public var linkedProjectID: String?, linkedProjectName: String?

    enum CodingKeys: String, CodingKey {
        case reason, visibility, canonicalID = "canonical_id", scopeCanonicalID = "scope_canonical_id"
        case displayName = "display_name", scopeDisplay = "scope_display", remoteName = "remote_name"
        case connectionID = "connection_id", providerID = "provider_id"
        case projectID = "project_id", projectName = "project_name"
        case linkedProjectID = "linked_project_id", linkedProjectName = "linked_project_name"
    }

    public var isAlreadyLinked: Bool { linkedProjectID != nil || linkedProjectName != nil }

    public init(scope: String, reason: String, connectionID: String? = nil, projectID: String? = nil, projectName: String? = nil) {
        self.scopeCanonicalID = scope; self.scopeDisplay = scope; self.reason = reason
        self.connectionID = connectionID; self.projectID = projectID; self.projectName = projectName
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        scopeCanonicalID = try c.decodeIfPresent(String.self, forKey: .canonicalID) ?? c.decode(String.self, forKey: .scopeCanonicalID)
        scopeDisplay = try c.decodeIfPresent(String.self, forKey: .displayName) ?? c.decodeIfPresent(String.self, forKey: .scopeDisplay) ?? scopeCanonicalID
        reason = c.str(.reason); remoteName = try c.decodeIfPresent(String.self, forKey: .remoteName)
        projectID = try c.decodeIfPresent(String.self, forKey: .projectID); projectName = try c.decodeIfPresent(String.self, forKey: .projectName)
        connectionID = try c.decodeIfPresent(String.self, forKey: .connectionID); providerID = try c.decodeIfPresent(String.self, forKey: .providerID)
        visibility = try c.decodeIfPresent(ExternalVisibility.self, forKey: .visibility) ?? .unknown
        linkedProjectID = try c.decodeIfPresent(String.self, forKey: .linkedProjectID); linkedProjectName = try c.decodeIfPresent(String.self, forKey: .linkedProjectName)
    }
}

public struct IntegrationScopesPage: Decodable, Equatable, Hashable, Sendable {
    public var scopes: [IntegrationScopeEntry] = [], suggestions: [IntegrationSuggestion] = []
    public var nextCursor: String?, hasMore = false, connectionID: String?, providerID: String?

    enum CodingKeys: String, CodingKey {
        case scopes, suggestions, nextCursor = "next_cursor", hasMore = "has_more"
        case connectionID = "connection_id", providerID = "provider_id"
    }

    public init(scopes: [IntegrationScopeEntry] = [], suggestions: [IntegrationSuggestion] = [], nextCursor: String? = nil) {
        self.scopes = scopes; self.suggestions = suggestions; self.nextCursor = nextCursor
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        scopes = try c.decodeIfPresent([IntegrationScopeEntry].self, forKey: .scopes) ?? []
        suggestions = try c.decodeIfPresent([IntegrationSuggestion].self, forKey: .suggestions) ?? []
        nextCursor = try c.decodeIfPresent(String.self, forKey: .nextCursor); hasMore = c.bool(.hasMore)
        connectionID = try c.decodeIfPresent(String.self, forKey: .connectionID)
        providerID = try c.decodeIfPresent(String.self, forKey: .providerID)
    }
}

public struct IntegrationLinkPreview: Codable, Equatable, Hashable, Sendable {
    public var matchingCount: Int, isLowerBound = false, alreadyImported = 0, perRunCap = 25
    enum CodingKeys: String, CodingKey {
        case matchingCount = "matching_count", isLowerBound = "is_lower_bound"
        case alreadyImported = "already_imported", perRunCap = "per_run_cap"
    }
    public init(matchingCount: Int, isLowerBound: Bool = false, alreadyImported: Int = 0, perRunCap: Int = 25) {
        self.matchingCount = matchingCount; self.isLowerBound = isLowerBound
        self.alreadyImported = alreadyImported; self.perRunCap = perRunCap
    }
}

public struct SaveIntegrationSettingsResponse: Codable, Equatable, Hashable, Sendable {
    public var intervalHours: Double?, settingsRevision: Int64
    enum CodingKeys: String, CodingKey { case intervalHours = "integration_check_interval_hours", settingsRevision = "settings_revision" }
    public init(intervalHours: Double?, settingsRevision: Int64) { self.intervalHours = intervalHours; self.settingsRevision = settingsRevision }
}

public struct IntegrationCheckStartResponse: Codable, Equatable, Hashable, Sendable {
    public var operationID: String, runID: String, joined: Bool
    enum CodingKeys: String, CodingKey { case operationID = "operation_id", runID = "run_id", joined }
    public init(operationID: String, runID: String, joined: Bool) { self.operationID = operationID; self.runID = runID; self.joined = joined }
}

public struct IntegrationEpicSummary: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, name: String
    public init(id: String, name: String) { self.id = id; self.name = name }
}

public enum IntegrationGitConfig {
    /// Reads `<workspace>/.git/config` (or worktree `gitdir:` config) into `"<name>=<url>"` remote entries.
    public static func readRemotes(workspacePath: String?) -> [String] {
        guard let root = workspacePath, !root.isEmpty,
              let configPath = gitConfigPath(for: URL(fileURLWithPath: root)),
              let text = try? String(contentsOfFile: configPath, encoding: .utf8) else { return [] }
        return parseRemotes(from: text)
    }

    public static func parseRemotes(from text: String) -> [String] {
        var current: String?; var results: [String] = []
        for raw in text.split(whereSeparator: \.isNewline) {
            let line = raw.trimmingCharacters(in: .whitespaces)
            if line.hasPrefix("[") { current = remoteHeaderName(line); continue }
            guard let name = current, let eq = line.firstIndex(of: "=") else { continue }
            let key = line[..<eq].trimmingCharacters(in: .whitespaces).lowercased()
            let val = line[line.index(after: eq)...].trimmingCharacters(in: .whitespaces)
            if key == "url", let clean = sanitizeRemoteURL(val) { results.append("\(name)=\(clean)") }
        }
        return results
    }

    /// Strips any embedded userinfo, passwords, query strings, or fragments from a Git remote URL.
    public static func sanitizeRemoteURL(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains(where: \.isNewline) else { return nil }
        guard trimmed.contains("://") else { return sanitizeSCPRemote(trimmed) }
        guard var comps = URLComponents(string: trimmed), let host = comps.host, !host.isEmpty else { return nil }
        comps.user = nil; comps.password = nil; comps.query = nil; comps.fragment = nil
        guard let clean = comps.url?.absoluteString, !clean.contains("@") else { return nil }
        return clean
    }

    private static func sanitizeSCPRemote(_ raw: String) -> String? {
        let noUser = raw.split(separator: "@", maxSplits: 1).last.map(String.init) ?? raw
        guard let colon = noUser.firstIndex(of: ":") else { return nil }
        let host = String(noUser[..<colon])
        let rawPath = String(noUser[noUser.index(after: colon)...])
        let trimmedPath = rawPath.split(whereSeparator: { $0 == "?" || $0 == "#" }).first.map(String.init) ?? ""
        let path = trimmedPath.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard !host.isEmpty, !path.isEmpty, !host.contains("/"), !host.contains("?"), !host.contains("#"),
              !path.contains("@"), !path.contains(where: \.isWhitespace) else { return nil }
        return "https://\(host)/\(path)"
    }

    public static func workspaceFingerprint(rootRef: String, device: UInt64, inode: UInt64) -> String {
        let jcs = "[\"checklist-cli-workspace-v1\",\"\(rootRef)\",\"\(device)\",\"\(inode)\"]"
        return SHA256.hash(data: Data(jcs.utf8)).map { String(format: "%02x", $0) }.joined()
    }
    public static func defaultWorkspaceSearchRoots() -> [URL] {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return ["Developer", "Projects", "Code", "src", "Work", "Documents"].map { home.appendingPathComponent($0) } + [home, URL(fileURLWithPath: "/workspaces")]
    }
    /// Locates the local directory whose `(st_dev, st_ino)` matches `rootFingerprint` and returns its sanitized `.git/config` remotes.
    public static func readVerifiedWorkspaceRemotes(rootRef: String, rootFingerprint: String, searchRoots: [URL]? = nil) -> [String] {
        guard isValidRootRef(rootRef), isValidFingerprint(rootFingerprint) else { return [] }
        var visited: Set<DirectoryIdentity> = []; var budget = 512
        for root in (searchRoots ?? defaultWorkspaceSearchRoots()) where budget > 0 {
            if let hit = matchDirectory(root, rootRef: rootRef, target: rootFingerprint, visited: &visited, budget: &budget) { return readRemotes(workspacePath: hit.path) }
            for child in immediateDirectories(of: root) where budget > 0 {
                if let hit = matchDirectory(child, rootRef: rootRef, target: rootFingerprint, visited: &visited, budget: &budget) { return readRemotes(workspacePath: hit.path) }
            }
        }
        return []
    }
    private struct DirectoryIdentity: Hashable { let device: UInt64, inode: UInt64 }
    private static func matchDirectory(_ url: URL, rootRef: String, target: String, visited: inout Set<DirectoryIdentity>, budget: inout Int) -> URL? {
        budget -= 1
        guard let id = directoryIdentity(path: url.path), visited.insert(id).inserted else { return nil }
        return workspaceFingerprint(rootRef: rootRef, device: id.device, inode: id.inode) == target ? url : nil
    }
    private static func directoryIdentity(path: String) -> DirectoryIdentity? {
        let fd = Darwin.open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)
        guard fd >= 0 else { return nil }; defer { Darwin.close(fd) }
        var st = stat(); guard fstat(fd, &st) == 0 else { return nil }
        return DirectoryIdentity(device: UInt64(bitPattern: Int64(st.st_dev)), inode: UInt64(st.st_ino))
    }
    private static func immediateDirectories(of root: URL) -> [URL] {
        let keys: [URLResourceKey] = [.isDirectoryKey, .isSymbolicLinkKey]
        guard let entries = try? FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: keys, options: [.skipsHiddenFiles, .skipsPackageDescendants]) else { return [] }
        return entries.filter { let v = try? $0.resourceValues(forKeys: Set(keys)); return v?.isDirectory == true && v?.isSymbolicLink != true }
    }
    private static func isValidRootRef(_ value: String) -> Bool { value.utf8.count == 36 && UUID(uuidString: value)?.uuidString.lowercased() == value }
    private static func isValidFingerprint(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy { ($0 >= 48 && $0 <= 57) || ($0 >= 97 && $0 <= 102) }
    }

    private static func remoteHeaderName(_ line: String) -> String? {
        guard line.lowercased().hasPrefix("[remote \""), let end = line.lastIndex(of: "\"") else { return nil }
        let start = line.index(line.startIndex, offsetBy: 9)
        return start < end ? String(line[start..<end]) : nil
    }

    private static func gitConfigPath(for root: URL) -> String? {
        let dotGit = root.appendingPathComponent(".git")
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: dotGit.path, isDirectory: &isDir) else { return nil }
        if isDir.boolValue { return dotGit.appendingPathComponent("config").path }
        guard let ptr = try? String(contentsOf: dotGit, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines),
              ptr.lowercased().hasPrefix("gitdir:") else { return nil }
        let rel = ptr.dropFirst(7).trimmingCharacters(in: .whitespaces)
        return URL(fileURLWithPath: rel, relativeTo: root).standardizedFileURL.appendingPathComponent("config").path
    }
}

public struct IntegrationProjectSummary: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, name: String, archived = false, epics: [IntegrationEpicSummary] = []
    public var gitRemotes: [String] = []
    public init(id: String, name: String, archived: Bool = false, epics: [IntegrationEpicSummary] = []) {
        self.id = id; self.name = name; self.archived = archived; self.epics = epics
    }
}

public struct IntegrationsOverviewPayload: Decodable, Equatable, Hashable, Sendable {
    public var connections: [IntegrationConnection] = [], links: [IntegrationLink] = []
    enum CodingKeys: String, CodingKey { case connections, links }
    public init(connections: [IntegrationConnection] = [], links: [IntegrationLink] = []) {
        self.connections = connections; self.links = links
    }
    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        connections = try c.decodeIfPresent([IntegrationConnection].self, forKey: .connections) ?? []
        links = try c.decodeIfPresent([IntegrationLink].self, forKey: .links) ?? []
    }
}
