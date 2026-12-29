import Foundation

public struct LeaseAddress: CanaveralValueType {
    public let organisationID: UUID
    public let projectID: UUID
    public let requestID: UUID
    public let leaseID: UUID

    public init(organisationID: UUID, projectID: UUID, requestID: UUID, leaseID: UUID) {
        self.organisationID = organisationID
        self.projectID = projectID
        self.requestID = requestID
        self.leaseID = leaseID
    }

    var arguments: Arguments {
        ["organisationID": organisationID, "projectID": projectID, "requestID": requestID, "leaseID": leaseID]
    }
}

/// Use the channel returned by the lease's capabilities. Arguments are named
/// by the operation and may include arbitrary contract values.
public struct CapabilityInvocation: CanaveralValueType {
    public let channel: UUID
    public let operation: String
    public let mutation: UInt64?
    public let arguments: CanaveralValue

    public init(channel: UUID, operation: String, mutation: UInt64? = nil, arguments: CanaveralValue) {
        self.channel = channel
        self.operation = operation
        self.mutation = mutation
        self.arguments = arguments
    }

    var fields: Arguments {
        ["channel": channel, "operation": operation, "mutation": mutation, "arguments": arguments]
    }
}

public struct CapabilityConnection: CanaveralValueType {
    let handle: BridgeHandle

    public func call(_ request: CapabilityInvocation) async throws(CanaveralError) -> CanaveralValue {
        try await handle.perform("callCapability", args: request.fields)
    }
}

extension CanaveralClient {
    public func invokeCapability(
        _ request: CapabilityInvocation, on lease: LeaseAddress
    ) async throws(CanaveralError) -> APIResponse<CanaveralValue> {
        try await handle.perform("invokeCapability", args: lease.arguments.merging(request.fields) { _, rhs in rhs })
    }

    public func connectCapability(
        to lease: LeaseAddress, leaseKey: CanaveralSecret
    ) async throws(CanaveralError) -> CapabilityConnection {
        var args = lease.arguments
        args["token"] = leaseKey
        return CapabilityConnection(handle: BridgeHandle(try await handle.perform("connectCapability", args: args)))
    }
}
