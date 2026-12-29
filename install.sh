#!/bin/sh
# Installs the latest release of lff on Linux or macOS (x86_64 or ARM64).
#
#   curl -fsSL https://raw.githubusercontent.com/single9/large-file-finder/main/install.sh | sh
#
# Settings (environment variables):
#   LFF_INSTALL_DIR  where to put the binary (default: ~/.local/bin)
#   LFF_VERSION      which release to install, e.g. 0.2.0 (default: the latest)

set -eu

REPO_URL=https://github.com/single9/large-file-finder

die() {
    printf 'lff install: %s\n' "$1" >&2
    exit 1
}

build_yourself() {
    die "$1
With Rust installed you can build it yourself:
  cargo install --locked --git $REPO_URL"
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    # A shell running under Rosetta reports x86_64 on Apple Silicon.
    if [ "$os" = Darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then
        arch=arm64
    fi
    case "$os $arch" in
        'Linux x86_64' | 'Linux amd64') echo x86_64-unknown-linux-musl ;;
        'Linux aarch64' | 'Linux arm64') echo aarch64-unknown-linux-musl ;;
        'Darwin arm64') echo aarch64-apple-darwin ;;
        'Darwin x86_64') echo x86_64-apple-darwin ;;
        MINGW* | MSYS* | CYGWIN*) die "on Windows, download the .zip from $REPO_URL/releases/latest" ;;
        *) build_yourself "there is no prebuilt binary for $os $arch." ;;
    esac
}

find_tag() {
    if [ -n "${LFF_VERSION:-}" ]; then
        echo "v${LFF_VERSION#v}"
        return
    fi
    # /releases/latest redirects to /releases/tag/<tag>.
    url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$REPO_URL/releases/latest") ||
        die "could not look up the latest release."
    case "$url" in
        */releases/tag/v*) echo "${url##*/}" ;;
        *) die "could not find the latest release at $REPO_URL/releases" ;;
    esac
}

# Called on the last line, so that a partly downloaded script does nothing.
main() {
    command -v curl >/dev/null || die "curl is required."
    command -v tar >/dev/null || die "tar is required."
    dir=${LFF_INSTALL_DIR:-${HOME:?}/.local/bin}
    target=$(detect_target)
    tag=$(find_tag)
    # Releases up to 0.2.0 have a glibc build for x86_64 Linux, and none for ARM.
    case "$tag $target" in
        v0.[01].*' x86_64-unknown-linux-musl' | 'v0.2.0 x86_64-unknown-linux-musl') target=x86_64-unknown-linux-gnu ;;
    esac
    name=lff-$tag-$target

    staged=
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"; [ -z "$staged" ] || rm -f "$staged"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "Downloading lff $tag ($target)"
    curl -fsSL -o "$tmp/lff.tar.gz" "$REPO_URL/releases/download/$tag/$name.tar.gz" ||
        die "could not download $name.tar.gz from $REPO_URL/releases"
    tar -xzf "$tmp/lff.tar.gz" -C "$tmp" || die "the downloaded archive is damaged."

    mkdir -p "$dir" || die "could not create $dir"
    dir=$(cd "$dir" && pwd)
    [ ! -d "$dir/lff" ] || die "$dir/lff is a directory."
    # Staged next to the target: an existing lff is only replaced, in one step,
    # by a binary that runs here.
    staged=$dir/.lff-install.$$
    cp "$tmp/$name/lff" "$staged" || die "could not write to $dir; set LFF_INSTALL_DIR to another directory."
    chmod 755 "$staged"
    version=$("$staged" --version) || build_yourself "the prebuilt binary does not run on this system."
    mv -f "$staged" "$dir/lff"
    echo "Installed $version to $dir/lff"

    case ":$PATH:" in
        *":$dir:"*)
            found=$(command -v lff || true)
            [ "$found" = "$dir/lff" ] || echo "Note: 'lff' currently runs $found, which comes first in your PATH."
            ;;
        *)
            echo "Note: $dir is not in your PATH. Add this line to your shell profile:"
            echo "  export PATH=\"$dir:\$PATH\""
            ;;
    esac
}

main "$@"
