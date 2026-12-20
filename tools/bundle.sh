#!/bin/sh
# Builds the launcher (gui profile) in an Ubuntu Jammy container, for an old
# enough glibc, and bundles it with Conty and sshfs into one self-extracting
# executable.
#
#   tools/bundle.sh [--global FILE] [--games DIR]... [OUT]
#
# OUT defaults to dist/stdgames. --global bundles a global.toml (and the
# runners/ next to it), with its conty and sshfs paths pointed at the bundled
# ones; --games bundles a dir of game configs. Both are used when the working
# dir has none (STDG_CONFIG_DIR).
#
# CONTY (default examples/conty.sh) and SSHFS (default examples/sshfs, built
# with tools/build-sshfs.sh when missing) pick the bundled tools. The build
# goes to target_docker/.
#
# STDG_SERVER_URL=https://... sets the server address built in (see
# docs/server.md). STDG_SERVER_CA_FILE=root.crt bundles that CA (a LAN
# server's own, PEM): the bundle trusts it when $STDG_SERVER_CA is unset.
#
# The bundle extracts once to $STDG_BUNDLE_DIR (default ~/.cache/stdgames),
# then runs the UI, or `stdgames ARGS...` when given arguments. Conty and
# sshfs are on PATH and in ${launcher.dir}.
set -eu

global=
games=
while [ $# -gt 0 ]; do
	case $1 in
		--global)
			[ -f "$2" ] || { echo "--global: no file $2" >&2; exit 1; }
			global=$(realpath "$2")
			shift 2
			;;
		--games)
			[ -d "$2" ] || { echo "--games: no dir $2" >&2; exit 1; }
			games="$games $(realpath "$2")"
			shift 2
			;;
		-*) echo "unknown option $1" >&2; exit 1 ;;
		*) break ;;
	esac
done
out=$(realpath -m "${1:-dist/stdgames}")
conty=$(realpath -m "${CONTY:-$(dirname "$0")/../examples/conty.sh}")
sshfs=$(realpath -m "${SSHFS:-$(dirname "$0")/../examples/sshfs}")
server_ca=
if [ -n "${STDG_SERVER_CA_FILE:-}" ]; then
	[ -f "$STDG_SERVER_CA_FILE" ] || { echo "STDG_SERVER_CA_FILE: no file $STDG_SERVER_CA_FILE" >&2; exit 1; }
	server_ca=$(realpath "$STDG_SERVER_CA_FILE")
fi
cd "$(dirname "$0")/.."

[ -f "$conty" ] || {
	echo "no Conty at $conty (set CONTY)" >&2
	exit 1
}
[ -f "$sshfs" ] || tools/build-sshfs.sh "$sshfs"

toolchain=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
docker build -q -t stdgames-build:jammy --build-arg TOOLCHAIN="$toolchain" - <<'DOCKERFILE'
FROM ubuntu:22.04
ARG TOOLCHAIN
ENV DEBIAN_FRONTEND=noninteractive RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:$PATH
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential ca-certificates curl git pkg-config clang libclang-dev python3 \
    libfontconfig1-dev libfreetype6-dev libxkbcommon-dev libwayland-dev \
    libx11-dev libxcursor-dev libxi-dev libxrandr-dev libgl1-mesa-dev \
    libudev-dev libinput-dev libgbm-dev libdrm-dev libseat-dev \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal \
    --default-toolchain "$TOOLCHAIN" --component rustfmt,clippy && chmod -R a+rwX /opt/cargo /opt/rustup
DOCKERFILE
# Resolved: the container cannot follow a target_docker symlink.
target=$(realpath -m target_docker)
mkdir -p "$target/registry"
# Files stay this user's: rootless Docker maps root to them, else run as them.
user="-u $(id -u):$(id -g)"
docker info -f '{{.SecurityOptions}}' | grep -q rootless && user=
docker run --rm $user -e HOME=/tmp \
	-v "$PWD":/src -w /src \
	-v "$target":/target -e CARGO_TARGET_DIR=/target \
	-v "$target/registry":/opt/cargo/registry \
	-e STDG_SERVER_URL="${STDG_SERVER_URL:-}" \
	stdgames-build:jammy cargo build --locked -p stdg-cli --profile gui

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir "$dir/payload"
cp "$target/gui/stdgames" "$dir/payload/"
cp "$conty" "$dir/payload/conty.sh"
cp "$sshfs" "$dir/payload/sshfs"
chmod 755 "$dir/payload"/*
if [ -n "$server_ca" ]; then cp "$server_ca" "$dir/payload/server-ca.crt"; fi
if [ -n "$global" ]; then
	mkdir -p "$dir/payload/config/defaults"
	sed -e 's|${launcher.cwd}/examples/conty.sh|${launcher.dir}/conty.sh|' \
		-e 's|${launcher.cwd}/examples/sshfs|${launcher.dir}/sshfs|' \
		"$global" > "$dir/payload/config/defaults/global.toml"
	runners=$(dirname "$global")/runners
	if [ -d "$runners" ]; then cp -R "$runners" "$dir/payload/config/defaults/"; fi
fi
for g in $games; do
	mkdir -p "$dir/payload/config/games"
	cp -R "$g"/. "$dir/payload/config/games/"
done
# Conty is already compressed: a plain tar extracts fastest.
tar -cf "$dir/payload.tar" -C "$dir/payload" .
hash=$(sha256sum "$dir/payload.tar" | cut -c1-16)

mkdir -p "$(dirname "$out")"
cat >"$out" <<STUB
#!/bin/sh
set -eu
base=\${STDG_BUNDLE_DIR:-\${XDG_CACHE_HOME:-\$HOME/.cache}/stdgames}
dir=\$base/bundle-$hash
if [ ! -x "\$dir/stdgames" ]; then
    mkdir -p "\$base"
    tmp=\$(mktemp -d "\$base/.extract.XXXXXX")
    line=\$(awk '/^__PAYLOAD__\$/ { print NR + 1; exit }' "\$0")
    tail -n +"\$line" "\$0" | tar -xf - -C "\$tmp"
    # Older bundles go: Conty is big.
    for old in "\$base"/bundle-*; do
        [ -e "\$old" ] && rm -rf "\$old"
    done
    mv "\$tmp" "\$dir"
fi
export PATH="\$dir:\$PATH" STDG_BIN="\$dir/stdgames"
# What a desktop entry opens: \$dir goes with the next version.
export STDG_BUNDLE="\$(realpath "\$0")"
[ -d "\$dir/config" ] && export STDG_CONFIG_DIR="\$dir/config"
[ -z "\${STDG_SERVER_CA:-}" ] && [ -f "\$dir/server-ca.crt" ] && export STDG_SERVER_CA="\$dir/server-ca.crt"
# No arguments: stdgames opens the UI.
exec "\$dir/stdgames" "\$@"
__PAYLOAD__
STUB
cat "$dir/payload.tar" >>"$out"
chmod 755 "$out"
echo "built $out ($(du -h "$out" | cut -f1))"
