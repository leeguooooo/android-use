#!/bin/sh
set -eu
repo=$(CDPATH='' cd -- "$(dirname "$0")/.." && pwd)
android_install_tmp=$(mktemp -d)
trap 'rm -rf "$android_install_tmp"' EXIT HUP INT TERM
mkdir -p "$android_install_tmp/mock" "$android_install_tmp/package" "$android_install_tmp/install"
cat > "$android_install_tmp/package/android-use" <<'SH'
#!/bin/sh
echo 'android-use 0.1.0'
SH
chmod +x "$android_install_tmp/package/android-use"
tar -czf "$android_install_tmp/archive.tar.gz" -C "$android_install_tmp/package" .
if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$android_install_tmp/archive.tar.gz" > "$android_install_tmp/archive.sha256"
else
    shasum -a 256 "$android_install_tmp/archive.tar.gz" > "$android_install_tmp/archive.sha256"
fi
cat > "$android_install_tmp/mock/uname" <<'SH'
#!/bin/sh
case "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac
SH
cat > "$android_install_tmp/mock/curl" <<'SH'
#!/bin/sh
url=''
while [ "$#" -gt 0 ]; do
    case "$1" in -o) shift; output=$1 ;; https:*) url=$1 ;; esac
    shift
done
case "$url" in
    */releases/latest) printf '%s' 'https://github.com/leeguooooo/android-use/releases/tag/v0.1.0' ;;
    *.sha256) cp "$ANDROID_INSTALL_FIXTURE/archive.sha256" "$output" ;;
    *.tar.gz) cp "$ANDROID_INSTALL_FIXTURE/archive.tar.gz" "$output" ;;
    *) exit 1 ;;
esac
SH
chmod +x "$android_install_tmp/mock/curl" "$android_install_tmp/mock/uname"
export ANDROID_INSTALL_FIXTURE="$android_install_tmp"
export ANDROID_USE_TAG=v0.1.0 ANDROID_USE_INSTALL_DIR="$android_install_tmp/install"
export PATH="$android_install_tmp/mock:$PATH"
sh "$repo/install.sh"
test "$("$ANDROID_USE_INSTALL_DIR/android-use" --version)" = 'android-use 0.1.0'
unset ANDROID_USE_TAG
sh "$repo/install.sh"
export ANDROID_USE_TAG=v0.1.0
printf 'old binary\n' > "$ANDROID_USE_INSTALL_DIR/android-use"
reject_install() {
    if sh "$repo/install.sh" > "$android_install_tmp/log" 2>&1; then
        echo "Installer accepted $1" >&2; exit 1
    fi
    grep -qi checksum "$android_install_tmp/log"
    test "$(cat "$ANDROID_USE_INSTALL_DIR/android-use")" = 'old binary'
}
cp "$android_install_tmp/archive.sha256" "$android_install_tmp/good"
printf 'invalid checksum\n' > "$android_install_tmp/archive.sha256"
reject_install 'a malformed checksum'
: > "$android_install_tmp/archive.sha256"
reject_install 'an empty checksum'
cat "$android_install_tmp/good" "$android_install_tmp/good" > "$android_install_tmp/archive.sha256"
reject_install 'multiple checksums'
cp "$android_install_tmp/good" "$android_install_tmp/archive.sha256"
cat > "$android_install_tmp/mock/sha256sum" <<'SH'
#!/bin/sh
cat "$ANDROID_INSTALL_FIXTURE/good"
exit 1
SH
chmod +x "$android_install_tmp/mock/sha256sum"
reject_install 'a verifier that returned failure'
rm "$android_install_tmp/mock/sha256sum"
printf x >> "$android_install_tmp/archive.tar.gz"
reject_install 'a modified archive'
echo 'Android installer: valid archives install and checksum failures preserve the existing binary.'
