// Drags files out of the running program into a window of its own and back, with a simulated mouse.
//   drag <process> <item in the program> <file to drag into it> <folder that the program shows>
import AppKit

let arguments = CommandLine.arguments
let process = Int32(arguments[1])!
let (item, foreign, folder) = (arguments[2], URL(fileURLWithPath: arguments[3]), URL(fileURLWithPath: arguments[4]))

func stop(_ why: String) -> Never {
    print(why)
    exit(1)
}

/// Lets the window work until there is an answer.
func wait<T>(_ what: String, _ seconds: Double = 20, _ look: () -> T?) -> T {
    let end = Date(timeIntervalSinceNow: seconds)
    while Date() < end {
        if let found = look() { return found }
        pass(0.05)
    }
    stop("no \(what)")
}

func pass(_ seconds: Double) {
    let end = Date(timeIntervalSinceNow: seconds)
    while Date() < end {
        if let event = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 0.01), inMode: .default, dequeue: true) {
            NSApp.sendEvent(event)
        }
    }
}

/// Takes files, and gives away the foreign one.
final class Box: NSView, NSDraggingSource {
    var received: [String] = []
    var given: NSDragOperation?

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { .copy }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        let urls = sender.draggingPasteboard.readObjects(forClasses: [NSURL.self]) as? [URL] ?? []
        received = urls.map(\.lastPathComponent)
        return true
    }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) {}
    override func mouseDragged(with event: NSEvent) {
        if given != nil { return }
        given = []
        let item = NSDraggingItem(pasteboardWriter: foreign as NSURL)
        item.setDraggingFrame(bounds, contents: NSWorkspace.shared.icon(forFile: foreign.path))
        beginDraggingSession(with: [item], event: event, source: self)
    }
    func draggingSession(_ session: NSDraggingSession, sourceOperationMaskFor context: NSDraggingContext) -> NSDragOperation {
        [.copy, .move, .generic]
    }
    func draggingSession(_ session: NSDraggingSession, endedAt point: NSPoint, operation: NSDragOperation) {
        given = operation
        ended = true
    }
    var ended = false
}

// Where things are, from what the program tells to screen readers.
func value(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    var result: CFTypeRef?
    return AXUIElementCopyAttributeValue(element, name as CFString, &result) == .success ? result : nil
}

func frame(_ element: AXUIElement) -> CGRect? {
    guard let at = value(element, kAXPositionAttribute), let size = value(element, kAXSizeAttribute) else { return nil }
    var rect = CGRect.zero
    AXValueGetValue(at as! AXValue, .cgPoint, &rect.origin)
    AXValueGetValue(size as! AXValue, .cgSize, &rect.size)
    return rect
}

func find(_ element: AXUIElement, _ name: String) -> CGRect? {
    for attribute in [kAXTitleAttribute, kAXDescriptionAttribute, kAXValueAttribute] {
        if value(element, attribute) as? String == name, let rect = frame(element), rect.height > 0 { return rect }
    }
    for child in value(element, kAXChildrenAttribute) as? [AXUIElement] ?? [] {
        if let rect = find(child, name) { return rect }
    }
    return nil
}

func mouse(_ kind: CGEventType, _ at: CGPoint, _ pause: Double = 0.03) {
    CGEvent(mouseEventSource: nil, mouseType: kind, mouseCursorPosition: at, mouseButton: .left)!.post(tap: .cghidEventTap)
    Thread.sleep(forTimeInterval: pause)
}

/// The mouse has a thread of its own: while files are dragged out of the box, the system does not return to this program.
func drag(from: CGPoint, to: CGPoint) {
    let done = DispatchSemaphore(value: 0)
    Thread.detachNewThread {
        move(from: from, to: to)
        done.signal()
    }
    wait("end of the movement", 60) { done.wait(timeout: .now()) == .success ? () : nil }
}

func move(from: CGPoint, to: CGPoint) {
    mouse(.mouseMoved, from, 0.3)
    mouse(.leftMouseDown, from, 0.2)
    for step in 1...40 {
        let part = Double(step) / 40
        mouse(.leftMouseDragged, CGPoint(x: from.x + (to.x - from.x) * part, y: from.y + (to.y - from.y) * part))
    }
    // The last place counts only when it has been seen.
    for _ in 0..<20 { mouse(.leftMouseDragged, to) }
    mouse(.leftMouseUp, to)
}

/// What is told if the system never comes back.
var stage = "start"
DispatchQueue.global().asyncAfter(deadline: .now() + 180) { stop("nothing happens any more: \(stage)") }

if !AXIsProcessTrusted() { stop("not allowed to look at other programs") }
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
app.finishLaunching()
let program = AXUIElementCreateApplication(process)
let window = wait("window") { (value(program, kAXWindowsAttribute) as? [AXUIElement])?.first }
// To the left, with room for the box beside it.
var (corner, size) = (CGPoint(x: 0, y: 40), CGSize(width: 780, height: 600))
AXUIElementSetAttributeValue(window, kAXPositionAttribute as CFString, AXValueCreate(.cgPoint, &corner)!)
AXUIElementSetAttributeValue(window, kAXSizeAttribute as CFString, AXValueCreate(.cgSize, &size)!)
pass(2)
let whole = wait("size") { frame(window) }
let screen = NSScreen.screens[0].frame
if whole.maxX + 150 > screen.width { stop("no room beside \(whole) on \(screen)") }

let place = CGRect(x: whole.maxX + 20, y: 200, width: 120, height: 120)
let panel = NSWindow(
    contentRect: CGRect(x: place.minX, y: screen.height - place.maxY, width: place.width, height: place.height),
    styleMask: .borderless, backing: .buffered, defer: false)
let box = Box(frame: CGRect(origin: .zero, size: place.size))
box.registerForDraggedTypes([.fileURL])
panel.contentView = box
panel.backgroundColor = .orange
panel.level = .floating
panel.orderFrontRegardless()
pass(1)
let center = CGPoint(x: place.midX, y: place.midY)

stage = "drag out"
let row = wait(item) { find(window, item) }
let start = CGPoint(x: row.minX + 60, y: row.midY)
drag(from: start, to: center)
wait("file from the program, which shows \(item) at \(row)") { box.received == [item] ? () : nil }
if !FileManager.default.fileExists(atPath: folder.appendingPathComponent(item).path) { stop("\(item) is gone") }

stage = "drag in"
// The program must have noticed that the button is up again: this one goes into its free space.
drag(from: center, to: CGPoint(x: start.x + 60, y: whole.maxY - 120))
let there = folder.appendingPathComponent(foreign.lastPathComponent)
let refusal = "Changing files is not available on macOS yet."
let result = wait("file in the program") {
    if FileManager.default.fileExists(atPath: there.path) { return "in" }
    // Until files can be changed there, it is enough that the program was asked, and the file has to stay.
    return find(window, refusal) != nil && FileManager.default.fileExists(atPath: foreign.path) ? "refused" : nil
}
wait("end of the drag") { box.ended ? () : nil }
if box.given!.isDisjoint(with: [.copy, .generic]) { stop("not told what became of the file") }
if box.given!.contains(.move) { stop("told that the file may be deleted") }
// And now it can be seen there.
if result == "in" { _ = wait("\(foreign.lastPathComponent) in the list") { find(window, foreign.lastPathComponent) } }
print("out, \(result)")
