// Dumps the accessibility tree of one process as JSON (role, title/value/description,
// frame in screen points relative to the first window, enabled/focused, children).
// usage: axdump <pid> [maxDepth]
import ApplicationServices
import Foundation

func attr(_ e: AXUIElement, _ name: String) -> AnyObject? {
    var v: AnyObject?; return AXUIElementCopyAttributeValue(e, name as CFString, &v) == .success ? v : nil
}
func str(_ e: AXUIElement, _ n: String) -> String? { attr(e, n) as? String }
func frame(_ e: AXUIElement) -> [Double]? {
    guard let p = attr(e, kAXPositionAttribute), let s = attr(e, kAXSizeAttribute) else { return nil }
    var pt = CGPoint.zero, sz = CGSize.zero
    AXValueGetValue(p as! AXValue, .cgPoint, &pt); AXValueGetValue(s as! AXValue, .cgSize, &sz)
    return [pt.x, pt.y, sz.width, sz.height]
}
var origin = CGPoint.zero
func dump(_ e: AXUIElement, _ depth: Int, _ maxDepth: Int) -> [String: Any] {
    var d: [String: Any] = ["role": str(e, kAXRoleAttribute) ?? ""]
    if let s = str(e, kAXSubroleAttribute) { d["subrole"] = s }
    for (k, n) in [("title", kAXTitleAttribute), ("desc", kAXDescriptionAttribute), ("help", kAXHelpAttribute), ("id", "AXIdentifier")] {
        if let v = str(e, n), !v.isEmpty { d[k] = v }
    }
    if let v = attr(e, kAXValueAttribute) { if let s = v as? String { d["value"] = s } else if let n = v as? NSNumber { d["value"] = n } }
    if let f = frame(e) { d["frame"] = [f[0] - origin.x, f[1] - origin.y, f[2], f[3]] }
    if let en = attr(e, kAXEnabledAttribute) as? Bool, !en { d["enabled"] = false }
    if let fo = attr(e, kAXFocusedAttribute) as? Bool, fo { d["focused"] = true }
    if let sel = attr(e, kAXSelectedAttribute) as? Bool, sel { d["selected"] = true }
    if depth < maxDepth, let kids = attr(e, kAXChildrenAttribute) as? [AXUIElement], !kids.isEmpty {
        d["children"] = kids.map { dump($0, depth + 1, maxDepth) }
    }
    return d
}
let args = CommandLine.arguments
guard args.count > 1, let pid = Int32(args[1]) else { fatalError("usage: axdump <pid> [depth]") }
let maxDepth = args.count > 2 ? Int(args[2]) ?? 40 : 40
let app = AXUIElementCreateApplication(pid)
let windows = attr(app, kAXWindowsAttribute) as? [AXUIElement] ?? []
if let w = windows.first, let f = frame(w) { origin = CGPoint(x: f[0], y: f[1]) }
let result: [String: Any] = ["windows": windows.map { dump($0, 0, maxDepth) },
                             "menubar": attr(app, kAXMenuBarAttribute).map { dump($0 as! AXUIElement, 0, 3) } ?? [:]]
FileHandle.standardOutput.write(try! JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted, .sortedKeys]))
