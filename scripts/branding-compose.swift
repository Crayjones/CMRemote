// Composes the supplied logo onto the macOS app-icon grid: transparent 1024 canvas, 824 px
// continuous-corner body and drop shadow. The near-black gradient and thin lit rim follow Apple's
// dark app icons; the logo keeps its shape and gets soft vertical shading.
// Run by scripts/branding.py generate. LOGO_SHARE is the logo's width as a share of the body's.
// Usage: swift branding-compose.swift SOURCE.png OUTPUT.png LOGO_SHARE
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

func fail(_ message: String) -> Never { FileHandle.standardError.write((message + "\n").data(using: .utf8)!); exit(1) }
let args = CommandLine.arguments
guard args.count == 4, let share = Double(args[3]), share > 0, share <= 1 else { fail("usage: SOURCE OUTPUT LOGO_SHARE") }
guard let input = CGImageSourceCreateWithURL(URL(fileURLWithPath: args[1]) as CFURL, nil),
      let source = CGImageSourceCreateImageAtIndex(input, 0, nil) else { fail("cannot read source") }

typealias RGB = SIMD3<Double>
let canvas = 1024, side = 824.0, half = side / 2, center = 512.0, inset = 100.0
let space = CGColorSpace(name: CGColorSpace.sRGB)!, gray = CGColorSpace(name: CGColorSpace.linearGray)!
func mix(_ a: RGB, _ b: RGB, _ t: Double) -> RGB { a + (b - a) * min(max(t, 0), 1) }

// Split the supplied artwork into coverage masks for its blue and white parts.
let width = source.width, height = source.height
var pixels = [UInt8](repeating: 0, count: width * height * 4)
CGContext(data: &pixels, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4, space: space,
          bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    .draw(source, in: CGRect(x: 0, y: 0, width: width, height: height))
let slate = RGB(40, 47, 52), inks = [RGB(51, 133, 254), RGB(241, 242, 243)]
let logo = CGRect(x: 284, y: 421, width: 690, height: 398)  // the logo within the 1254 px artwork
var masks = [[UInt8]](repeating: [UInt8](repeating: 0, count: width * height), count: 2)
for y in Int(logo.minY)..<Int(logo.maxY) {
    for x in Int(logo.minX)..<Int(logo.maxX) {
        let i = y * width + x, pixel = RGB(Double(pixels[i * 4]), Double(pixels[i * 4 + 1]), Double(pixels[i * 4 + 2])) - slate
        var best = (ink: 0, coverage: 0.0, error: Double.infinity)
        for (ink, color) in inks.enumerated() {
            let axis = color - slate, coverage = min(max((pixel * axis).sum() / (axis * axis).sum(), 0), 1)
            let rest = pixel - axis * coverage, error = (rest * rest).sum()
            if error < best.error { best = (ink, coverage, error) }
        }
        if best.coverage >= 0.06 { masks[best.ink][i] = UInt8(best.coverage * 255) }
    }
}
let logoWidth = side * share, logoHeight = logoWidth * logo.height / logo.width
let logoTop = center - logoHeight / 2
let scaled: [[UInt8]] = masks.map { mask in
    let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 8, bytesPerRow: width, space: gray,
                        bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.none.rawValue),
                        provider: CGDataProvider(data: Data(mask) as CFData)!, decode: nil, shouldInterpolate: true, intent: .defaultIntent)!
    var output = [UInt8](repeating: 0, count: canvas * canvas)
    let context = CGContext(data: &output, width: canvas, height: canvas, bitsPerComponent: 8, bytesPerRow: canvas, space: gray,
                            bitmapInfo: CGImageAlphaInfo.none.rawValue)!
    context.interpolationQuality = .high
    context.draw(image.cropping(to: logo)!, in: CGRect(x: center - logoWidth / 2, y: center - logoHeight / 2, width: logoWidth, height: logoHeight))
    return output
}

// Distance inside the body's edge; corners are a superellipse, close to Apple's continuous corners.
let radius = side * 0.29, power = 2.35
func depth(_ x: Double, _ y: Double) -> Double {
    let dx = abs(x - center), dy = abs(y - center), cx = dx - (half - radius), cy = dy - (half - radius)
    return cx > 0 && cy > 0 ? radius - pow(pow(cx, power) + pow(cy, power), 1 / power) : min(half - dx, half - dy)
}
var body = [UInt8](repeating: 0, count: canvas * canvas * 4)
for y in 0..<canvas {
    let py = Double(y) + 0.5, down = (py - inset) / side, edge = (py - center) / half
    let fill = mix(RGB(31, 31, 32), RGB(15, 15, 16), down)
    let light = 0.07 + 0.36 * pow(max(-edge, 0), 4) + 0.18 * pow(max(edge, 0), 4)
    let along = (py - logoTop) / logoHeight
    let shades = [mix(RGB(88, 170, 255), RGB(20, 104, 250), along), mix(RGB(255, 255, 255), RGB(214, 215, 220), (along - 0.3) / 0.7)]
    for x in 0..<canvas {
        let inside = depth(Double(x) + 0.5, py), coverage = min(max(inside + 0.5, 0), 1)
        if coverage == 0 { continue }
        var color = mix(fill, RGB(repeating: 255), light * exp(-max(inside, 0) / 4.5))
        for ink in 0..<2 { color = mix(color, shades[ink], Double(scaled[ink][y * canvas + x]) / 255) }
        let i = (y * canvas + x) * 4
        for channel in 0..<3 { body[i + channel] = UInt8((min(max(color[channel], 0), 255) * coverage).rounded()) }
        body[i + 3] = UInt8((coverage * 255).rounded())
    }
}
let premultiplied = CGImageAlphaInfo.premultipliedLast.rawValue
let icon = CGContext(data: &body, width: canvas, height: canvas, bitsPerComponent: 8, bytesPerRow: canvas * 4, space: space,
                     bitmapInfo: premultiplied)!.makeImage()!
let context = CGContext(data: nil, width: canvas, height: canvas, bitsPerComponent: 8, bytesPerRow: 0, space: space, bitmapInfo: premultiplied)!
context.setShadow(offset: CGSize(width: 0, height: -10), blur: 24, color: CGColor(gray: 0, alpha: 0.35))
context.draw(icon, in: CGRect(x: 0, y: 0, width: canvas, height: canvas))
guard let image = context.makeImage(),
      let output = CGImageDestinationCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, UTType.png.identifier as CFString, 1, nil)
else { fail("cannot write output") }
CGImageDestinationAddImage(output, image, nil)
exit(CGImageDestinationFinalize(output) ? 0 : 1)
