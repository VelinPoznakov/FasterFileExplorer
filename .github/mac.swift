// What the checks need to know about a running program on macOS.
//   mac find <bundle id>    its process, as soon as it has a window
//   mac window <process>    the size of its window, as soon as there is one
//   mac number <process>    how the system calls that window
//   mac quit <process>      asks it to end like "Quit" in the Dock does, and waits until it has
import AppKit

func wait<T>(_ seconds: Double, _ look: () -> T?) -> T {
    let end = Date(timeIntervalSinceNow: seconds)
    while Date() < end {
        if let found = look() { return found }
        // Not only a pause: news about other programs arrive here.
        RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.2))
    }
    exit(1)
}

func window(_ process: Int32) -> (String, Int)? {
    let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    for window in all where window["kCGWindowOwnerPID"] as? Int32 == process {
        let area = window["kCGWindowBounds"] as! [String: Any]
        let (width, height) = (area["Width"] as! Double, area["Height"] as! Double)
        if height > 100 { return ("\(width) x \(height)", window["kCGWindowNumber"] as! Int) }
    }
    return nil
}

let arguments = CommandLine.arguments
switch arguments[1] {
case "find":
    print(wait(60) {
        NSRunningApplication.runningApplications(withBundleIdentifier: arguments[2])
            .map(\.processIdentifier).first { window($0) != nil }
    })
case "window":
    print(wait(60) { window(Int32(arguments[2])!) }.0)
case "number":
    print(wait(60) { window(Int32(arguments[2])!) }.1)
case "quit":
    let program = NSRunningApplication(processIdentifier: Int32(arguments[2])!)!
    if !program.terminate() { exit(2) }
    wait(30) { program.isTerminated ? () : nil }
default:
    exit(3)
}
