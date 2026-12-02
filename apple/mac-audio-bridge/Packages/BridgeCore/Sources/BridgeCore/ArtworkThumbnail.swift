import Foundation
import ImageIO
import UniformTypeIdentifiers

/// Shrinks Now Playing artwork to a JPEG within a byte budget, sharp enough
/// for the phone's artwork card (196 pt, ≈ 600 px on a 3x screen).
///
/// The ladder keeps pixels before quality: at each size it tries the JPEG
/// qualities in `qualities` and only then shrinks by a quarter
/// (`targetPixels` → 450 → 337 → …, never below `minimumPixels`). It never
/// upscales. A source that is already a JPEG within the size and the budget
/// is sent as is, so a small picture (a browser hands MediaRemote about
/// 150 px) is not re-encoded once more.
public enum ArtworkThumbnail {
    /// Longest side the ladder starts from.
    public static let targetPixels = 600
    public static let minimumPixels = 64
    public static let qualities: [Double] = [0.7, 0.5, 0.35]

    /// The artwork for phones that take `NowPlayingInfo.largeArtworkBytes`
    /// and its fallback within `NowPlayingInfo.maxArtworkBytes` (the same
    /// data when the first already fits).
    public struct Variants: Equatable, Sendable {
        public var large: Data
        public var compact: Data?
    }

    public static func variants(from data: Data) -> Variants? {
        guard let large = jpeg(from: data, maxBytes: NowPlayingInfo.largeArtworkBytes) else { return nil }
        if large.count <= NowPlayingInfo.maxArtworkBytes { return Variants(large: large, compact: large) }
        return Variants(large: large, compact: jpeg(from: data, maxBytes: NowPlayingInfo.maxArtworkBytes))
    }

    /// A JPEG of at most `maxBytes` and `maxPixels` on its longest side, or
    /// nil when the data is not an image or even `minimumPixels` does not fit.
    public static func jpeg(from data: Data, maxBytes: Int, maxPixels: Int = targetPixels) -> Data? {
        guard maxBytes > 0, maxPixels > 0,
              let source = CGImageSourceCreateWithData(data as CFData, nil),
              CGImageSourceGetCount(source) > 0
        else { return nil }
        let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any] ?? [:]
        let width = properties[kCGImagePropertyPixelWidth] as? Int ?? 0
        let height = properties[kCGImagePropertyPixelHeight] as? Int ?? 0
        let orientation = properties[kCGImagePropertyOrientation] as? Int ?? 1
        let longest = max(width, height)
        if let type = CGImageSourceGetType(source), UTType(type as String) == .jpeg,
           longest > 0, longest <= maxPixels, orientation == 1, data.count <= maxBytes {
            return data
        }
        var pixels = longest > 0 ? min(maxPixels, longest) : maxPixels
        while true {
            guard let image = thumbnail(source, pixels: pixels) else { return nil }
            for quality in qualities {
                guard let output = encode(image, quality: quality) else { return nil }
                if output.count <= maxBytes { return output }
            }
            guard pixels > minimumPixels else { return nil }
            pixels = max(minimumPixels, pixels * 3 / 4)
        }
    }

    static func thumbnail(_ source: CGImageSource, pixels: Int) -> CGImage? {
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: pixels,
        ]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
    }

    static func encode(_ image: CGImage, quality: Double) -> Data? {
        let output = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(
            output, UTType.jpeg.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(
            destination, image, [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary)
        guard CGImageDestinationFinalize(destination) else { return nil }
        return output as Data
    }
}
