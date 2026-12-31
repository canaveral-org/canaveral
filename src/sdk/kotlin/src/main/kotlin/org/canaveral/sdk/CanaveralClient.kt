package org.canaveral.sdk

import java.time.Instant
import java.util.UUID
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.serialization.json.*

class CanaveralException internal constructor(
    val kind: String, val code: ErrorCode?, val status: Int?, val operationID: UUID?,
) : Exception("Canaveral request failed")

class APIResponse<T> internal constructor(
    val value: T, val status: Int, val version: ULong?, val logicalTime: Instant?,
    val expiresAt: Instant?, val remainingSeconds: ULong?,
)

sealed interface WatchScope {
    data object Installation : WatchScope
    data class Organisation(val organisationID: UUID) : WatchScope
    data class Project(val organisationID: UUID, val projectID: UUID) : WatchScope
}

sealed interface WatchEvent {
    data object Relist : WatchEvent
    data object Live : WatchEvent
    data object Reconnecting : WatchEvent
    data object SignedOut : WatchEvent
    data object AccessLost : WatchEvent
    data class Message(val value: WatchMessage) : WatchEvent
    data class Unrecognized(val value: CanaveralValue) : WatchEvent {
        override fun toString() = "Unrecognized"
    }
}

class CanaveralClient private constructor(private val handle: NativeHandle) : AutoCloseable {
    companion object {
        suspend fun connect(address: String): CanaveralClient = CanaveralClient(
            NativeBridge.open("connect", args = mapOf("address" to address)),
        )
    }

    suspend fun authenticated(token: SessionToken): CanaveralClient = CanaveralClient(
        NativeBridge.open("authenticate", handle.id, mapOf("token" to token)),
    )

    suspend fun signIn(accountID: UUID, password: Password): BearerSession {
        val reply = signIn(UUID.randomUUID(), SessionPut(accountID, SessionPutDelivery.Bearer, password))
        return (reply.value as? SessionCreated.BearerSession)?.value ?: throw invalidResponse()
    }

    internal suspend fun <T> call(
        operation: String, args: Map<String, Any?>, operationID: UUID? = null, read: (JsonElement) -> T,
    ): APIResponse<T> {
        val fields = NativeBridge.request("call", handle.id, args, operation, operationID).jsonObject
        return try {
            APIResponse(
                read(fields.getValue("value")),
                fields.getValue("status").jsonPrimitive.int,
                fields["version"]?.unlessNull { it.jsonPrimitive.content.toULong() },
                fields["logicalTime"]?.unlessNull { Instant.ofEpochSecond(it.jsonPrimitive.long) },
                fields["expiresAt"]?.unlessNull { Instant.ofEpochSecond(it.jsonPrimitive.long) },
                fields["remainingSeconds"]?.unlessNull { it.jsonPrimitive.content.toULong() },
            )
        } catch (_: IllegalArgumentException) {
            throw invalidResponse()
        } catch (_: NoSuchElementException) {
            throw invalidResponse()
        }
    }

    fun watch(scope: WatchScope, from: String? = null): Flow<WatchEvent> = flow {
        val fields = when (scope) {
            WatchScope.Installation -> emptyMap()
            is WatchScope.Organisation -> mapOf("organisationID" to scope.organisationID)
            is WatchScope.Project -> mapOf("organisationID" to scope.organisationID, "projectID" to scope.projectID)
        }
        NativeBridge.open("watch", handle.id, fields + ("cursor" to from)).use { watch ->
            while (true) {
                val event = NativeBridge.request("nextWatch", watch.id)
                if (event === JsonNull) break
                val value = event.jsonObject
                emit(when (value["kind"]?.jsonPrimitive?.content) {
                    "relist" -> WatchEvent.Relist
                    "live" -> WatchEvent.Live
                    "reconnecting" -> WatchEvent.Reconnecting
                    "signedOut" -> WatchEvent.SignedOut
                    "accessLost" -> WatchEvent.AccessLost
                    "message" -> WatchEvent.Message(WatchMessage.fromWire(value.getValue("message")))
                    else -> WatchEvent.Unrecognized(event)
                })
            }
        }
    }

    override fun close() { handle.close() }
}

internal fun invalidResponse() = CanaveralException("invalidResponse", null, null, null)

internal class NativeHandle(val id: Long) : AutoCloseable {
    override fun close() { NativeBridge.release(id) }
}

internal object NativeBridge {
    init { System.loadLibrary("canaveral_mobile_jni") }

    private data class Request(
        val returnsHandle: Boolean,
        val continuation: CancellableContinuation<ByteArray>,
    )
    private val pending = mutableMapOf<Long, Request>()

    @JvmStatic private external fun nextID(): Long
    @JvmStatic private external fun start(id: Long, bytes: ByteArray): Boolean
    @JvmStatic private external fun cancel(id: Long)
    @JvmStatic external fun release(id: Long)

    @JvmStatic private fun complete(id: Long, reply: ByteArray?) {
        val request = synchronized(pending) { pending.remove(id) } ?: return
        if (reply == null) {
            request.continuation.resumeWithException(invalidResponse())
        } else {
            request.continuation.resume(reply) { _, unused, _ ->
                val fields = Json.parseToJsonElement(unused.decodeToString()).jsonObject
                val handle = fields["error"]?.jsonObject?.get("retry")
                    ?: fields["value"]?.takeIf { request.returnsHandle }
                handle?.unlessNull { release(it.jsonPrimitive.long) }
            }
        }
    }

    suspend fun open(command: String, handle: Long = 0, args: Map<String, Any?>): NativeHandle =
        NativeHandle(request(command, handle, args).jsonPrimitive.long)

    suspend fun request(
        command: String, handle: Long, args: Map<String, Any?> = emptyMap(),
        operation: String? = null, operationID: UUID? = null,
    ): JsonElement {
        val request = buildJsonObject {
            put("command", command)
            put("handle", handle)
            put("operation", wire(operation))
            put("operationID", wire(operationID))
            put("args", wire(args))
        }.toString().encodeToByteArray()
        val id = nextID()
        val reply = suspendCancellableCoroutine { continuation ->
            continuation.invokeOnCancellation {
                synchronized(pending) { if (pending.containsKey(id)) cancel(id) }
            }
            synchronized(pending) {
                if (continuation.isActive) {
                    pending[id] = Request(command in setOf("connect", "authenticate", "watch"), continuation)
                    if (!start(id, request)) {
                        pending.remove(id)
                        continuation.resumeWithException(CanaveralException("connection", null, null, null))
                    }
                }
            }
        }
        val fields = Json.parseToJsonElement(reply.decodeToString()).jsonObject
        val error = fields["error"]?.jsonObject
        if (error != null) {
            error["retry"]?.unlessNull { release(it.jsonPrimitive.long) }
            val kind = error.getValue("kind").jsonPrimitive.content
            if (kind == "cancelled") throw CancellationException()
            throw CanaveralException(
                kind,
                error["code"]?.unlessNull { ErrorCode.fromWire(it) },
                error["status"]?.unlessNull { it.jsonPrimitive.int },
                error["operationID"]?.unlessNull { UUID.fromString(it.jsonPrimitive.content) },
            )
        }
        return fields.getValue("value")
    }
}
