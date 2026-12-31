#!/bin/bash
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$root"
sdk="$root/src/sdk/swift"
out="$sdk/dist"
target="$root/target/apple-sdk"
framework="$out/CanaveralBridge.xcframework"
export MACOSX_DEPLOYMENT_TARGET=15.0 IPHONEOS_DEPLOYMENT_TARGET=18.0

mkdir -p "$out/generated" "$sdk/Sources/Canaveral/Generated"
cargo run --locked -j 5 -p canaveral-sdk-codegen -- --mobile "$out/generated"
for file in Models.swift Operations.swift; do
    dest="$sdk/Sources/Canaveral/Generated/$file"
    cmp -s "$out/generated/$file" "$dest" || cp "$out/generated/$file" "$dest"
done

args=()
refresh=0
for platform in aarch64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim; do
    cargo build --locked --release -j 5 -p canaveral-mobile-bridge --target-dir "$target" --target "$platform"
    archive="$target/$platform/release/libcanaveral_mobile_bridge.a"
    args+=(-library "$archive" -headers "$root/src/sdk/mobile/bridge/include")
    if [[ "$archive" -nt "$framework/Info.plist" ]]; then refresh=1; fi
done
if [[ "$refresh" == 1 || "$root/src/sdk/mobile/bridge/include/CanaveralBridge.h" -nt "$framework/Info.plist" ||
        "$root/src/sdk/mobile/bridge/include/module.modulemap" -nt "$framework/Info.plist" ]]; then
    next=$(mktemp -d "$out/build.XXXXXX")
    trap 'rm -rf "$next"' EXIT
    xcodebuild -create-xcframework "${args[@]}" -output "$next/CanaveralBridge.xcframework"
    rm -rf "$framework"
    mv "$next/CanaveralBridge.xcframework" "$framework"
fi
