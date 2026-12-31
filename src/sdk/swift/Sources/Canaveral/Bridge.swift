import Foundation
import Synchronization
internal import CanaveralBridge

typealias Arguments = [String: any Encodable & Sendable]

struct WireRequest: Encodable, Sendable {
    let command: String
    var handle: UInt64 = 0
    var operation: String?
    var operationID: UUID?
    var args: Arguments = [:]

    enum Key: String, CodingKey { case command, handle, operation, operationID, args }

    func encode(to encoder: any Encoder) throws {
        var request = encoder.container(keyedBy: Key.self)
        try request.encode(command, forKey: .command)
        try request.encode(handle, forKey: .handle)
        try request.encodeIfPresent(operation, forKey: .operation)
        try request.encodeIfPresent(operationID, forKey: .operationID)
        var arguments = request.nestedContainer(keyedBy: WireKey.self, forKey: .args)
        for (key, value) in args {
            try arguments.encode(value, forKey: WireKey(key))
        }
    }
}

private struct WireReply<Value: Decodable & Sendable>: Decodable {
    let result: Result<Value, CanaveralError>

    enum Key: String, CodingKey { case value, error }

    init(from decoder: any Decoder) throws {
        let reply = try decoder.container(keyedBy: Key.self)
        if let error = try reply.decodeIfPresent(CanaveralError.self, forKey: .error) {
            result = .failure(error)
        } else {
            result = .success(try reply.decode(Value.self, forKey: .value))
        }
    }
}

private typealias Completion = CheckedContinuation<Result<Data, CanaveralError>, Never>

enum Bridge {
    private static let jobs = Mutex<[UInt64: Completion]>([:])

    private static let complete: @convention(c) (UInt64, UnsafePointer<UInt8>?, Int) -> Void = { id, bytes, length in
        let completion = jobs.withLock { $0.removeValue(forKey: id) }
        guard let completion else { return }
        guard let bytes else {
            completion.resume(returning: .failure(.init(.invalidResponse)))
            return
        }
        completion.resume(returning: .success(Data(bytes: bytes, count: length)))
    }

    static func perform<Value: Decodable & Sendable>(_ request: WireRequest) async throws(CanaveralError) -> Value {
        let bytes: Data
        do {
            bytes = try WireCodec.encoder().encode(request)
        } catch {
            throw CanaveralError(.invalidRequest)
        }
        let id = cvl_mobile_id()
        let result: Result<Data, CanaveralError> = await withTaskCancellationHandler {
            await withCheckedContinuation { completion in
                jobs.withLock { pending in
                    guard !Task.isCancelled else {
                        completion.resume(returning: .failure(.init(.cancelled)))
                        return
                    }
                    pending[id] = completion
                    let started = bytes.withUnsafeBytes { bytes in
                        cvl_mobile_start(id, bytes.bindMemory(to: UInt8.self).baseAddress, bytes.count, complete)
                    }
                    if started == 0 {
                        pending[id] = nil
                        completion.resume(returning: .failure(.init(.connection)))
                    }
                }
            }
        } onCancel: {
            jobs.withLock { pending in
                if pending[id] != nil { cvl_mobile_cancel(id) }
            }
        }
        let data = try result.get()
        let reply: WireReply<Value>
        do {
            reply = try WireCodec.decoder().decode(WireReply<Value>.self, from: data)
        } catch {
            throw CanaveralError(.invalidResponse)
        }
        return try reply.result.get()
    }
}

/// Keeping this reference alive keeps the Rust object alive during an await.
final class BridgeHandle: Sendable {
    private let id: UInt64

    init(_ id: UInt64) { self.id = id }

    func perform<Value: Decodable & Sendable>(
        _ command: String,
        operation: String? = nil,
        operationID: UUID? = nil,
        args: Arguments = [:]
    ) async throws(CanaveralError) -> Value {
        defer { withExtendedLifetime(self) {} }
        return try await Bridge.perform(WireRequest(
            command: command, handle: id, operation: operation, operationID: operationID, args: args
        ))
    }

    deinit { cvl_mobile_release(id) }
}
