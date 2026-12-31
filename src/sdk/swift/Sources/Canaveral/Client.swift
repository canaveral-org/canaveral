import Foundation

public struct APIResponse<Value: Decodable & Sendable>: Decodable, CanaveralValueType {
    public let value: Value
    public let status: UInt16
    public let version: UInt64?
    public let logicalTime: Date?
    public let expiresAt: Date?
    public let remainingSeconds: UInt64?
}

public struct CanaveralError: Error, LocalizedError, Decodable, CanaveralValueType {
    public enum Kind: String, Sendable, Decodable {
        case api, uncertain, cancelled, certificate, connection, invalidRequest, invalidResponse
    }

    public let kind: Kind
    public let code: ErrorCode?
    public let status: UInt16?
    public let operationID: UUID?
    public let retry: MutationRetry?

    init(_ kind: Kind) {
        self.kind = kind
        self.code = nil
        self.status = nil
        self.operationID = nil
        self.retry = nil
    }

    enum Key: String, CodingKey { case kind, code, status, operationID, retry }

    public init(from decoder: any Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        self.kind = try fields.decode(Kind.self, forKey: .kind)
        self.code = try fields.decodeIfPresent(ErrorCode.self, forKey: .code)
        self.status = try fields.decodeIfPresent(UInt16.self, forKey: .status)
        self.operationID = try fields.decodeIfPresent(UUID.self, forKey: .operationID)
        self.retry = try fields.decodeIfPresent(UInt64.self, forKey: .retry).map(MutationRetry.init)
    }

    public var errorDescription: String? {
        switch kind {
        case .api:
            switch status {
            case 401: "Sign-in was refused."
            case 403: "You don’t have permission to do this."
            case 404: "The requested resource could not be found."
            default: "Canaveral refused the request."
            }
        case .uncertain: "The change may have been made. Check its current state."
        case .cancelled: "The request was cancelled."
        case .certificate: "The installation’s certificate could not be verified."
        case .connection: "Could not reach the installation."
        case .invalidRequest: "Check the installation address or the details you entered."
        case .invalidResponse: "The installation sent a response this client could not read."
        }
    }
}

public struct MutationRetry: CanaveralValueType {
    private let handle: BridgeHandle

    init(_ id: UInt64) { self.handle = BridgeHandle(id) }

    public func send<Value: Decodable & Sendable>(as type: Value.Type) async throws(CanaveralError) -> APIResponse<Value> {
        try await handle.perform("retry")
    }

    public func send<Value: Decodable & Sendable>(
        as type: Value.Type, accountID: UUID, token: SessionToken
    ) async throws(CanaveralError) -> APIResponse<Value> {
        try await handle.perform("retry", args: ["accountID": accountID, "token": token])
    }
}

/// The address may be an HTTPS origin or a Canaveral connection link.
public struct CanaveralClient: CanaveralValueType {
    let handle: BridgeHandle

    public init(address: String) async throws(CanaveralError) {
        self.handle = BridgeHandle(try await Bridge.perform(WireRequest(
            command: "connect", args: ["address": address]
        )))
    }

    public func authenticated(with token: SessionToken) async throws(CanaveralError) -> Self {
        Self(handle: BridgeHandle(try await handle.perform("authenticate", args: ["token": token])))
    }

    public func signIn(accountID: UUID, password: Password) async throws(CanaveralError) -> BearerSession {
        let response = try await signIn(sessionId: UUID(), body: SessionPut(
            accountId: accountID, delivery: .bearer, password: password
        ))
        guard case let .bearerSession(session) = response.value else {
            throw CanaveralError(.invalidResponse)
        }
        return session
    }

    private init(handle: BridgeHandle) { self.handle = handle }

    func call<Value: Decodable & Sendable>(
        _ operation: String,
        _ args: Arguments,
        operationID: UUID? = nil
    ) async throws(CanaveralError) -> APIResponse<Value> {
        try await handle.perform("call", operation: operation, operationID: operationID, args: args)
    }

    public func organisations() async throws(CanaveralError) -> CollectedPage<OrganisationListItem> {
        try await handle.perform("organisations")
    }

    public func projects(organisationID: UUID) async throws(CanaveralError) -> CollectedPage<Project> {
        try await handle.perform("projects", args: ["organisationID": organisationID])
    }

    public func watch(_ scope: WatchScope, from cursor: String? = nil) -> WatchEvents {
        WatchEvents(client: self, scope: scope, cursor: cursor)
    }
}

public struct CollectedPage<Item: Decodable & Sendable>: Decodable, CanaveralValueType {
    public let items: [Item]
    public let watchCursor: String?
}

public enum WatchScope: CanaveralValueType {
    case installation
    case organisation(UUID)
    case project(organisationID: UUID, projectID: UUID)
}

public enum WatchEvent: Decodable, CanaveralValueType {
    case relist, live, reconnecting, signedOut, accessLost
    case message(WatchMessage)

    enum Key: String, CodingKey { case kind, message }
    enum Kind: String, Decodable { case relist, live, reconnecting, signedOut, accessLost, message }

    public init(from decoder: any Decoder) throws {
        let fields = try decoder.container(keyedBy: Key.self)
        self = switch try fields.decode(Kind.self, forKey: .kind) {
        case .relist: .relist
        case .live: .live
        case .reconnecting: .reconnecting
        case .signedOut: .signedOut
        case .accessLost: .accessLost
        case .message: .message(try fields.decode(WatchMessage.self, forKey: .message))
        }
    }
}

public struct WatchEvents: AsyncSequence, Sendable {
    let client: CanaveralClient
    let scope: WatchScope
    let cursor: String?

    public struct AsyncIterator: AsyncIteratorProtocol {
        let watch: WatchEvents
        private var handle: BridgeHandle?
        private var ended = false

        init(watch: WatchEvents) { self.watch = watch }

        public mutating func next() async throws -> WatchEvent? {
            try await next(isolation: nil)
        }

        public mutating func next(isolation actor: isolated (any Actor)?) async throws(CanaveralError) -> WatchEvent? {
            guard !ended else { return nil }
            do {
                if handle == nil {
                    var args: Arguments = ["cursor": watch.cursor]
                    switch watch.scope {
                    case .installation: break
                    case let .organisation(organisation): args["organisationID"] = organisation
                    case let .project(organisation, project):
                        args["organisationID"] = organisation
                        args["projectID"] = project
                    }
                    handle = BridgeHandle(try await watch.client.handle.perform("watch", args: args))
                }
                let event: WatchEvent? = try await handle?.perform("nextWatch")
                if event == nil { finish() }
                return event
            } catch {
                finish()
                throw error
            }
        }

        private mutating func finish() {
            ended = true
            handle = nil
        }
    }

    public func makeAsyncIterator() -> AsyncIterator { AsyncIterator(watch: self) }
}
