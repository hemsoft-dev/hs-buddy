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
    // A recognized token Vision gave no usable box. It is reported, never
    // hidden, so a caller can refuse a label it might belong to: dropping it
    // silently could hide a second, competing control.
    let dropped: Bool
}

enum OcrFailure: Error { case invalidImage }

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
            // One token without a box cannot locate a control; the frame's
            // other words still can. It is reported as dropped (see Word).
            guard let bounds = try candidate.boundingBox(for: token.startIndex..<token.endIndex) else {
                words.append(Word(text: String(token), left: 0, top: 0, width: 0, height: 0, line: String(line), dropped: true))
                continue
            }
            let box = bounds.boundingBox
            stage = "token-box-validation"
            // Vision can report a box a hair outside the unit square for a
            // glyph at the image edge. On the hosted Intel Mac that failed
            // whole Copilot frames (runs 46108218952 and 46207711024), and
            // every content label then fell back to Tesseract. Clamp a small
            // overshoot; drop a token whose box is not finite or lies clearly
            // outside the image, and report it as dropped. Keep the other
            // measured words: the caller still requires the complete label at
            // a unique location, and refuses a label a dropped token may be
            // part of.
            let slack: CGFloat = 0.01
            guard box.minX.isFinite, box.minY.isFinite,
                  box.width.isFinite, box.height.isFinite,
                  box.width >= 0, box.height >= 0,
                  box.minX >= -slack, box.minY >= -slack,
                  box.maxX <= 1 + slack, box.maxY <= 1 + slack
            else {
                words.append(Word(text: String(token), left: 0, top: 0, width: 0, height: 0, line: String(line), dropped: true))
                continue
            }
            let minX = max(0, box.minX), minY = max(0, box.minY)
            let maxX = min(1, box.maxX), maxY = min(1, box.maxY)
            // Vision on macOS 15 can also return a token with zero visible
            // area. It cannot locate a control either, and a token that
            // covers no pixels is not a visible competing control, so it is
            // skipped as before rather than reported.
            if maxX <= minX || maxY <= minY { continue }
            words.append(Word(
                text: String(token),
                left: minX * Double(image.width),
                top: (1 - maxY) * Double(image.height),
                width: (maxX - minX) * Double(image.width),
                height: (maxY - minY) * Double(image.height),
                line: String(line),
                dropped: false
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
