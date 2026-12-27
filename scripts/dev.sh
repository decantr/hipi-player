#!/bin/sh
# usage: dev.sh run|copy <mac>

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

makeTestFiles() {
	[ -d dev/music ] || sh scripts/test-songs.sh dev/music || exit 1
	[ ! -d dev/asound ] || return 0
	mkdir -p dev/asound/Audio dev/asound/PS100
	touch dev/asound/Audio/usbid dev/asound/PS100/usbid
	printf ' 0 [Audio]: USB-Audio - SA9123 USB Audio\n 1 [PS100]: USB-Audio - SMSL PS100\n' >dev/asound/cards
}

copyToMac() {
	[ -n "$mac" ] || _error "set MAC, for example: make player-mac MAC=m4"
	# Tailscale SSH always exits 0, so check the output
	ssh "$mac" 'export PATH=/opt/homebrew/bin:$PATH; command -v mpd' | grep -q mpd \
		|| _error "mpd is missing on $mac, run: make mac-setup MAC=$mac"
	cargo build --release || exit 1
	ssh "$mac" 'mkdir -p hi-pi-player/dev'
	rsync -a target/release/hi-pi "$mac:hi-pi-player/" || _error "could not copy the player"
	rsync -a dev/music dev/asound "$mac:hi-pi-player/dev/" || _error "could not copy the test files"
	rsync -a --ignore-existing config.dev.toml "$mac:hi-pi-player/" || _error "could not copy the config"
	ssh -t "$mac" 'cd hi-pi-player && PATH=/opt/homebrew/bin:$PATH HI_PI_ASOUND=dev/asound ./hi-pi config.dev.toml'
}

mac="$2"
cd "$(dirname "$0")/.." || exit 1

case "$1" in
	run) makeTestFiles && HI_PI_ASOUND=dev/asound cargo run -- config.dev.toml ;;
	copy) makeTestFiles && copyToMac ;;
	*) _error "usage: dev.sh run|copy <mac>" ;;
esac
