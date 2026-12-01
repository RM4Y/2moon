#!/usr/bin/env bash
# macOS virtual microphone driver (installer/macos/microphone), signed ad hoc.
# Output: target/mic-driver/2moonMicrophone.driver
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/installer/macos/microphone"
DRV="$ROOT/target/mic-driver/2moonMicrophone.driver"
rm -rf "$DRV"
mkdir -p "$DRV/Contents/MacOS"
cp "$SRC/Info.plist" "$DRV/Contents/"
# coreaudiod runs as arm64e on Apple Silicon.
clang -bundle -O2 -arch arm64e -arch x86_64 -mmacosx-version-min=13.0 \
    -DkDriver_Name='"2moon"' -DkHas_Driver_Name_Format=false \
    -DkDevice_Name='"2moon Microphone"' -DkDevice2_Name='"2moon Microphone 2"' \
    -DkPlugIn_BundleID='"io.github.rm4y.2moon.microphone"' -DkPlugIn_Icon='""' \
    -DkManufacturer_Name='"2moon"' -DkNumber_Of_Channels=1 -DkCanBeDefaultSystemDevice=false \
    -framework CoreAudio -framework CoreFoundation -framework Accelerate \
    -o "$DRV/Contents/MacOS/2moonMicrophone" "$SRC/BlackHole.c"
codesign -f -s - "$DRV"
echo "$DRV"
