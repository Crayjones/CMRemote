// Captures exactly one window (no child windows, no shadow) at the display's
// backing scale with ScreenCaptureKit. Works while the window is covered and
// never activates its application.
//   wincap <windowID> <out.png>
import AppKit
import CoreGraphics
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

func fail(_ message: String) -> Never { FileHandle.standardError.write((message + "\n").data(using: .utf8)!); exit(1) }
let args = CommandLine.arguments
guard args.count == 3, let id = UInt32(args[1]) else { fail("usage: wincap <windowID> <out.png>") }

// ScreenCaptureKit needs a window-server connection (no window, no Dock icon).
_ = NSApplication.shared
NSApplication.shared.setActivationPolicy(.prohibited)
let done = DispatchSemaphore(value: 0)
Task {
    do {
        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: false)
        guard let window = content.windows.first(where: { $0.windowID == id }) else { fail("window \(id) not found") }
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let config = SCStreamConfiguration()
        let scale = CGFloat(filter.pointPixelScale)
        config.width = Int((window.frame.width * scale).rounded())
        config.height = Int((window.frame.height * scale).rounded())
        config.ignoreShadowsSingleWindow = true
        config.showsCursor = false
        config.captureResolution = .best
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
        guard let dest = CGImageDestinationCreateWithURL(URL(fileURLWithPath: args[2]) as CFURL, UTType.png.identifier as CFString, 1, nil) else { fail("cannot write") }
        CGImageDestinationAddImage(dest, image, nil)
        if !CGImageDestinationFinalize(dest) { fail("cannot write") }
        print(image.width, image.height)
    } catch { fail("capture failed: \(error)") }
    done.signal()
}
done.wait()
