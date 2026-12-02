import CoreGraphics
import Foundation
import ImageIO
import Testing
import UniformTypeIdentifiers
@testable import BridgeCore

struct ArtworkTests {
    // MARK: - Test images (generated, deterministic)

    /// A detailed picture: smooth gradients plus seeded pixel noise, so JPEG
    /// sizes behave like a photo rather than a flat colour.
    static func image(width: Int, height: Int, noise: Int = 60, seed: UInt64 = 1) -> CGImage {
        var state = seed
        var pixels = [UInt8](repeating: 255, count: width * height * 4)
        for y in 0..<height {
            for x in 0..<width {
                state = state &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
                let jitter = Int(state >> 58) * noise / 64 - noise / 2
                let index = (y * width + x) * 4
                pixels[index] = UInt8(clamping: x * 255 / width + jitter)
                pixels[index + 1] = UInt8(clamping: y * 255 / height - jitter)
                pixels[index + 2] = UInt8(clamping: ((x / 7 + y / 5) % 2) * 120 + 60 + jitter)
            }
        }
        let context = CGContext(
            data: &pixels, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!
        return context.makeImage()!
    }

    static func encoded(_ image: CGImage, as type: UTType, quality: Double = 0.9) -> Data {
        let output = NSMutableData()
        let destination = CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil)!
        CGImageDestinationAddImage(
            destination, image, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
        #expect(CGImageDestinationFinalize(destination))
        return output as Data
    }

    static func size(of data: Data) -> (width: Int, height: Int, isJPEG: Bool)? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int,
              let height = properties[kCGImagePropertyPixelHeight] as? Int
        else { return nil }
        let isJPEG = CGImageSourceGetType(source).map { UTType($0 as String) == .jpeg } ?? false
        return (width, height, isJPEG)
    }

    static func thumbnailBytes(_ data: Data, pixels: Int, quality: Double) -> Int {
        let source = CGImageSourceCreateWithData(data as CFData, nil)!
        let image = ArtworkThumbnail.thumbnail(source, pixels: pixels)!
        return ArtworkThumbnail.encode(image, quality: quality)!.count
    }

    static let wide = encoded(image(width: 1280, height: 720), as: .jpeg)

    // MARK: - Thumbnail ladder

    @Test("A 16:9 source comes out at 600 px wide within the large budget, and its compact copy within 24 KiB")
    func wideSource() throws {
        let variants = try #require(ArtworkThumbnail.variants(from: Self.wide))
        let large = try #require(Self.size(of: variants.large))
        #expect(large.isJPEG)
        #expect(large.width == ArtworkThumbnail.targetPixels)
        #expect(large.height == 338)
        #expect(variants.large.count <= NowPlayingInfo.largeArtworkBytes)
        let compact = try #require(variants.compact)
        #expect(compact.count <= NowPlayingInfo.maxArtworkBytes)
        #expect(try #require(Self.size(of: compact)).width >= 337)
    }

    @Test("Quality drops before pixels: a budget that only q0.35 meets at 600 px keeps 600 px")
    func qualityBeforePixels() throws {
        let at035 = Self.thumbnailBytes(Self.wide, pixels: 600, quality: 0.35)
        let at07 = Self.thumbnailBytes(Self.wide, pixels: 600, quality: 0.7)
        #expect(at035 < at07)
        let output = try #require(ArtworkThumbnail.jpeg(from: Self.wide, maxBytes: at035))
        #expect(output.count == at035)
        #expect(try #require(Self.size(of: output)).width == 600)
    }

    @Test("Pixels shrink by a quarter, not by half, once no quality fits")
    func quarterSteps() throws {
        let at035 = Self.thumbnailBytes(Self.wide, pixels: 600, quality: 0.35)
        let output = try #require(ArtworkThumbnail.jpeg(from: Self.wide, maxBytes: at035 - 1))
        #expect(output.count < at035)
        #expect(try #require(Self.size(of: output)).width == 450)
    }

    @Test("A JPEG already within size and budget is sent as is (no second lossy pass, no upscale)")
    func passThrough() throws {
        // What a Chromium browser hands MediaRemote for a video: about 150 px.
        let small = Self.encoded(Self.image(width: 150, height: 83), as: .jpeg)
        #expect(ArtworkThumbnail.jpeg(from: small, maxBytes: NowPlayingInfo.maxArtworkBytes) == small)
        let variants = try #require(ArtworkThumbnail.variants(from: small))
        #expect(variants.large == small)
        #expect(variants.compact == small)
    }

    @Test("A small non-JPEG source is re-encoded as JPEG at its own size")
    func smallPNG() throws {
        let png = Self.encoded(Self.image(width: 300, height: 300), as: .png)
        let output = try #require(ArtworkThumbnail.jpeg(from: png, maxBytes: NowPlayingInfo.largeArtworkBytes))
        let size = try #require(Self.size(of: output))
        #expect(size.isJPEG)
        #expect(size.width == 300 && size.height == 300)
    }

    @Test("A large square source is capped at 600 px and its compact copy is a different, smaller JPEG")
    func squareSource() throws {
        let square = Self.encoded(Self.image(width: 1200, height: 1200, noise: 120), as: .jpeg)
        let variants = try #require(ArtworkThumbnail.variants(from: square))
        #expect(variants.large.count <= NowPlayingInfo.largeArtworkBytes)
        #expect(try #require(Self.size(of: variants.large)).width <= 600)
        let compact = try #require(variants.compact)
        #expect(compact.count <= NowPlayingInfo.maxArtworkBytes)
        if variants.large.count > NowPlayingInfo.maxArtworkBytes {
            #expect(compact != variants.large)
        }
    }

    @Test("Not an image, or a budget nothing meets: no artwork")
    func noArtwork() {
        #expect(ArtworkThumbnail.jpeg(from: Data("not an image".utf8), maxBytes: 1 << 20) == nil)
        #expect(ArtworkThumbnail.variants(from: Data()) == nil)
        #expect(ArtworkThumbnail.jpeg(from: Self.wide, maxBytes: 200) == nil)
    }

    // MARK: - Capability gating

    static func hello(version: Int?, expensive: Bool? = nil) -> PhoneHello {
        PhoneHello(
            phoneID: "P1", phoneName: "iPhone", receiverService: "iPhone",
            expensivePath: expensive, protocolVersion: version)
    }

    @Test("Only a version 6 phone on an inexpensive path gets the large artwork budget")
    func artworkLimit() {
        #expect(ControlProtocol.largeArtworkVersion == 6)
        #expect(NowPlayingInfo.maxArtworkBytes == 24 * 1024)
        #expect(NowPlayingInfo.artworkLimit(for: nil) == NowPlayingInfo.maxArtworkBytes)
        #expect(NowPlayingInfo.artworkLimit(for: Self.hello(version: nil)) == NowPlayingInfo.maxArtworkBytes)
        #expect(NowPlayingInfo.artworkLimit(for: Self.hello(version: 5)) == NowPlayingInfo.maxArtworkBytes)
        #expect(NowPlayingInfo.artworkLimit(for: Self.hello(version: 6)) == NowPlayingInfo.largeArtworkBytes)
        #expect(NowPlayingInfo.artworkLimit(for: Self.hello(version: 6, expensive: false)) == NowPlayingInfo.largeArtworkBytes)
        #expect(NowPlayingInfo.artworkLimit(for: Self.hello(version: 6, expensive: true)) == NowPlayingInfo.maxArtworkBytes)
    }

    @Test("Each phone gets the artwork its budget allows: large, compact or none")
    func outgoing() {
        let large = Data(repeating: 1, count: 30 * 1024)
        let compact = Data(repeating: 2, count: 20 * 1024)
        var info = MediaControlTests.track
        info.artwork = large
        #expect(info.outgoing(limit: NowPlayingInfo.largeArtworkBytes, compactArtwork: compact).artwork == large)
        #expect(info.outgoing(limit: NowPlayingInfo.maxArtworkBytes, compactArtwork: compact).artwork == compact)
        #expect(info.outgoing(limit: NowPlayingInfo.maxArtworkBytes, compactArtwork: nil).artwork == nil)
        #expect(info.outgoing(limit: 10 * 1024, compactArtwork: compact).artwork == nil)
        // Small artwork goes to every phone unchanged; the rest of the value too.
        info.artwork = compact
        let sent = info.outgoing(limit: NowPlayingInfo.maxArtworkBytes, compactArtwork: compact)
        #expect(sent == info)
    }

    @Test("Artwork that would push the frame past maxFrameBytes falls back to compact, then to none")
    func outgoingFrameGuard() {
        var info = MediaControlTests.track
        info.artwork = Data(repeating: 1, count: NowPlayingInfo.largeArtworkBytes)
        info.title = String(repeating: "t", count: 12 * 1024)
        let compact = Data(repeating: 2, count: 8 * 1024)
        let fallback = info.outgoing(limit: NowPlayingInfo.largeArtworkBytes, compactArtwork: compact)
        #expect(fallback.artwork == compact)
        #expect(ControlMessage.nowPlaying(fallback).payload().count <= ControlProtocol.maxFrameBytes)
        info.title = String(repeating: "t", count: 60 * 1024)
        #expect(info.outgoing(limit: NowPlayingInfo.largeArtworkBytes, compactArtwork: compact).artwork == nil)
    }

    @Test("A frame with the largest large artwork (random bytes, so escaped slashes) and long texts fits")
    func largeArtworkFits() {
        var generator = SystemRandomNumberGenerator()
        var info = MediaControlTests.track
        info.artwork = Data((0..<NowPlayingInfo.largeArtworkBytes).map { _ in UInt8.random(in: 0...255, using: &generator) })
        info.title = String(repeating: "Ż", count: 512)
        info.artist = String(repeating: "a/b", count: 300)
        info.album = String(repeating: "c", count: 1024)
        info.app = "Google Chrome"
        let payload = ControlMessage.nowPlaying(info).payload()
        #expect(payload.count <= ControlProtocol.maxFrameBytes - 4 * 1024)
        #expect(info.outgoing(limit: NowPlayingInfo.largeArtworkBytes, compactArtwork: nil).artwork == info.artwork)
    }

    // MARK: - Hello

    @Test("hello carries the phone's version and keeps v:1; a hello without it still decodes")
    func helloProtocolVersion() throws {
        let hello = Self.hello(version: ControlProtocol.version)
        let payload = ControlMessage.hello(hello).payload()
        let json = try #require(try JSONSerialization.jsonObject(with: payload) as? [String: Any])
        #expect(json["v"] as? Int == 1)
        #expect((json["hello"] as? [String: Any])?["protocolVersion"] as? Int == 6)
        #expect(try ControlMessage.decode(payload: payload) == .hello(hello))
        let old = Data(#"{"hello":{"phoneID":"P1","phoneName":"iPhone","receiverService":"iPhone"},"type":"hello","v":1}"#.utf8)
        guard case .hello(let decoded) = try ControlMessage.decode(payload: old) else {
            Issue.record("not a hello")
            return
        }
        #expect(decoded.protocolVersion == nil)
        #expect(NowPlayingInfo.artworkLimit(for: decoded) == NowPlayingInfo.maxArtworkBytes)
        // The default init leaves it out, so a minimal hello is unchanged on the wire.
        let minimal = PhoneHello(phoneID: "P1", phoneName: "iPhone", receiverService: "iPhone")
        #expect(!String(decoding: ControlMessage.hello(minimal).payload(), as: UTF8.self).contains("protocolVersion"))
    }
}
