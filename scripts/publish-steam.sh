#!/usr/bin/env bash
# Copies an up-to-date Steam client to shared storage, without logins, user
# data or games; clients/steam.toml shows it under each machine's own Steam dir.
#   publish-steam.sh [SRC] [DEST]
# SRC: a Steam dir that ran and updated (default: this machine's client).
# DEST: the shared dir; each publish is a new version, DEST/Steam points at it.
set -euo pipefail

src="${1:-/goinfre/$USER/stdgames/clients/steam/home/.local/share/Steam}"
dest="${2:-/sgoinfre/stdgames/clients/steam}"
keep="${KEEP:-2}"

[ -x "$src/steam.sh" ] || { echo "no Steam client in $src" >&2; exit 1; }
if [ -z "${FORCE:-}" ] && pgrep -u "$(id -u)" -f -- "${src%/}/" >/dev/null; then
	echo "Steam runs from $src: stop it first (stdgames client stop steam), or FORCE=1" >&2
	exit 1
fi

version="Steam-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$dest"
echo "copying $src to $dest/$version"
# Logins and cookies (config/, local.vdf, ssfn*), user data, games, logs, caches.
rsync -aH --delete \
	--exclude '/config/' --exclude '/userdata/' --exclude '/steamapps/' \
	--exclude '/local.vdf' --exclude '/registry.vdf' --exclude '/ssfn*' \
	--exclude '/logs/' --exclude '/dumps/' --exclude '/depotcache/' \
	--exclude '/appcache/httpcache/' --exclude '/.crash' \
	"$src"/ "$dest/$version.part"/
chmod -R a+rX,go-w "$dest/$version.part"
mv "$dest/$version.part" "$dest/$version"
# Running clients keep the version they mounted; new starts take this one.
ln -sfn "$version" "$dest/Steam.new" && mv -T "$dest/Steam.new" "$dest/Steam"

mapfile -t old < <(find "$dest" -maxdepth 1 -name 'Steam-*' -type d ! -name '*.part' | sort | head -n -"$keep")
for dir in "${old[@]}"; do
	echo "removing old $dir"
	rm -rf "$dir"
done
echo "published $(du -sh "$dest/$version" | cut -f1) as $dest/Steam"
