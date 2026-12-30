#!/bin/bash
# Builds "Faster File Explorer.app" for Macs with Apple and with Intel processors and packs it for download. Runs on a Mac:
#   bash tools/macos/bundle.sh <folder for the results>
# The app is signed "ad hoc", without a certificate of Apple: processors of Apple start nothing unsigned, and a damaged copy is
# noticed. macOS still asks at the first start whether an unknown program may run.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)
name="Faster File Explorer"
program=FasterFileExplorer
app="$out/$name.app"
zip="$out/FasterFileExplorer-macos.zip"

# The oldest system for which both halves are linked. Read by rustc. Before macOS 14 files that are only in iCloud are
# placeholders with other names, and the program has never run there.
export MACOSX_DEPLOYMENT_TARGET=14.0
cd "$root"
version=$(cargo metadata --no-deps --locked --format-version 1 |
    python3 -c 'import json, sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "new_file_explorer"))')
target=${CARGO_TARGET_DIR:-$root/target}
halves=()
for processor in aarch64 x86_64; do
    cargo build --release --locked -p new_file_explorer --target "$processor-apple-darwin"
    half="$target/$processor-apple-darwin/release/$program"
    # What the Info.plist promises has to be true for each of them.
    oldest=$(vtool -show-build "$half" | awk '$1 == "minos" || $1 == "version" { print $2; exit }')
    if [ "$oldest" != "$MACOSX_DEPLOYMENT_TARGET" ]; then
        echo "The program for $processor needs macOS $oldest, not $MACOSX_DEPLOYMENT_TARGET." >&2
        exit 1
    fi
    halves+=("$half")
done

rm -rf "$app" "$zip" "$zip.sha256"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create "${halves[@]}" -output "$app/Contents/MacOS/$program"
lipo "$app/Contents/MacOS/$program" -verify_arch arm64 x86_64
sed -e "s/@VERSION@/$version/" -e "s/@SYSTEM@/$MACOSX_DEPLOYMENT_TARGET/" "$here/Info.plist" > "$app/Contents/Info.plist"
cp -R "$here/en.lproj" "$here/bg.lproj" "$app/Contents/Resources"
plutil -lint "$app/Contents/Info.plist" "$app"/Contents/Resources/*.lproj/InfoPlist.strings

icons=$(mktemp -d)/AppIcon.iconset
mkdir "$icons"
for size in 16 32 128 256 512; do
    sips -z $size $size "$here/icon.png" --out "$icons/icon_${size}x$size.png" > /dev/null
    sips -z $((size * 2)) $((size * 2)) "$here/icon.png" --out "$icons/icon_${size}x$size@2x.png" > /dev/null
done
iconutil -c icns "$icons" -o "$app/Contents/Resources/AppIcon.icns"

# There is only one program inside, so signing the app signs everything.
xattr -cr "$app"
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --verbose=2 "$app"

# Of the tools of the system this one keeps everything that belongs to an app. Safari unpacks a .zip by itself, and there is no
# volume to eject afterwards as with a .dmg, from which many would start the program without ever copying it.
ditto -c -k --keepParent "$app" "$zip"
(cd "$out" && shasum -a 256 "$(basename "$zip")" > "$zip.sha256")
cat "$zip.sha256"
