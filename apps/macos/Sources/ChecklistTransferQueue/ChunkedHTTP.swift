import Foundation
import os
import Security

package struct ChunkedHTTPErrors: Sendable {
    package let mapTransport: @Sendable (any Error) -> any Error
    package let invalidResponse: any Error
    package let offline: any Error
    package let responseTooLarge: any Error

    package init(
        mapTransport: @escaping @Sendable (any Error) -> any Error,
        invalidResponse: any Error,
        offline: any Error,
        responseTooLarge: any Error
    ) {
        self.mapTransport = mapTransport
        self.invalidResponse = invalidResponse
        self.offline = offline
        self.responseTooLarge = responseTooLarge
    }
}

package final class SessionPolicy: NSObject, URLSessionDataDelegate, Sendable {
    private struct State {
        var closed = false
        var receivers: [Int: (task: URLSessionDataTask, receiver: any HTTPChunkReceiver)] = [:]
    }

    package let testRoots: [Data]
    private let state = OSAllocatedUnfairLock(initialState: State())

    package init(testRoots: [Data]) { self.testRoots = testRoots }

    package func register(_ receiver: any HTTPChunkReceiver, for task: URLSessionDataTask) -> Bool {
        state.withLock { state in
            guard !state.closed else { return false }
            state.receivers[task.taskIdentifier] = (task, receiver)
            return true
        }
    }

    package func close() {
        let tasks = state.withLock { state -> [URLSessionDataTask] in
            state.closed = true
            return state.receivers.values.map(\.task)
        }
        tasks.forEach { $0.cancel() }
    }

    /// Runs before the request leaves.
    package func urlSession(_ session: URLSession, didCreateTask task: URLSessionTask) {
        if state.withLock({ $0.closed }) { task.cancel() }
    }

    package func urlSession(
        _ session: URLSession, dataTask: URLSessionDataTask, didReceive response: URLResponse,
        completionHandler: @escaping @Sendable (URLSession.ResponseDisposition) -> Void
    ) {
        guard let receiver = state.withLock({ $0.receivers[dataTask.taskIdentifier]?.receiver }) else {
            completionHandler(.cancel); return
        }
        completionHandler(receiver.receiveResponse(response))
    }

    package func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        state.withLock { $0.receivers[dataTask.taskIdentifier]?.receiver }?.receiveData(data)
    }

    package func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: (any Error)?) {
        let receiver = state.withLock { $0.receivers.removeValue(forKey: task.taskIdentifier)?.receiver }
        receiver?.complete(error)
    }

    package func urlSession(
        _ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest, completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) { completionHandler(nil) }

    package func urlSession(
        _ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) { evaluate(challenge, completionHandler: completionHandler) }

    package func urlSession(
        _ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) { evaluate(challenge, completionHandler: completionHandler) }

    private func evaluate(
        _ challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust else {
            completionHandler(.rejectProtectionSpace, nil); return
        }
        guard !testRoots.isEmpty, let trust = challenge.protectionSpace.serverTrust else {
            completionHandler(.performDefaultHandling, nil); return
        }
        let roots = testRoots.compactMap { SecCertificateCreateWithData(nil, $0 as CFData) }
        guard roots.count == testRoots.count,
              SecTrustSetAnchorCertificates(trust, roots as CFArray) == errSecSuccess,
              SecTrustSetAnchorCertificatesOnly(trust, true) == errSecSuccess,
              SecTrustEvaluateWithError(trust, nil) else {
            // Mock roots are private to this session and never added to the system trust store.
            completionHandler(.performDefaultHandling, nil); return
        }
        completionHandler(.useCredential, URLCredential(trust: trust))
    }
}

package protocol HTTPChunkReceiver: AnyObject, Sendable {
    func receiveResponse(_ response: URLResponse) -> URLSession.ResponseDisposition
    func receiveData(_ data: Data)
    func complete(_ error: (any Error)?)
}

package struct HTTPStreamHandle: Sendable {
    package let stream: AsyncThrowingStream<Data, any Error>
    package let response: HTTPURLResponse
    package let cancel: @Sendable () -> Void

    package init(stream: AsyncThrowingStream<Data, any Error>, response: HTTPURLResponse, cancel: @escaping @Sendable () -> Void) {
        (self.stream, self.response, self.cancel) = (stream, response, cancel)
    }
}

package struct HTTPBufferedHandlers<Result: Sendable>: Sendable {
    package let validateResponse: @Sendable (URLResponse) throws -> HTTPURLResponse
    package let onResponse: @Sendable (HTTPURLResponse) throws -> Void
    package let onChunk: @Sendable (Data) throws -> Void
    package let finish: @Sendable (HTTPURLResponse) throws -> Result

    package init(
        validateResponse: @escaping @Sendable (URLResponse) throws -> HTTPURLResponse,
        onResponse: @escaping @Sendable (HTTPURLResponse) throws -> Void,
        onChunk: @escaping @Sendable (Data) throws -> Void,
        finish: @escaping @Sendable (HTTPURLResponse) throws -> Result
    ) {
        (self.validateResponse, self.onResponse, self.onChunk, self.finish) = (validateResponse, onResponse, onChunk, finish)
    }
}

package final class BufferedHTTPReceiver<Result: Sendable>: HTTPChunkReceiver, @unchecked Sendable {
    private struct State {
        var continuation: CheckedContinuation<Result, any Error>?
        var response: HTTPURLResponse?
        var error: (any Error)?
        var completed: Swift.Result<Result, any Error>?
    }

    private let handlers: HTTPBufferedHandlers<Result>
    private let errors: ChunkedHTTPErrors
    private let cancelTask: @Sendable () -> Void
    private let state = OSAllocatedUnfairLock(initialState: State())

    package init(handlers: HTTPBufferedHandlers<Result>, errors: ChunkedHTTPErrors, cancelTask: @escaping @Sendable () -> Void) {
        (self.handlers, self.errors, self.cancelTask) = (handlers, errors, cancelTask)
    }

    package func attach(_ continuation: CheckedContinuation<Result, any Error>) {
        let ready: Swift.Result<Result, any Error>? = state.withLock { state in
            if let completed = state.completed { return completed }
            state.continuation = continuation
            return nil
        }
        if let ready { continuation.resume(with: ready) }
    }

    package func receiveResponse(_ response: URLResponse) -> URLSession.ResponseDisposition {
        do {
            let http = try handlers.validateResponse(response)
            try handlers.onResponse(http)
            state.withLock { $0.response = http }
            return .allow
        } catch {
            state.withLock { if $0.error == nil { $0.error = error } }
            return .cancel
        }
    }

    package func receiveData(_ data: Data) {
        guard !data.isEmpty, state.withLock({ $0.error == nil }) else { return }
        do { try handlers.onChunk(data) }
        catch { state.withLock { if $0.error == nil { $0.error = error } }; cancelTask() }
    }

    package func complete(_ error: (any Error)?) {
        let outcome = resolveOutcome(error)
        let pending: CheckedContinuation<Result, any Error>? = state.withLock { state in
            state.completed = outcome
            let cont = state.continuation; state.continuation = nil
            return cont
        }
        pending?.resume(with: outcome)
    }

    private func resolveOutcome(_ transportError: (any Error)?) -> Swift.Result<Result, any Error> {
        let snapshot = state.withLock { ($0.error, $0.response) }
        if let recorded = snapshot.0 { return .failure(recorded) }
        if let transportError { return .failure(errors.mapTransport(transportError)) }
        guard let response = snapshot.1 else { return .failure(errors.invalidResponse) }
        return Swift.Result { try handlers.finish(response) }
    }
}

package final class StreamHTTPReceiver: HTTPChunkReceiver, @unchecked Sendable {
    private struct State {
        var responseContinuation: CheckedContinuation<HTTPURLResponse, any Error>?
        var responseOutcome: Swift.Result<HTTPURLResponse, any Error>?
        var error: (any Error)?
    }

    private let validateResponse: @Sendable (URLResponse) throws -> HTTPURLResponse
    private let errors: ChunkedHTTPErrors
    private let streamContinuation: AsyncThrowingStream<Data, any Error>.Continuation
    private let state = OSAllocatedUnfairLock(initialState: State())

    package init(
        validateResponse: @escaping @Sendable (URLResponse) throws -> HTTPURLResponse,
        errors: ChunkedHTTPErrors,
        streamContinuation: AsyncThrowingStream<Data, any Error>.Continuation
    ) {
        (self.validateResponse, self.errors, self.streamContinuation) = (validateResponse, errors, streamContinuation)
    }

    package func attachResponse(_ continuation: CheckedContinuation<HTTPURLResponse, any Error>) {
        let ready: Swift.Result<HTTPURLResponse, any Error>? = state.withLock { state in
            if let outcome = state.responseOutcome { return outcome }
            state.responseContinuation = continuation
            return nil
        }
        if let ready { continuation.resume(with: ready) }
    }

    package func receiveResponse(_ response: URLResponse) -> URLSession.ResponseDisposition {
        do { settleResponse(.success(try validateResponse(response))); return .allow }
        catch { state.withLock { if $0.error == nil { $0.error = error } }; return .cancel }
    }

    package func receiveData(_ data: Data) {
        guard !data.isEmpty, state.withLock({ $0.error == nil }) else { return }
        streamContinuation.yield(data)
    }

    package func complete(_ error: (any Error)?) {
        let recorded = state.withLock { $0.error }
        let finalError = recorded ?? error.map(errors.mapTransport)
        settleResponse(.failure(finalError ?? errors.offline))
        streamContinuation.finish(throwing: finalError)
    }

    private func settleResponse(_ outcome: Swift.Result<HTTPURLResponse, any Error>) {
        let pending: CheckedContinuation<HTTPURLResponse, any Error>? = state.withLock { state in
            guard state.responseOutcome == nil else { return nil }
            state.responseOutcome = outcome
            let cont = state.responseContinuation; state.responseContinuation = nil
            return cont
        }
        pending?.resume(with: outcome)
    }
}

package final class ExchangeAccumulator: @unchecked Sendable {
    package let limit: Int?
    private let tooLarge: any Error
    package var body = Data()

    package init(limit: Int?, tooLarge: any Error) { (self.limit, self.tooLarge) = (limit, tooLarge) }

    package func prepare(expectedLength: Int64) throws {
        if let limit, expectedLength > Int64(limit) { throw tooLarge }
        if expectedLength > 0 { body.reserveCapacity(Int(min(expectedLength, Int64(limit ?? 8 * 1024 * 1024)))) }
    }

    package func append(_ chunk: Data) throws {
        if let limit, body.count + chunk.count > limit { throw tooLarge }
        body.append(chunk)
    }
}

package final class UploadReplyCounter: @unchecked Sendable {
    package let limit: Int
    private let tooLarge: any Error
    package var received = 0

    package init(limit: Int, tooLarge: any Error) { (self.limit, self.tooLarge) = (limit, tooLarge) }

    package func add(_ chunk: Data) throws {
        received += chunk.count
        guard received <= limit else { throw tooLarge }
    }
}
