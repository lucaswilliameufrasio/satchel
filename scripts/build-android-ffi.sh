#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

: "${ANDROID_HOME:?Defina ANDROID_HOME com o diretório do Android SDK.}"
ndk_version=28.2.13676358
case "$(uname -s)" in
    Linux) host=linux-x86_64 ;;
    Darwin) host=darwin-x86_64 ;;
    *) echo "Use Linux ou macOS para compilar a biblioteca Android." >&2; exit 1 ;;
esac
bin="$ANDROID_HOME/ndk/$ndk_version/toolchains/llvm/prebuilt/$host/bin"
if [[ ! -x "$bin/aarch64-linux-android26-clang" ]]; then
    echo "Instale ndk;$ndk_version pelo SDK Manager." >&2
    exit 1
fi

export CC_aarch64_linux_android="$bin/aarch64-linux-android26-clang"
export CXX_aarch64_linux_android="$bin/aarch64-linux-android26-clang++"
export AR_aarch64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export CC_x86_64_linux_android="$bin/x86_64-linux-android26-clang"
export CXX_x86_64_linux_android="$bin/x86_64-linux-android26-clang++"
export AR_x86_64_linux_android="$bin/llvm-ar"
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$CC_x86_64_linux_android"

for target in aarch64-linux-android x86_64-linux-android; do
    cargo build --locked --release -p satchel-ffi --target "$target"
    abi=x86_64
    if [[ "$target" == aarch64-linux-android ]]; then
        abi=arm64-v8a
    fi
    output="android/app/src/main/jniLibs/$abi"
    mkdir -p "$output"
    cp "${CARGO_TARGET_DIR:-target}/$target/release/libsatchel_ffi.so" "$output/"
done
