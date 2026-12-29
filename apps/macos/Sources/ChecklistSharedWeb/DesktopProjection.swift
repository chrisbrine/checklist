import ChecklistTransport
import Foundation

/// Keep service continuations local. Even within one view, a continuation for
/// directions cannot stand in for tickets, or for another list, filter or scope.
struct DesktopProjection {
    private struct Continuation {
        let scope: Data
        let cursor: String
        let epoch: Int
    }
    private let fields: Set<String>
    private let cursorNames: [String: String]
    private var cursors: [String: Continuation] = [:]
    private var issued: [String] = []
    private let leftOut: @Sendable (String) -> Void

    /// `leftOut` hears the name of a field that the surface does not list, and never its value.
    init(fields: Set<String>, cursorNames: [String: String], leftOut: @escaping @Sendable (String) -> Void = PageLog.leftOut) {
        (self.fields, self.cursorNames, self.leftOut) = (fields, cursorNames, leftOut)
    }

    static func scope(_ path: [String], _ args: [URLQueryItem], _ name: String, paging: Set<String> = ["cursor"]) throws -> Data {
        let parameters = args.filter { !paging.contains($0.name) }
            .sorted { $0.name < $1.name }.flatMap { [$0.name, $0.value ?? ""] }
        return try JSONEncoder().encode([path, parameters, [name]])
    }

    private func binding(_ path: [String], _ args: [URLQueryItem], _ name: String) throws -> Data {
        try Self.scope(path, args, name, paging: Set(cursorNames.values))
    }

    func resolve(_ route: NativeProjection.Route, epoch: Int) throws -> [URLQueryItem] {
        try route.arguments.map { argument in
            guard cursorNames.values.contains(argument.name) else { return argument }
            guard let key = argument.value, let entry = cursors[key], entry.epoch == epoch else {
                // The page may outlive a cached continuation. Restart that list
                // through the same 409 response as an expired service cursor.
                throw ClientError.refused(status: 409, code: "CURSOR_RESET")
            }
            // Another list cannot use it. The service never sees such an address.
            guard try entry.scope == binding(route.path, route.arguments, argument.name) else {
                PageLog.refused(route)
                throw NativeProjection.invalid
            }
            return URLQueryItem(name: argument.name, value: entry.cursor)
        }
    }

    /// `owners`: the projects whose rows this reply may hold. `fields`: the names of this answer alone.
    mutating func project(_ data: Data, query: ProjectionQuery, owners: Set<OpaqueID>, epoch: Int,
                          fields: Set<String>? = nil) throws -> WatchValue {
        let value = try JSONDecoder().decode(WatchValue.self, from: data)["data"]
        guard case .object = value else { throw PageRefusal() }
        var masks: [String: Continuation] = [:]
        let result = try checked(value, path: [], fields ?? self.fields) { name, child in
            guard name != "project_id" || child == .null || owners.contains(child.string.opaqueID ?? .init("")) else {
                // A project that just began is not in the scope yet. The page reads again with the next scope.
                throw query.projectID == nil ? WatchIssue.changed : .denied
            }
            guard let parameter = cursorNames[name], let cursor = child.string else { return child }
            let scope = try binding(query.path, query.arguments, parameter)
            let key = (Data((query.scopeGeneration ?? "").utf8) + scope + Data("\(epoch)\n\(cursor)".utf8)).sha256
            masks[key] = Continuation(scope: scope, cursor: cursor, epoch: epoch)
            return .string(key)
        }
        masks.forEach { remember($0.key, $0.value) }
        return result
    }

    /// A name is listed alone, with the record that holds it, or with that and the one above, such as `needs_pickup.rows.title`.
    private static func lists(_ fields: Set<String>, _ name: String, in path: [String]) -> Bool {
        let parent = path.last ?? "", above = path.dropLast().last ?? ""
        return fields.contains(name) || fields.contains(parent + "." + name) || fields.contains(above + "." + parent + "." + name)
    }

    /// Only a listed name reaches the page. Any other is left out with all below it: a newer server may send more, and
    /// that must not end a page.
    private func checked(_ value: WatchValue, path: [String], _ fields: Set<String>,
                         _ leaf: (String, WatchValue) throws -> WatchValue) throws -> WatchValue {
        switch value {
        case .object(let members):
            var result: [String: WatchValue] = [:]
            for (name, child) in members {
                guard Self.lists(fields, name, in: path) else {
                    leftOut(name)
                    continue
                }
                result[name] = try leaf(name, checked(child, path: path + [name], fields, leaf))
            }
            return .object(result)
        case .array(let list): return try .array(list.map { try checked($0, path: path, fields, leaf) })
        default: return value
        }
    }

    private mutating func remember(_ key: String, _ entry: Continuation) {
        if cursors[key] == nil {
            if issued.count == 512 { cursors[issued.removeFirst()] = nil }
            issued.append(key)
        }
        cursors[key] = entry
    }
}
