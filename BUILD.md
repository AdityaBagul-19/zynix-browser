# Zynix Browser — Build instructions

## Prerequisites (Windows dev machine)
- Rust 1.88+ (rustup). Toolchain used locally: `stable-x86_64-pc-windows-gnu`.
- MinGW `link.exe` on PATH: `D:\mingw64\bin`.
- WebView2 Runtime (Evergreen) installed on the test machine.
- Android: Android SDK `D:\Android\Sdk`, NDK 27.1.12297006, platforms android-36/37, build-tools
  35/36.0.0, Gradle 8.14.3, JAVA_HOME `D:\android studio\jbr` (OpenJDK 25), Rust Android targets,
  cargo-ndk. None of the Android tooling is installed on this dev machine.

## Local build commands
```
# Set PATH for the GNU toolchain (required locally; MSVC linker not installed)
$env:PATH="D:\mingw64\bin;$env:PATH"

# Check everything compiles
cargo +stable-x86_64-pc-windows-gnu check

# Run core tests (63 unit + 14 integration)
cargo +stable-x86_64-pc-windows-gnu test -p zynix-core

# Check desktop shell compiles
cargo +stable-x86_64-pc-windows-gnu check -p zynix-desktop

# Check android bridge compiles
cargo +stable-x86_64-pc-windows-gnu check -p zynix-android
```

## Local Prism development
Prism is consumed as pinned git deps at rev `849ec124a7446867b5a786fd44fc3786b10431ce`.
To work against a local Prism checkout, uncomment the `[patch]` block in root `Cargo.toml` and
point it at the local `prism-download-manager` worktree.

## Android (not attempted locally — no device/emulator, tooling not installed)
1. Install Rust Android targets: `rustup target add aarch64-linux-android armv7-linux-androideabi
   x86_64-linux-android i686-linux-android`.
2. Install `cargo-ndk`.
3. Create `crates/zynix-android/android/` Gradle project (Kotlin, compileSdk 37, NDK 27).
4. Build: `cargo ndk -o android/app/jniLibs build --release` then `./gradlew assembleDebug`.

## Notes
- No machine-specific linker paths are committed. CI uses MSVC on `windows-latest`.
- First desktop build takes several minutes (Prism + WebView2 + Slint compile); incremental builds
  are quick.
