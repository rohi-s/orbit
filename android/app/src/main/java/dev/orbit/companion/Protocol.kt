package dev.orbit.companion

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonClassDiscriminator
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.ExperimentalSerializationApi

/**
 * Wire format for the Orbit device protocol. Must match `daemon/src/protocol/mod.rs`
 * exactly — the Rust side uses `#[serde(tag = "type", rename_all = "snake_case")]`,
 * which is *internally tagged* JSON, so the discriminator is a `type` field alongside
 * the payload rather than wrapping it.
 *
 * Keep this file and the Rust module in step. There is deliberately no shared schema
 * generator: the capability manifest is free-form JSON precisely so the two sides can
 * evolve their own shapes without lockstep changes (§3.1).
 */

const val ORBIT_PORT = 5290
const val PROTOCOL_VERSION = 1

@OptIn(ExperimentalSerializationApi::class)
val orbitJson = Json {
    ignoreUnknownKeys = true      // forward compatibility: never fail on a new field
    encodeDefaults = true
    classDiscriminator = "type"
}

@Serializable
enum class DeviceType {
    @SerialName("laptop") LAPTOP,
    @SerialName("desktop") DESKTOP,
    @SerialName("phone") PHONE,
    @SerialName("tablet") TABLET,
    @SerialName("node") NODE,
}

@Serializable
data class Identity(
    @SerialName("device_id") val deviceId: String,
    @SerialName("device_name") val deviceName: String,
    @SerialName("device_type") val deviceType: DeviceType,
    @SerialName("protocol_version") val protocolVersion: Int = PROTOCOL_VERSION,
    @SerialName("tcp_port") val tcpPort: Int = ORBIT_PORT,
    /** Free-form structured capability manifest (§3.1). */
    val capabilities: JsonElement = JsonObject(emptyMap()),
    val plugins: List<String> = emptyList(),
    /**
     * Every IPv4 address this device is reachable on.
     *
     * The laptop only learns the address we connect *from*, so without this its link
     * probe falls back to pinging the Wi-Fi route's gateway — measuring the router
     * rather than this phone. Sending all of them lets it measure each path properly,
     * which matters because Wi-Fi is the intended primary transport.
     */
    val addresses: List<String> = emptyList(),
)

@OptIn(ExperimentalSerializationApi::class)
@Serializable
@JsonClassDiscriminator("type")
sealed class Packet {

    @Serializable
    @SerialName("identity")
    data class IdentityPacket(
        @SerialName("device_id") val deviceId: String,
        @SerialName("device_name") val deviceName: String,
        @SerialName("device_type") val deviceType: DeviceType,
        @SerialName("protocol_version") val protocolVersion: Int,
        @SerialName("tcp_port") val tcpPort: Int,
        val capabilities: JsonElement = JsonObject(emptyMap()),
        val plugins: List<String> = emptyList(),
        val addresses: List<String> = emptyList(),
    ) : Packet()

    @Serializable
    @SerialName("pair_request")
    data class PairRequest(val fingerprint: String) : Packet()

    @Serializable
    @SerialName("pair_response")
    data class PairResponse(val accepted: Boolean, val fingerprint: String) : Packet()

    @Serializable
    @SerialName("ping")
    data class Ping(val nonce: Long) : Packet()

    @Serializable
    @SerialName("pong")
    data class Pong(val nonce: Long) : Packet()

    @Serializable
    @SerialName("plugin")
    data class PluginMessage(val plugin: String, val body: JsonElement) : Packet()
}

/** One packet per line. A partial read is always resumable. */
fun Packet.toLine(): String = orbitJson.encodeToString(Packet.serializer(), this) + "\n"

fun packetFromLine(line: String): Packet? = try {
    orbitJson.decodeFromString(Packet.serializer(), line.trim())
} catch (e: Exception) {
    null   // unknown or malformed packets are ignored, never fatal
}

/** Convenience: build our identity packet from an [Identity]. */
fun Identity.toPacket() = Packet.IdentityPacket(
    deviceId = deviceId,
    deviceName = deviceName,
    deviceType = deviceType,
    protocolVersion = protocolVersion,
    tcpPort = tcpPort,
    capabilities = capabilities,
    plugins = plugins,
    addresses = addresses,
)

/** Our own non-loopback IPv4 addresses, for the peer's link probe. */
/**
 * Every IPv4 broadcast address this phone can send to, for asking who is out there.
 *
 * Derived per interface rather than using 255.255.255.255, because a limited broadcast is not routed and
 * on a multi-homed phone — Wi-Fi plus USB plus mobile, which is the normal state here — it leaves the
 * kernel to pick one interface. The per-interface address reaches each link that actually has one.
 * 255.255.255.255 is kept as a fallback for the case where no interface reports a broadcast address.
 */
fun broadcastAddresses(): List<java.net.InetAddress> = try {
    val found = java.net.NetworkInterface.getNetworkInterfaces().asSequence()
        .filter { it.isUp && !it.isLoopback }
        .flatMap { it.interfaceAddresses.asSequence() }
        .mapNotNull { it.broadcast }
        .distinct()
        .toList()
    found.ifEmpty { listOf(java.net.InetAddress.getByName("255.255.255.255")) }
} catch (e: Exception) {
    listOf(java.net.InetAddress.getByName("255.255.255.255"))
}

fun localIpv4Addresses(): List<String> = try {
    java.net.NetworkInterface.getNetworkInterfaces().asSequence()
        .filter { it.isUp && !it.isLoopback }
        .flatMap { it.inetAddresses.asSequence() }
        .filterIsInstance<java.net.Inet4Address>()
        .map { it.hostAddress ?: "" }
        .filter { it.isNotEmpty() }
        .distinct()
        .toList()
} catch (e: Exception) {
    emptyList()
}
