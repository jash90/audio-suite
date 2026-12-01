// Host test of the generated Kotlin bindings on the JVM (JNA loads the host
// libsuite_ffi). Compiled with the generated suite_ffi.kt by
// crates/suite-ffi/scripts/test-bindings.sh. The render path is not tested
// here: on Android the audio callback will run in Rust (M4.4), not in Kotlin.

import uniffi.suite_ffi.*
import kotlin.system.exitProcess

fun check(condition: Boolean, message: String) {
    if (!condition) {
        System.err.println("FAIL: $message")
        exitProcess(1)
    }
}

fun eventually(what: String, condition: () -> Boolean) {
    val deadline = System.nanoTime() + 20_000_000_000L
    while (!condition()) {
        check(System.nanoTime() < deadline, "timed out waiting for $what")
        Thread.sleep(10)
    }
}

class Events : ReceiverListener {
    private val events = mutableListOf<ReceiverEvent>()

    override fun onEvent(event: ReceiverEvent) {
        synchronized(events) { events.add(event) }
    }

    fun any(match: (ReceiverEvent) -> Boolean): Boolean = synchronized(events) { events.any(match) }
}

fun main() {
    check(engineVersion().isNotEmpty(), "engine version")
    check(receiverServiceName(" Pixel ", "AB12") == "Pixel AB12", "service name")

    val mac = FakeMac.start("Kotlin Mac")
    val events = Events()
    val config = defaultReceiverConfig("rid-kotlin", "Pixel AB12").copy(
        udpPort = 0u,
        ipv6 = false,
        source = SourceTarget.Host("127.0.0.1", mac.port()),
        connectOnStatus = true,
    )
    val receiver = Receiver.start(config, events)
    check(receiver.udpPort() != 0.toUShort(), "udp port")

    eventually("control connected") { events.any { it is ReceiverEvent.ControlConnected } }
    eventually("status") { events.any { it is ReceiverEvent.SourceStatus && it.status.name == "Kotlin Mac" } }
    eventually("connect on status") { mac.received().contains("connect") }
    receiver.setVolume(0.5f)
    receiver.setQuality(StreamQuality.OPUS96)
    receiver.media(MediaCommand.TOGGLE_PLAY_PAUSE)
    eventually("control actions") { mac.received().containsAll(listOf("setVolume", "setQuality", "media")) }

    // Packets with nothing rendering: received, and the watchdog reports it.
    startTestTone(receiver.udpPort(), 600u, 300u)
    eventually("sender") { events.any { it is ReceiverEvent.SenderChanged && it.address != null } }
    eventually("received") { receiver.stats().received >= 300u }
    eventually("stall reported") { events.any { it is ReceiverEvent.AudioStalled } }
    val line = receiver.statsJsonLine()
    check(line.contains("\"engine\":\"rust\""), "stats line $line")

    val idle = Receiver.start(defaultReceiverConfig("rid-idle", "Idle AB12").copy(udpPort = 0u, ipv6 = false), null)
    try {
        idle.setVolume(1.0f)
        check(false, "setVolume without a Mac must throw")
    } catch (e: ReceiverException.NotConnected) {
    }
    idle.stop()

    receiver.stop()
    eventually("disconnect on stop") { mac.received().contains("disconnect") }
    try {
        receiver.setVolume(1.0f)
        check(false, "setVolume after stop must throw")
    } catch (e: ReceiverException.Stopped) {
    }
    mac.stop()
    println("KOTLIN BINDINGS OK")
}
