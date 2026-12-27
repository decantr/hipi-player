#!/bin/sh
# usage: music-sync.sh <user@host> <folder>

_info() {
	echo ":: $(date -u "+%F %T") : $1"
}

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

isUnlocking() {
	kill -0 "$holder" 2>/dev/null && ! grep -q '^unlocked' "$work/log"
}

host="$1"
folder="$2"
[ -n "$host" ] && [ -n "$folder" ] || _error "usage: make music-sync FROM=<folder with songs>"
case "$folder" in
	\~/*) folder="$HOME/${folder#\~/}" ;;
esac
[ -d "$folder" ] || _error "$folder is not a folder"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkfifo "$work/hold"
# The Pi keeps the drive writable only while this connection is open
ssh "$host" 'sudo -n /usr/local/sbin/hi-pi-music' <"$work/hold" >"$work/log" 2>&1 &
holder=$!
exec 3>"$work/hold"
while isUnlocking; do sleep 1; done
grep -q '^unlocked' "$work/log" || _error "could not unlock the music drive: $(cat "$work/log")"

_info "copying new songs from $folder to $host"
rsync -rtv --modify-window=2 --exclude '.*' "$folder/" "$host:/mnt/music/" 3>&-
result=$?
exec 3>&-
wait "$holder"
grep -q '^locked' "$work/log" || _error "the music drive may still be unlocked, restart the Pi: $(cat "$work/log")"
ssh "$host" 'touch "/run/user/$(id -u)/hi-pi/rescan"' || _error "the songs were copied, but the scan did not start. Press Scan on the screen"
[ "$result" -eq 0 ] || _error "some songs were not copied, see the messages above"
_info "done, the drive is locked again and the player is scanning"
