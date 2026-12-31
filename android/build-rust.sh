#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")/.."
abi=${1:-arm64-v8a}
case "$abi" in
    arm64-v8a) target=aarch64-linux-android ;;
    x86_64) target=x86_64-linux-android ;;
    *) exit 2 ;;
esac
bin="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin"
export PATH="$bin:$PATH"
prefix=${target//-/_}
export CC_$prefix="$target"28-clang CXX_$prefix="$target"28-clang++ AR_$prefix=llvm-ar
export CARGO_TARGET_${prefix^^}_LINKER="$target"28-clang
export CARGO_TARGET_${prefix^^}_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
profile=${2:-release}
cargo build --locked -p fulgorart-android --target "$target" --profile "$profile"
out="android/app/build/native/$abi"
mkdir -p "$out"
llvm-strip -o "$out/libfulgorart_android.so" "target/$target/${profile/dev/debug}/libfulgorart_android.so"
cp "$bin/../sysroot/usr/lib/$target/libc++_shared.so" "$out/"
