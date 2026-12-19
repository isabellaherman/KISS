#!/bin/sh
# KISS Terminal installer.
#   curl -fsSL https://isabellaherman.github.io/KISS/install.sh | sh
#   curl -fsSL https://isabellaherman.github.io/KISS/install.sh | sh -s -- --full
#
# --full also installs the full engine (Servo, with JavaScript) that
# `kiss --full` uses: a second, much larger program, kiss-engine-servo.
#
# Environment:
#   KISS_FULL         set to 1 for the same effect as --full
#   KISS_VERSION      release tag to install (default: latest)
#   KISS_INSTALL_DIR  where to put the binary (default: ~/.local/bin, or /usr/local/bin as root)
#   KISS_LIBC         force "gnu" or "musl" on Linux (default: detected)
#   KISS_BASE_URL     download from here instead of GitHub releases (mirrors, testing)
set -eu

REPO="isabellaherman/KISS"

full="${KISS_FULL:-0}"
for arg in "$@"; do
    case "$arg" in
        --full) full=1 ;;
        *) printf 'kiss install: unknown option %s\n' "$arg" >&2; exit 1 ;;
    esac
done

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

# Download one release file into $tmp and check it against its checksum,
# when the release has one and a tool to compute it exists.
download() {
    fetch "${base}/$1" "$tmp/$1" || return 1
    if fetch "${base}/$1.sha256" "$tmp/$1.sha256" 2>/dev/null; then
        expected="$(awk '{print $1}' "$tmp/$1.sha256")"
        if have sha256sum; then
            actual="$(sha256sum "$tmp/$1" | awk '{print $1}')"
        elif have shasum; then
            actual="$(shasum -a 256 "$tmp/$1" | awk '{print $1}')"
        else
            actual=""
        fi
        if [ -n "$actual" ] && [ "$actual" != "$expected" ]; then
            die "checksum mismatch for $1 (expected ${expected}, got ${actual})"
        fi
    fi
}

# Put a program in $dir by rename, so one that is running is never
# overwritten in place.
install_program() {
    cp "$tmp/$1" "$dir/.$1.new" || die "cannot write to ${dir} (set KISS_INSTALL_DIR, or run as root)"
    chmod 755 "$dir/.$1.new"
    mv -f "$dir/.$1.new" "$dir/$1"
}

say "Downloading ${asset}..."
download "$asset" || die "download failed: ${base}/${asset}"

tar -xzf "$tmp/$asset" -C "$tmp" || die "could not unpack ${asset}"
mkdir -p "$dir" || die "cannot create ${dir}"
install_program kiss

say "Installed $("$dir/kiss" --version 2>/dev/null || echo kiss) to ${dir}/kiss"

# The full engine is optional and never a reason for the install to fail:
# kiss itself is already in place.
install_full() {
    if [ "$os" = linux ] && [ "$libc" != gnu ]; then
        say "The full engine needs glibc, which this system does not have: skipped."
        return
    fi
    engine="kiss-engine-servo-${os}-${arch}.tar.gz"
    say "Downloading ${engine} (about 40 MB)..."
    if ! download "$engine"; then
        say "There is no full engine for this system in this release: skipped."
        return
    fi
    tar -xzf "$tmp/$engine" -C "$tmp" || die "could not unpack ${engine}"
    install_program kiss-engine-servo
    if version="$("$dir/kiss-engine-servo" --version 2>/dev/null)"; then
        say "Installed ${version} to ${dir}/kiss-engine-servo"
    else
        say "Installed ${dir}/kiss-engine-servo, but it does not start on this system."
    fi
    if [ "$os" = linux ]; then
        missing="$(ldd "$dir/kiss-engine-servo" 2>/dev/null | awk '/not found/ {print $1}' | tr '\n' ' ')"
        [ -z "$missing" ] || say "Missing libraries: ${missing}"
        # It renders through Mesa's software OpenGL, which it loads when it starts.
        if [ -n "$missing" ] || ! ldconfig -p 2>/dev/null | grep -q 'libEGL\.so'; then
            say "The full engine needs fontconfig and Mesa (software OpenGL):"
            say "    Debian/Ubuntu:  apt install libfontconfig1 libegl1 libgl1-mesa-dri"
            say "    Fedora:         dnf install fontconfig mesa-libEGL mesa-dri-drivers"
            say "    Arch:           pacman -S fontconfig mesa"
        fi
    fi
    say "Use it with:  kiss --full example.com   (or Alt+J while browsing)"
}
[ "$full" != 1 ] || install_full
case ":${PATH}:" in
    *":${dir}:"*) say "Run:  kiss example.com" ;;
    *)
        say "${dir} is not in your PATH. Add it:"
        say "    export PATH=\"${dir}:\$PATH\""
        say "or run it directly:  ${dir}/kiss example.com"
        ;;
esac
