// Exercise the same platform media stack a macOS player uses.
import AVFoundation
import CoreVideo
import Foundation

let asset = AVURLAsset(url: URL(fileURLWithPath: CommandLine.arguments[1]))
let reader = try AVAssetReader(asset: asset)
guard let video = asset.tracks(withMediaType: .video).first else { exit(1) }
let output = AVAssetReaderTrackOutput(track: video, outputSettings: [
    kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA
])
reader.add(output)
guard reader.startReading() else { exit(1) }
var count = 0
while let sample = output.copyNextSampleBuffer() {
    guard let image = CMSampleBufferGetImageBuffer(sample),
          CVPixelBufferGetWidth(image) == 384,
          CVPixelBufferGetHeight(image) == 192 else { exit(1) }
    count += 1
}
guard reader.status == .completed && count == 5 else {
    print("AVFoundation decoded \(count) frames: \(String(describing: reader.error))")
    exit(1)
}
