import ChecklistOwner
import Foundation

struct IntakeFile: Sendable {
    struct Version: Equatable, Sendable {
        let device: UInt64
        let file: UInt64
        let size: Int64
        let modified: Date

        init(_ url: URL) throws {
            let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
            guard attributes[.type] as? FileAttributeType == .typeRegular,
                  let device = attributes[.systemNumber] as? NSNumber,
                  let file = attributes[.systemFileNumber] as? NSNumber,
                  let size = attributes[.size] as? NSNumber,
                  let modified = attributes[.modificationDate] as? Date else { throw IntakeFile.changed }
            self.device = device.uint64Value
            self.file = file.uint64Value
            self.size = size.int64Value
            self.modified = modified
        }
    }

    static let changed = IntakeProblem("A selected file changed or cannot be read. Choose the files again.")
    let url: URL
    let version: Version
    let digest: String
    var lastPathComponent: String { url.lastPathComponent }

    static func inspect(_ url: URL) async throws -> Self {
        let accessed = url.startAccessingSecurityScopedResource()
        defer { if accessed { url.stopAccessingSecurityScopedResource() } }
        do {
            let version = try Version(url)
            let (size, digest) = try await UploadFile.hash(url)
            guard try Version(url) == version, size == version.size else { throw changed }
            return Self(url: url, version: version, digest: digest)
        } catch is CancellationError { throw CancellationError() }
        catch { throw changed }
    }

    func checkVersion() throws {
        guard (try? Version(url)) == version else { throw Self.changed }
    }

    func verify() async throws {
        let current = try await Self.inspect(url)
        guard current.version == version, current.digest == digest else { throw Self.changed }
    }
}
