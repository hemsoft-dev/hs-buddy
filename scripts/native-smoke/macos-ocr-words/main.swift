// Compiled headless OCR of a supplied image file. No window capture or input APIs.
import Foundation
import ImageIO
import Vision

struct Word: Encodable {
    let text: String
    let left: Double
    let top: Double
    let width: Double
    let height: Double
    let line: String
}

// The helper returns every recognized token with an in-image box, or fails
// the whole frame. It never drops a token it could not place: a lost word
// could hide a competing control or a scope anchor, and the caller would
// see no difference.
enum OcrFailure: Error { case invalidImage, invalidBounds(String) }

var stage = "image-input"
var pixelSize = "unknown"

do {
    guard CommandLine.arguments.count == 2 else { throw OcrFailure.invalidImage }
    let url = URL(fileURLWithPath: CommandLine.arguments[1])
    let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
    guard let size = attributes[.size] as? NSNumber,
          size.uint64Value <= 64 * 1024 * 1024,
          let source = CGImageSourceCreateWithURL(url as CFURL, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil),
          image.width > 0, image.height > 0,
          image.width <= 12000, image.height <= 12000,
          image.width * image.height <= 32 * 1024 * 1024
    else { throw OcrFailure.invalidImage }
    pixelSize = "\(image.width)x\(image.height)"
    stage = "vision-recognition"
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.recognitionLanguages = ["en-US"]
    request.usesLanguageCorrection = false
    try VNImageRequestHandler(cgImage: image, options: [:]).perform([request])
    var words: [Word] = []
    for (line, observation) in (request.results ?? []).enumerated() {
        guard let candidate = observation.topCandidates(1).first else { continue }
        let text = candidate.string
        for token in text.split(whereSeparator: { $0.isWhitespace }) {
            stage = "token-box-lookup"
            guard let bounds = try candidate.boundingBox(for: token.startIndex..<token.endIndex) else {
                throw OcrFailure.invalidBounds("missing")
            }
            let box = bounds.boundingBox
            stage = "token-box-validation"
            guard box.minX.isFinite, box.minY.isFinite,
                  box.width.isFinite, box.height.isFinite,
                  box.width >= 0, box.height >= 0
            else { throw OcrFailure.invalidBounds("nonfinite") }
            // Vision can report a box a hair outside the unit square for a
            // glyph at the image edge. On the hosted Intel Mac that failed
            // whole Copilot frames (runs 46108218952 and 46207711024), and
            // every content label then fell back to Tesseract. Accept an
            // overshoot of at most 1%; anything farther out fails the frame,
            // checked before any token is skipped.
            let slack: CGFloat = 0.01
            let overshoot = max(-box.minX, -box.minY, box.maxX - 1, box.maxY - 1, 0)
            guard overshoot <= slack else {
                // The size of the overshoot, never the text or position.
                throw OcrFailure.invalidBounds(String(format: "outside(%.4f)", Double(overshoot)))
            }
            // Vision on macOS 15 can return a token with zero visible area.
            // It covers no pixels, so it can neither locate a control nor be
            // a visible competing one. Skipped exactly as before this change:
            // only inside the image. Out there it fails the frame, since no
            // clamping can give it an area.
            if box.width == 0 || box.height == 0 {
                guard overshoot == 0 else {
                    throw OcrFailure.invalidBounds(String(format: "outside(%.4f)", Double(overshoot)))
                }
                continue
            }
            // Clamp the accepted overshoot. A positive-area box that clamps
            // to nothing lay wholly outside the image and fails the frame.
            let minX = max(0, box.minX), minY = max(0, box.minY)
            let maxX = min(1, box.maxX), maxY = min(1, box.maxY)
            guard maxX > minX, maxY > minY else {
                throw OcrFailure.invalidBounds(String(format: "outside(%.4f)", Double(overshoot)))
            }
            words.append(Word(
                text: String(token),
                left: minX * Double(image.width),
                top: (1 - maxY) * Double(image.height),
                width: (maxX - minX) * Double(image.width),
                height: (maxY - minY) * Double(image.height),
                line: String(line)
            ))
        }
    }
    stage = "json-output"
    FileHandle.standardOutput.write(try JSONEncoder().encode(words))
    FileHandle.standardOutput.write(Data([10]))
} catch {
    // Report the failing API stage without recognized text or file paths.
    let native = error as NSError
    let reason = error is OcrFailure ? String(describing: error) : "\(native.domain)(\(native.code))"
    FileHandle.standardError.write(Data("Native image OCR failed: stage=\(stage) pixels=\(pixelSize) error=\(reason)\n".utf8))
    exit(1)
}
