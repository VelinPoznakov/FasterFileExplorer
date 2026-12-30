#!/bin/bash
# Starts the program on macOS and looks whether its window appears. With a home folder of its own, so it is the first start.
#   window.sh                 the test build of this folder, started directly
#   window.sh <folder>        the packed app in this folder, unpacked and started as a user does it
set -u
tool=$(mktemp -d)/mac
swiftc -o "$tool" "$(dirname "$0")/mac.swift" || exit 1
work=$(mktemp -d)
home="$work/home"
mkdir -p "$home/Documents" "$home/first" "$home/second"
echo "Hello" > "$home/first/note.txt"

fail() {
    echo "::error title=$1::$(tail -n 8 "$work/log" 2> /dev/null | tr '\n' '|')"
    exit 1
}

if [ $# -eq 0 ]; then
    HOME="$home" target/debug/FasterFileExplorer "$home" 2> "$work/log" &
    program=$!
    size=$("$tool" window $program) || fail "No window"
    kill $program || fail "The program has ended"
    echo "::notice title=Window::$size"
    exit
fi

packed=$(cd "$1" && pwd)
(cd "$packed" && shasum -a 256 -c FasterFileExplorer-macos.zip.sha256) || fail "Wrong checksum"
ditto -x -k "$packed/FasterFileExplorer-macos.zip" "$work"
app="$work/Faster File Explorer.app"
codesign --verify --strict --verbose=2 "$app" 2> "$work/log" || fail "Wrong signature"
# As if it was dropped on the app, which is not running yet.
open --env HOME="$home" --stderr "$work/log" -a "$app" "$home/first" || fail "Cannot be opened"
program=$("$tool" find io.github.velinpoznakov.fasterfileexplorer) || fail "The app has no window"
size=$("$tool" window "$program")
sleep 5
# The app that runs already is to open this one in another tab.
open -a "$app" "$home/second" || fail "Cannot be opened again"
sleep 5
screencapture -x -o -l "$("$tool" number "$program")" "$packed/window.png" || echo "::warning title=No screenshot::"
# The second folder is in front.
echo "Hello" > "$home/second/ours.txt"
echo "Hello" > "$home/Documents/foreign.txt"
swiftc -o "$work/drag" "$(dirname "$0")/drag.swift" || exit 1
dragged=$("$work/drag" "$program" ours.txt "$home/Documents/foreign.txt" "$home/second") || problem=$dragged
screencapture -x "$packed/dragged.png"
[ -z "${problem:-}" ] || fail "Dragging: $problem"
"$tool" quit "$program" || fail "The app does not end"
# What was open is remembered, and written only when the program ends in an orderly way.
settings="$home/Library/Application Support/FasterFileExplorer/settings.json"
for folder in first second; do
    grep -q "home/$folder" "$settings" || fail "The folder $folder was not opened"
done
echo "::notice title=App::$size, dragged $dragged"
