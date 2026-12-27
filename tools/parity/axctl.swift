// Background-safe accessibility control for parity captures. Never activates the app.
//   axctl dump <pid> [maxDepth]       JSON tree: role, title/value/desc, frame relative to window 1
//   axctl resize <pid> <w> <h>        set window 1 size (points)
//   axctl move <pid> <x> <y>          set window 1 position (points)
//   axctl select <pid> <text>         select the outline/table row whose cell shows <text>
//   axctl press <pid> <text>          AXPress the first element titled/described <text>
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
func find(_ e: AXUIElement, _ match: (AXUIElement) -> Bool, _ depth: Int = 0) -> AXUIElement? {
    if match(e) { return e }
    if depth > 40 { return nil }
    for k in attr(e, kAXChildrenAttribute) as? [AXUIElement] ?? [] { if let f = find(k, match, depth + 1) { return f } }
    return nil
}
func label(_ e: AXUIElement) -> String { str(e, kAXTitleAttribute) ?? str(e, kAXDescriptionAttribute) ?? (attr(e, kAXValueAttribute) as? String) ?? "" }
func fail(_ m: String) -> Never { FileHandle.standardError.write((m + "\n").data(using: .utf8)!); exit(1) }

let args = CommandLine.arguments
guard args.count > 2, let pid = Int32(args[2]) else { fail("usage: axctl dump|resize|move|select|press <pid> ...") }
let app = AXUIElementCreateApplication(pid)
let windows = attr(app, kAXWindowsAttribute) as? [AXUIElement] ?? []
if let w = windows.first, let f = frame(w) { origin = CGPoint(x: f[0], y: f[1]) }
switch args[1] {
case "dump":
    let maxDepth = args.count > 3 ? Int(args[3]) ?? 40 : 40
    let result: [String: Any] = ["windows": windows.map { dump($0, 0, maxDepth) }]
    FileHandle.standardOutput.write(try! JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted, .sortedKeys]))
case "resize", "move":
    guard let w = windows.first, args.count > 4, let a = Double(args[3]), let b = Double(args[4]) else { fail("no window") }
    var size = CGSize(width: a, height: b), point = CGPoint(x: a, y: b)
    let value = args[1] == "resize" ? AXValueCreate(.cgSize, &size)! : AXValueCreate(.cgPoint, &point)!
    let r = AXUIElementSetAttributeValue(w, (args[1] == "resize" ? kAXSizeAttribute : kAXPositionAttribute) as CFString, value)
    if r != .success { fail("set failed: \(r.rawValue)") }
case "select":
    guard let w = windows.first, args.count > 3 else { fail("no window") }
    let text = args[3]
    guard let row = find(w, { e in
        str(e, kAXRoleAttribute) == kAXRowRole &&
        (attr(e, kAXChildrenAttribute) as? [AXUIElement] ?? []).contains { label($0) == text }
    }) else { fail("row not found: \(text)") }
    let r = AXUIElementSetAttributeValue(row, kAXSelectedAttribute as CFString, kCFBooleanTrue)
    if r != .success { fail("select failed: \(r.rawValue)") }
case "press":
    guard let w = windows.first, args.count > 3 else { fail("no window") }
    guard let el = find(w, { label($0) == args[3] && str($0, kAXRoleAttribute) != kAXStaticTextRole }) else { fail("not found: \(args[3])") }
    let r = AXUIElementPerformAction(el, kAXPressAction as CFString)
    if r != .success { fail("press failed: \(r.rawValue)") }
default: fail("unknown command")
}
