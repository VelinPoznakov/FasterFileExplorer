#!/bin/bash
# Starts the program on macOS and looks whether its window appears. With a home folder of its own, so it is the first start.
home=$(mktemp -d)
mkdir "$home/Documents"
echo "Hello" > "$home/note.txt"
HOME="$home" target/debug/FasterFileExplorer "$home" 2> window.log &
program=$!
sleep 15
size=$(PROGRAM=$program swift - <<'SWIFT'
import CoreGraphics
import Foundation
let program = Int(ProcessInfo.processInfo.environment["PROGRAM"]!)
let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
for window in all where window["kCGWindowOwnerPID"] as? Int == program {
    let area = window["kCGWindowBounds"] as! [String: Any]
    print("\(area["Width"]!) x \(area["Height"]!)")
}
SWIFT
)
if kill "$program" && [ -n "$size" ]; then
    echo "::notice title=Window::$size"
else
    echo "::error title=No window::$size $(tail -n 8 window.log | tr '\n' '|')"
    exit 1
fi
