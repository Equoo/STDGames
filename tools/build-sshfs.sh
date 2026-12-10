#!/bin/sh
# Builds a static sshfs (musl, no runtime dependency) with Docker, for
# machines without sshfs: `sshfs` storages need it (defaults/global.toml).
#
#   tools/build-sshfs.sh [OUT]     # OUT defaults to examples/sshfs
#
# It still runs the host's `ssh`.
set -eu

version=3.7.3
out=${1:-examples/sshfs}
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

cat > "$dir/build.sh" <<SCRIPT
#!/bin/sh
set -eu
apk add --no-cache build-base meson ninja pkgconf linux-headers curl \\
    fuse3-dev fuse3-static glib-dev glib-static pcre2-dev zlib-static \\
    libffi-dev gettext-static python3 >/dev/null
cd /tmp
curl -fsSL https://github.com/libfuse/sshfs/releases/download/sshfs-$version/sshfs-$version.tar.xz | tar xJ
cd sshfs-$version
LDFLAGS=-static meson setup build --buildtype=release --default-library=static -Dprefer_static=true >/dev/null
ninja -C build sshfs >/dev/null
strip build/sshfs
cp build/sshfs /out/sshfs
SCRIPT
chmod +x "$dir/build.sh"

docker run --rm -v "$dir":/out alpine:3.21 /out/build.sh
mkdir -p "$(dirname "$out")"
# A copy: owned by this user whatever user Docker wrote it as.
cp "$dir/sshfs" "$out"
chmod 755 "$out"
"$out" --version | head -1
echo "built $out"
