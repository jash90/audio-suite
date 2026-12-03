import Testing
@testable import BridgeCore

@MainActor
private final class FakeBackgroundTime: BackgroundTimeProviding {
    var nextIdentifier = 1
    var grants = true
    private(set) var begun: [Int] = []
    private(set) var ended: [Int] = []
    private(set) var expirations: [Int: @MainActor @Sendable () -> Void] = [:]

    func beginBackgroundTime(name: String, expiration: @escaping @MainActor @Sendable () -> Void) -> Int? {
        guard grants else { return nil }
        let identifier = nextIdentifier
        nextIdentifier += 1
        begun.append(identifier)
        expirations[identifier] = expiration
        return identifier
    }

    func endBackgroundTime(_ identifier: Int) {
        ended.append(identifier)
    }

    func expire(_ identifier: Int) {
        expirations[identifier]?()
    }
}

@MainActor
struct BackgroundTimeHolderTests {
    @Test("Holds one task while wanted and ends it exactly once")
    func holdsOneTask() {
        let fake = FakeBackgroundTime()
        let holder = BackgroundTimeHolder(provider: fake, name: "retry")
        holder.hold(true)
        holder.hold(true)
        #expect(fake.begun == [1])
        #expect(holder.isHolding)
        holder.hold(false)
        holder.hold(false)
        #expect(fake.ended == [1])
        #expect(!holder.isHolding)
    }

    @Test("Expiry ends the task, then reports it; a later hold begins a new task")
    func expiryEndsAndReports() {
        let fake = FakeBackgroundTime()
        let holder = BackgroundTimeHolder(provider: fake, name: "retry")
        var expired = 0
        holder.onExpired = { expired += 1 }
        holder.hold(true)
        fake.expire(1)
        #expect(fake.ended == [1])
        #expect(expired == 1)
        #expect(!holder.isHolding)
        // Not wanted any more: nothing left to end.
        holder.hold(false)
        #expect(fake.ended == [1])
        holder.hold(true)
        #expect(fake.begun == [1, 2])
    }

    @Test("An expiry of a task already ended is ignored")
    func staleExpiryIgnored() {
        let fake = FakeBackgroundTime()
        let holder = BackgroundTimeHolder(provider: fake, name: "retry")
        var expired = 0
        holder.onExpired = { expired += 1 }
        holder.hold(true)
        holder.hold(false)
        holder.hold(true)
        fake.expire(1)
        #expect(expired == 0)
        #expect(fake.ended == [1])
        #expect(holder.isHolding)
        fake.expire(2)
        fake.expire(2)
        #expect(expired == 1)
        #expect(fake.ended == [1, 2])
    }

    @Test("A task the system does not grant is not held and never ended")
    func notGranted() {
        let fake = FakeBackgroundTime()
        fake.grants = false
        let holder = BackgroundTimeHolder(provider: fake, name: "retry")
        holder.hold(true)
        #expect(!holder.isHolding)
        holder.hold(false)
        #expect(fake.ended.isEmpty)
    }

    @Test("The retry series drives the holder: held while pending, ended on expiry, held again on a wake-up")
    func drivenByPolicy() {
        let fake = FakeBackgroundTime()
        let holder = BackgroundTimeHolder(provider: fake, name: "retry")
        var policy = AudioFocusPolicy()
        holder.onExpired = { policy.backgroundTimeExpired() }
        func sync() { holder.hold(policy.needsBackgroundTime) }
        policy.interruptionBegan()
        _ = policy.interruptionEnded(shouldResume: true)
        policy.startFailed()
        sync()
        #expect(fake.begun == [1])
        fake.expire(1)
        sync()
        #expect(fake.ended == [1])
        #expect(fake.begun == [1])
        policy.retryWakeUp(now: 0)
        sync()
        #expect(fake.begun == [1, 2])
        let attempt = policy.backgroundRetryCheck(now: 0, appActive: false, otherAudioPlaying: false)
        #expect(attempt)
        policy.startSucceeded()
        sync()
        #expect(fake.ended == [1, 2])
    }
}
