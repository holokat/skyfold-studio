// Build next to the development editor as skyfold-vision. Only handles Skyfold's
// bounded keyframes. The parent starts a fresh process for each model pass.
import Foundation
import Vision
import ImageIO
import CoreML

enum Failure: Error { case input, pixels, unsupported }

func image(_ path: String) throws -> CGImage {
    guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil),
          let img = CGImageSourceCreateImageAtIndex(src, 0, nil),
          max(img.width, img.height) <= 960 else { throw Failure.input }
    return img
}

@available(macOS 14, *)
func segment(_ path: String) throws {
    let img = try image(path)
    let request = VNGenerateForegroundInstanceMaskRequest()
    let handler = VNImageRequestHandler(cgImage: img)
    try handler.perform([request])
    var ids = [UInt8](repeating: 0, count: img.width * img.height)
    if let result = request.results?.first {
        let map = result.instanceMask
        guard CVPixelBufferGetPixelFormatType(map) == kCVPixelFormatType_OneComponent8,
              CVPixelBufferLockBaseAddress(map, .readOnly) == kCVReturnSuccess else { throw Failure.pixels }
        defer { CVPixelBufferUnlockBaseAddress(map, .readOnly) }
        guard let raw = CVPixelBufferGetBaseAddress(map) else { throw Failure.pixels }
        let w = CVPixelBufferGetWidth(map), h = CVPixelBufferGetHeight(map)
        let bytes = raw.assumingMemoryBound(to: UInt8.self)
        for y in 0..<img.height {
            let offset = (y * h / img.height) * CVPixelBufferGetBytesPerRow(map)
            for x in 0..<img.width {
                ids[y * img.width + x] = bytes[offset + x * w / img.width]
            }
        }
    }
    try FileHandle.standardOutput.write(contentsOf: Data(ids))
}

guard CommandLine.arguments.count == 3, #available(macOS 14, *) else { throw Failure.input }
switch CommandLine.arguments[1] {
case "segment": try segment(CommandLine.arguments[2])
default: throw Failure.unsupported
}
