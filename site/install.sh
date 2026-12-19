#!/bin/sh
# KISS Terminal installer.
#   curl -fsSL https://isabellaherman.github.io/KISS/install.sh | sh
#
# Environment:
#   KISS_VERSION      release tag to install (default: latest)
#   KISS_INSTALL_DIR  where to put the binary (default: ~/.local/bin, or /usr/local/bin as root)
#   KISS_LIBC         force "gnu" or "musl" on Linux (default: detected)
#   KISS_BASE_URL     download from here instead of GitHub releases (mirrors, testing)
set -eu

REPO="isabellaherman/KISS"

say() { printf '%s\n' "$*"; }
die() { printf 'kiss install: %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) die "unsupported system: $(uname -s) (Linux and macOS only)" ;;
esac

case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) die "unsupported CPU: $(uname -m) (x86_64 and aarch64 only)" ;;
esac

# On Linux pick the glibc build when glibc >= 2.17 is present (it can use the
# system's fonts through fontconfig); otherwise the fully static musl build,
# which runs on anything.
suffix=""
if [ "$os" = linux ]; then
    libc="${KISS_LIBC:-}"
    if [ -z "$libc" ]; then
        libc=musl
        version="$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}' || true)"
        if [ -n "$version" ]; then
            major="${version%%.*}"
            minor="${version#*.}"
            minor="${minor%%.*}"
            if [ "$major" -gt 2 ] 2>/dev/null || { [ "$major" -eq 2 ] && [ "$minor" -ge 17 ]; } 2>/dev/null; then
                libc=gnu
            fi
        fi
    fi
    case "$libc" in
        gnu) suffix="" ;;
        musl) suffix="-musl" ;;
        *) die "KISS_LIBC must be 'gnu' or 'musl'" ;;
    esac
fi

asset="kiss-${os}-${arch}${suffix}.tar.gz"
if [ -n "${KISS_BASE_URL:-}" ]; then
    base="${KISS_BASE_URL%/}"
elif [ -n "${KISS_VERSION:-}" ]; then
    base="https://github.com/${REPO}/releases/download/${KISS_VERSION}"
else
    base="https://github.com/${REPO}/releases/latest/download"
fi

if [ -n "${KISS_INSTALL_DIR:-}" ]; then
    dir="$KISS_INSTALL_DIR"
elif [ "$(id -u)" = 0 ]; then
    dir=/usr/local/bin
else
    dir="$HOME/.local/bin"
fi

fetch() {
    if have curl; then
        curl -fsSL "$1" -o "$2"
    elif have wget; then
        wget -q "$1" -O "$2"
    else
        die "need curl or wget to download"
    fi
}

tmp="$(mktemp -d 2>/dev/null || mktemp -d -t kiss)"
trap 'rm -rf "$tmp"' EXIT INT TERM

say "Downloading ${asset}..."
fetch "${base}/${asset}" "$tmp/$asset" || die "download failed: ${base}/${asset}"

# Verify the checksum when a tool for it exists.
if fetch "${base}/${asset}.sha256" "$tmp/$asset.sha256" 2>/dev/null; then
    expected="$(awk '{print $1}' "$tmp/$asset.sha256")"
    if have sha256sum; then
        actual="$(sha256sum "$tmp/$asset" | awk '{print $1}')"
    elif have shasum; then
        actual="$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')"
    else
        actual=""
    fi
    if [ -n "$actual" ] && [ "$actual" != "$expected" ]; then
        die "checksum mismatch for ${asset} (expected ${expected}, got ${actual})"
    fi
fi

tar -xzf "$tmp/$asset" -C "$tmp" || die "could not unpack ${asset}"
mkdir -p "$dir" || die "cannot create ${dir}"
# Install by rename so a running kiss is never overwritten in place.
cp "$tmp/kiss" "$dir/.kiss.new" || die "cannot write to ${dir} (set KISS_INSTALL_DIR, or run as root)"
chmod 755 "$dir/.kiss.new"
mv -f "$dir/.kiss.new" "$dir/kiss"

say "Installed $("$dir/kiss" --version 2>/dev/null || echo kiss) to ${dir}/kiss"
case ":${PATH}:" in
    *":${dir}:"*) say "Run:  kiss example.com" ;;
    *)
        say "${dir} is not in your PATH. Add it:"
        say "    export PATH=\"${dir}:\$PATH\""
        say "or run it directly:  ${dir}/kiss example.com"
        ;;
esac
