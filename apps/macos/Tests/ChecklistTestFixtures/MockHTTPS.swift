import CryptoKit
import Foundation
import Network
import Security
@testable import ChecklistTransport

private struct FixtureFailure: Error { let step: String }

private final class IdentityBox: @unchecked Sendable {
    private let lock = NSLock()
    let primary: sec_identity_t
    private var alternate: sec_identity_t?
    private var useAlternate = false
    init(_ primary: sec_identity_t) { self.primary = primary }
    var current: sec_identity_t { lock.withLock { (useAlternate ? alternate : nil) ?? primary } }
    func useSecond(_ on: Bool, make: () throws -> sec_identity_t) throws {
        if on, lock.withLock({ alternate == nil }) { let second = try make(); lock.withLock { alternate = second } }
        lock.withLock { useAlternate = on }
    }
}

public final class LoopbackHTTPS: @unchecked Sendable {
    public let certificate: Data
    private let identities: IdentityBox
    private let listener: NWListener
    private let proxy: NWListener
    private let queue = DispatchQueue(label: "ChecklistTransportTests.HTTPS")
    private var connections: [UUID: NWConnection] = [:]
    private var handler: @Sendable (Request, Reply) -> Void = { _, reply in reply.json(404, [:]) }
    private var received: [Request] = []
    private var cutsHandshakes = false

    public struct Request: Sendable {
        public let method: String
        public let path: String
        public let query: String?
        public let headers: [String: String]
        public let body: Data

        public var fields: [String: Any] {
            (try? JSONSerialization.jsonObject(with: body)) as? [String: Any] ?? [:]
        }
    }

    public struct Reply: Sendable {
        public let connection: NWConnection

        public func json(_ fields: [String: Any], headers: [String: String] = [:]) {
            json(200, fields, headers: headers)
        }

        public func json(_ status: Int, _ fields: [String: Any], headers: [String: String] = [:]) {
            send(status, bytes: (try? JSONSerialization.data(withJSONObject: fields)) ?? Data(),
                 headers: headers.merging(["Content-Type": "application/json"]) { old, _ in old })
        }

        public func send(_ status: Int, bytes: Data = Data(), headers: [String: String] = [:]) {
            start(status, headers: headers.merging([
                "Content-Length": String(bytes.count), "Connection": "close",
            ]) { old, _ in old })
            write(bytes)
            end()
        }

        public func start(_ status: Int, headers: [String: String]) {
            let reason: String
            switch status {
            case 200: reason = "OK"
            case 206: reason = "Partial Content"
            case 304: reason = "Not Modified"
            case 307: reason = "Temporary Redirect"
            case 401: reason = "Unauthorized"
            case 403: reason = "Forbidden"
            case 404: reason = "Not Found"
            case 409: reason = "Conflict"
            default: reason = "Test"
            }
            write(Data(("HTTP/1.1 \(status) \(reason)\r\n" +
                headers.map { "\($0.key): \($0.value)\r\n" }.joined() + "\r\n").utf8))
        }

        public func stream() {
            start(200, headers: [
                "Content-Type": "text/event-stream", "Cache-Control": "no-store, no-transform",
                "Content-Encoding": "identity", "X-Accel-Buffering": "no", "Connection": "close",
            ])
        }

        public func write(_ text: String) { write(Data(text.utf8)) }

        public func write(_ bytes: Data) {
            connection.send(content: bytes, completion: .contentProcessed { _ in })
        }

        public func end() {
            // Close TLS after queued records have reached the client.
            connection.send(content: nil, contentContext: .finalMessage, isComplete: true,
                            completion: .contentProcessed { _ in connection.cancel() })
        }

        public func drop() { connection.cancel() }
    }

    public init() throws {
        let (identity, certificate) = try Self.makeIdentity()
        self.certificate = certificate
        let identities = IdentityBox(identity)
        self.identities = identities
        let tls = NWProtocolTLS.Options()
        sec_protocol_options_set_tls_tickets_enabled(tls.securityProtocolOptions, false)
        sec_protocol_options_set_tls_resumption_enabled(tls.securityProtocolOptions, false)
        sec_protocol_options_set_challenge_block(tls.securityProtocolOptions, { _, complete in
            complete(identities.current)
        }, queue)
        listener = try makeLocalListener(NWParameters(tls: tls, tcp: NWProtocolTCP.Options()))
        proxy = try makeLocalListener(.tcp)
        listener.newConnectionHandler = { [weak self] in self?.accept($0, isProxy: false) }
        proxy.newConnectionHandler = { [weak self] in self?.accept($0, isProxy: true) }
        guard waitListenersReady([listener, proxy], queue: queue) else {
            close(); throw FixtureFailure(step: "listeners failed to bind")
        }
    }

    public var directOrigin: ServerOrigin { try! ServerOrigin("https://localhost:\(listener.port!.rawValue)") }
    public var wrongName: ServerOrigin { try! ServerOrigin("https://127.0.0.1:\(listener.port!.rawValue)") }
    public var requests: [Request] { queue.sync { received } }
    /// While true, a new connection closes before the server answers its TLS handshake.
    public func cutHandshakes(_ cut: Bool) { queue.sync { cutsHandshakes = cut } }
    /// Switches new TLS handshakes on the same port to a second self-signed identity not in `certificate`.
    public func useSecondIdentity(_ on: Bool) throws { try identities.useSecond(on) { try Self.makeIdentity().0 } }

    public func route(_ handler: @escaping @Sendable (Request, Reply) -> Void) {
        queue.sync { self.handler = handler }
    }

    package func client(
        origin: ServerOrigin? = nil, useLocalProxy: Bool = false, roots: [Data]? = nil,
        storage: any PrivateStorage, device: any DeviceSigning
    ) -> ChecklistClient {
        let configuration = URLSessionConfiguration.ephemeral
        if useLocalProxy {
            let endpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: proxy.port!)
            configuration.proxyConfigurations = [ProxyConfiguration(httpCONNECTProxy: endpoint)]
        }
        return ChecklistClient(
            http: HTTPS(origin: origin ?? directOrigin, configuration: configuration, testRoots: roots ?? [certificate]),
            storage: storage, device: device
        )
    }

    public func close() {
        listener.cancel()
        proxy.cancel()
        queue.sync {
            for connection in connections.values { connection.cancel() }
            connections.removeAll()
        }
    }

    private func accept(_ connection: NWConnection, isProxy: Bool) {
        if cutsHandshakes { connection.cancel(); return }
        let id = UUID()
        connections[id] = connection
        connection.stateUpdateHandler = { [weak self] state in
            switch state {
            case .cancelled, .failed: self?.connections[id] = nil
            default: break
            }
        }
        connection.start(queue: queue)
        read(connection, buffer: Data(), isProxy: isProxy)
    }

    private func read(_ connection: NWConnection, buffer: Data, isProxy: Bool) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { [weak self] part, _, done, error in
            guard let self else { return }
            var data = buffer
            if let part { data.append(part) }
            guard error == nil, data.count <= 256 * 1024 else { connection.cancel(); return }
            if dispatchReceived(data, connection: connection, isProxy: isProxy) { return }
            if done { connection.cancel() }
            else { read(connection, buffer: data, isProxy: isProxy) }
        }
    }

    private func dispatchReceived(_ data: Data, connection: NWConnection, isProxy: Bool) -> Bool {
        guard let boundary = data.range(of: Data("\r\n\r\n".utf8)),
              let header = String(data: data[..<boundary.lowerBound], encoding: .utf8) else { return false }
        let lines = header.components(separatedBy: "\r\n")
        let first = lines[0].split(separator: " ")
        guard first.count == 3 else { connection.cancel(); return true }
        if isProxy {
            handleProxyConnect(first, initial: Data(data[boundary.upperBound...]), connection: connection)
            return true
        }
        let fields = Self.parseHeaders(lines.dropFirst())
        let length = Int(fields["content-length"] ?? "") ?? 0
        guard data.count - boundary.upperBound >= length else { return false }
        let target = first[1].split(separator: "?", maxSplits: 1, omittingEmptySubsequences: false)
        let request = Request(
            method: String(first[0]), path: String(target[0]),
            query: target.count == 2 ? String(target[1]) : nil, headers: fields,
            body: Data(data[boundary.upperBound..<(boundary.upperBound + length)])
        )
        received.append(request)
        handler(request, Reply(connection: connection))
        return true
    }

    private func handleProxyConnect(_ first: [Substring], initial: Data, connection: NWConnection) {
        let testHosts = ["checklist.nalgrove.home.arpa:8443", "checklist-objects.nalgrove.home.arpa:9443"]
        guard first[0] == "CONNECT", testHosts.contains(String(first[1])) else {
            Reply(connection: connection).send(403)
            return
        }
        tunnel(connection, initial: initial)
    }

    private static func parseHeaders(_ lines: ArraySlice<String>) -> [String: String] {
        var fields: [String: String] = [:]
        for line in lines {
            guard let separator = line.firstIndex(of: ":") else { continue }
            fields[line[..<separator].lowercased()] = line[line.index(after: separator)...]
                .trimmingCharacters(in: .whitespaces)
        }
        return fields
    }

    private func tunnel(_ downstream: NWConnection, initial: Data) {
        let upstream = NWConnection(host: "127.0.0.1", port: listener.port!, using: .tcp)
        let id = UUID()
        connections[id] = upstream
        upstream.stateUpdateHandler = { [weak self] state in
            self?.handleTunnelState(state, id: id, upstream: upstream, downstream: downstream, initial: initial)
        }
        upstream.start(queue: queue)
    }

    private func handleTunnelState(
        _ state: NWConnection.State, id: UUID, upstream: NWConnection, downstream: NWConnection, initial: Data
    ) {
        switch state {
        case .ready:
            upstream.stateUpdateHandler = { [weak self] next in
                if case .cancelled = next { self?.connections[id] = nil }
                else if case .failed = next { self?.connections[id] = nil }
            }
            Reply(connection: downstream).write("HTTP/1.1 200 Connection Established\r\n\r\n")
            if !initial.isEmpty { Reply(connection: upstream).write(initial) }
            Self.pipe(downstream, to: upstream)
            Self.pipe(upstream, to: downstream)
        case .failed, .cancelled:
            downstream.cancel()
            connections[id] = nil
        default: break
        }
    }

    private static func pipe(_ source: NWConnection, to destination: NWConnection) {
        source.receive(minimumIncompleteLength: 1, maximumLength: 64 * 1024) { data, _, done, error in
            if let data, !data.isEmpty { Reply(connection: destination).write(data) }
            if done || error != nil {
                Reply(connection: destination).end()
                source.cancel()
            } else {
                pipe(source, to: destination)
            }
        }
    }

    private static func makeIdentity() throws -> (sec_identity_t, Data) {
        for attempt in 0..<4 {
            do { return try makeLoopbackIdentityOnce() } catch { if attempt == 3 { throw error } }
        }
        throw FixtureFailure(step: "TLS identity")
    }
}

private func makeLocalListener(_ parameters: NWParameters) throws -> NWListener {
    parameters.requiredLocalEndpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: .any)
    return try NWListener(using: parameters)
}

private func waitListenersReady(_ listeners: [NWListener], queue: DispatchQueue) -> Bool {
    let semaphores = listeners.map { listener -> DispatchSemaphore in
        let ready = DispatchSemaphore(value: 0)
        listener.stateUpdateHandler = { if case .ready = $0 { ready.signal() } }
        listener.start(queue: queue)
        return ready
    }
    return semaphores.allSatisfy { $0.wait(timeout: .now() + 5) == .success }
}

private func makeLoopbackIdentityOnce() throws -> (sec_identity_t, Data) {
    let command = Process()
    command.executableURL = URL(fileURLWithPath: "/usr/bin/openssl")
    command.arguments = [
        "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-pkeyopt", "ec_param_enc:named_curve",
        "-nodes", "-keyout", "/dev/stdout", "-out", "/dev/stdout", "-days", "2",
        "-subj", "/CN=Checklist loopback fixture",
        "-addext", "subjectAltName=DNS:localhost,DNS:checklist.nalgrove.home.arpa,DNS:checklist-objects.nalgrove.home.arpa",
        "-addext", "basicConstraints=critical,CA:TRUE",
        "-addext", "keyUsage=critical,digitalSignature,keyCertSign",
        "-addext", "extendedKeyUsage=serverAuth",
    ]
    let pipe = Pipe()
    command.standardOutput = pipe
    command.standardError = FileHandle.nullDevice
    try command.run()
    let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
    command.waitUntilExit()
    let blocks = output.components(separatedBy: "-----BEGIN CERTIFICATE-----")
    guard command.terminationStatus == 0, blocks.count == 2,
          let certificateBlock = blocks[1].components(separatedBy: "-----END CERTIFICATE-----").first,
          let der = Data(base64Encoded: certificateBlock, options: .ignoreUnknownCharacters),
          let certificate = SecCertificateCreateWithData(nil, der as CFData)
    else { throw FixtureFailure(step: "certificate decode") }
    let signing = try P256.Signing.PrivateKey(pemRepresentation: blocks[0].trimmingCharacters(in: .whitespacesAndNewlines))
    let attributes: [CFString: Any] = [
        kSecAttrKeyType: kSecAttrKeyTypeECSECPrimeRandom,
        kSecAttrKeyClass: kSecAttrKeyClassPrivate,
        kSecAttrKeySizeInBits: 256,
    ]
    guard let key = SecKeyCreateWithData(signing.x963Representation as CFData, attributes as CFDictionary, nil)
    else { throw FixtureFailure(step: "private key import") }
    guard let identity = SecIdentityCreate(nil, certificate, key),
          let tls = sec_identity_create(identity) else { throw FixtureFailure(step: "TLS identity") }
    return (tls, der)
}

extension ChecklistClient {
    /// Ends the running reads of a path between the arrival of their replies and the moment that their readers see them.
    public func endAnsweredReads(of path: String, sending replies: @Sendable () -> Void, by end: @Sendable (isolated ChecklistClient) -> Void) {
        let answered = DispatchGroup()
        for read in reads where read.key.query.url.path == path { answered.enter(); Task.detached { _ = await read.value.task.result; answered.leave() } }
        replies(); _ = answered.wait(timeout: .now() + 5); end(self)
    }
}
