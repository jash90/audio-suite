// Compile and link check of the generated Swift bindings against the iOS
// SDK, once per XCFramework slice (crates/suite-ffi/scripts/build-xcframework.sh).
// Not run: that needs an iOS Simulator runtime or a device.

import Foundation
import SuiteFFIRender

final class Listener: ReceiverListener {
    func onEvent(event: ReceiverEvent) {
        if case .audioStalled = event { print("restart the audio engine") }
    }
}

var config = defaultReceiverConfig(receiverId: "rid", advertisedName: receiverServiceName(deviceName: "iPhone", suffix: "AB12"))
config.source = .service(instanceName: "Studio", hostName: "studio.local.", addresses: ["192.168.1.20"], port: 49001)
let receiver = try Receiver.start(config: config, listener: Listener())
let renderer = receiver.renderer()
let left = UnsafeMutablePointer<Float>.allocate(capacity: 240)
let right = UnsafeMutablePointer<Float>.allocate(capacity: 240)
renderer.restart()
_ = suite_ffi_render(renderer.renderHandle(), left, right, 240)
renderer.beginFadeOut()
renderer.setOutputLatency(ioBufferMs: 5, outputLatencyMs: 4)
try? receiver.media(command: .nextTrack)
print(receiver.stats().totalLatencyMs, receiver.statsJsonLine())
receiver.stop()
