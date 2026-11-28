// Starts an app bundle in the background (as `open -g -n`: never activated) and
// reports how long its first main window took to appear on screen.
//
//   startwatch APP.app MIN_WIDTH [ARGS...]
//
// Prints {"pid": N, "window_ms": T}. T is measured from the launch request to the
// first on-screen window of that process at least MIN_WIDTH points wide.
import AppKit
import CoreGraphics
import Foundation

let args = CommandLine.arguments
guard args.count >= 3, let minWidth = Double(args[2]) else {
    FileHandle.standardError.write("usage: startwatch APP.app MIN_WIDTH [ARGS...]\n".data(using: .utf8)!)
    exit(2)
}
let configuration = NSWorkspace.OpenConfiguration()
configuration.activates = false
// QWidget::raise() on macOS also activates the app unless this is 0 (QCocoaWindow::raise).
// The VNC password prompt raises itself; parity runs must never take the user's focus.
configuration.environment = ["QT_MAC_SET_RAISE_PROCESS": "0"]
configuration.createsNewApplicationInstance = true
configuration.addsToRecentItems = false
configuration.arguments = Array(args.dropFirst(3))

var pid: pid_t = 0
var failure: String?
let launched = DispatchSemaphore(value: 0)
let start = DispatchTime.now().uptimeNanoseconds
NSWorkspace.shared.openApplication(at: URL(fileURLWithPath: args[1]), configuration: configuration) { app, error in
    pid = app?.processIdentifier ?? 0
    failure = error?.localizedDescription
    launched.signal()
}
launched.wait()
guard pid > 0 else {
    FileHandle.standardError.write("launch failed: \(failure ?? "unknown")\n".data(using: .utf8)!)
    exit(1)
}
let deadline = start + 30_000_000_000
while DispatchTime.now().uptimeNanoseconds < deadline {
    let info = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
    for w in info where (w[kCGWindowOwnerPID as String] as? Int32) == pid && (w[kCGWindowLayer as String] as? Int) == 0 {
        let bounds = w[kCGWindowBounds as String] as? [String: Any] ?? [:]
        if let width = bounds["Width"] as? Double, width >= minWidth {
            let ms = Double(DispatchTime.now().uptimeNanoseconds - start) / 1_000_000
            print("{\"pid\": \(pid), \"window_ms\": \(String(format: "%.1f", ms))}")
            exit(0)
        }
    }
    usleep(2000)
}
print("{\"pid\": \(pid), \"window_ms\": null}")
exit(1)
