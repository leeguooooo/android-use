#!/bin/bash
# CLI-only releases reuse a signed APK only if every phone input is unchanged.
set -euo pipefail
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH" CARGO_BUILD_JOBS=2 RUSTUP_TOOLCHAIN=stable
base=$1
git diff --exit-code "$base" HEAD -- phone runner shared .cargo
python3 - "$base" <<'PY'
import pathlib,re,subprocess,sys
for f in ['Cargo.lock','Cargo.toml']:
    prev=subprocess.check_output(['git','show',sys.argv[1]+':'+f],text=True)
    def normalize(text):
        return re.sub(r'(?m)^name = "android-use"\nversion = "[0-9.]+"', 'CLI', text)
    if normalize(prev)!=normalize(pathlib.Path(f).read_text()):
        raise SystemExit(f+' changed beyond CLI version; build and sign a fresh APK')
PY
mkdir -p release-cli
apk=android-use-phone-arm64.apk
curl -fsSL --retry 3 "https://github.com/leeguooooo/android-use/releases/download/$base/$apk" -o "release-cli/$apk"
echo "$APK_SHA256  release-cli/$apk" | shasum -a 256 -c -
python3 -m venv "$RUNNER_TEMP/zig-tools"
source "$RUNNER_TEMP/zig-tools/bin/activate"
python -m pip install --quiet cargo-zigbuild==0.23.0 ziglang==0.16.0
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
for target in aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-gnu x86_64-unknown-linux-gnu; do
  dir="target/$target/release"
  bin=android-use
  case "$target" in
    *linux*) platform=linux-x86_64; cargo zigbuild -p android-use --locked --release --target "$target.2.17" ;;
    *) cargo build -p android-use --locked --release --target "$target"
       case "$target" in
         aarch64-apple-darwin) platform=darwin-arm64; "$dir/$bin" --version ;;
         x86_64-apple-darwin) platform=darwin-x86_64 ;;
         *windows*) platform=windows-x86_64; bin=android-use.exe
           x86_64-w64-mingw32-objdump -p "$dir/$bin" | grep 'DLL Name' > "$RUNNER_TEMP/imports"
           if grep -Ei 'winpthread|libgcc|libstdc|vcruntime|msvcp' "$RUNNER_TEMP/imports"; then exit 1; fi ;;
       esac ;;
  esac
  COPYFILE_DISABLE=1 tar -czf "release-cli/android-use-$platform.tar.gz" LICENSE THIRD-PARTY-NOTICES.md -C "$dir" "$bin"
done
cd release-cli
for file in *.tar.gz *.apk; do shasum -a 256 "$file" > "$file.sha256"; done
cat *.sha256 > SHA256SUMS
shasum -a 256 -c SHA256SUMS
