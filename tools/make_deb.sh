#!/bin/sh
# Wrap a built kiss binary in a Debian package, for `sudo apt install ./kiss_ARCH.deb`.
# The package holds one file, /usr/bin/kiss, so `sudo apt remove kiss` leaves nothing.
#
# usage: make_deb.sh BINARY VERSION x86_64|aarch64 [OUTPUT_DIR]
set -eu

binary="$1"
version="$2"
case "$3" in
    x86_64) arch=amd64 ;;
    aarch64) arch=arm64 ;;
    *) echo "make_deb: unknown architecture $3" >&2; exit 1 ;;
esac
out="${4:-.}"

root="$(mktemp -d)"
trap 'rm -rf "$root"' EXIT INT TERM
mkdir -p "$root/DEBIAN" "$root/usr/bin"
cp "$binary" "$root/usr/bin/kiss"
# mktemp makes the directory private, and the package records that for "/":
# every directory in it must be an ordinary 755 one.
chmod 755 "$root" "$root/usr/bin/kiss" "$root/DEBIAN" "$root/usr" "$root/usr/bin"

# The binary is the portable glibc build: it needs nothing but the C library.
cat > "$root/DEBIAN/control" <<CONTROL
Package: kiss
Version: ${version}
Architecture: ${arch}
Maintainer: isabellaherman <isabellaherman@users.noreply.github.com>
Installed-Size: $(du -k "$root/usr/bin/kiss" | cut -f1)
Depends: libc6 (>= 2.17)
Section: web
Priority: optional
Homepage: https://github.com/isabellaherman/KISS
Description: fast, lightweight web browser inside the terminal
 KISS Terminal shows web pages in the terminal: real pixels where the
 terminal can draw them, colour blocks and real text everywhere else.
 No Chromium, no Node, one small binary.
CONTROL

dpkg-deb --root-owner-group --build "$root" "$out/kiss_${arch}.deb" >/dev/null
echo "$out/kiss_${arch}.deb"
