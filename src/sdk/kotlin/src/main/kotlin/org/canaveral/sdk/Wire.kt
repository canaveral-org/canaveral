package org.canaveral.sdk

import java.time.Instant
import java.util.UUID
import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.json.*

typealias CanaveralValue = JsonElement

abstract class ContractValue {
    internal abstract fun toWire(): JsonElement
    final override fun toString(): String = javaClass.simpleName
}

class CanaveralSecret(private val value: String) {
    fun reveal(): String = value
    override fun toString(): String = "[redacted]"
}

sealed interface FieldPresence<out T> {
    data object Absent : FieldPresence<Nothing>
    data class Present<T>(val value: T?) : FieldPresence<T>
}

internal fun readString(value: JsonElement): String {
    val primitive = value.jsonPrimitive
    require(primitive.isString)
    return primitive.content
}

internal fun requireNull(value: JsonElement) { require(value === JsonNull) }

internal fun constant(value: String): JsonElement = Json.parseToJsonElement(value)

internal inline fun <T> JsonElement.unlessNull(read: (JsonElement) -> T): T? =
    if (this === JsonNull) null else read(this)

@OptIn(ExperimentalSerializationApi::class)
internal fun wire(value: Any?): JsonElement = when (value) {
    null, Unit -> JsonNull
    is JsonElement -> value
    is CanaveralSecret -> JsonPrimitive(value.reveal())
    is ContractValue -> value.toWire()
    is UUID -> JsonPrimitive(value.toString())
    is Instant -> JsonPrimitive(value.epochSecond)
    is String -> JsonPrimitive(value)
    is Number -> JsonPrimitive(value)
    is ULong -> JsonUnquotedLiteral(value.toString())
    is UShort -> JsonPrimitive(value.toInt())
    is Boolean -> JsonPrimitive(value)
    is List<*> -> JsonArray(value.map(::wire))
    is Map<*, *> -> buildJsonObject { value.forEach { (key, item) -> put(key as String, wire(item)) } }
    else -> error("Unsupported contract value")
}

internal fun JsonObjectBuilder.putField(key: String, value: Any?, optional: Boolean) {
    when {
        value is FieldPresence.Absent -> Unit
        value is FieldPresence.Present<*> -> put(key, wire(value.value))
        !optional || value != null -> put(key, wire(value))
    }
}
