#!/bin/sh
# usage: pi.sh <user@host> setup|status|tailscale|deploy|logs

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

runSetup() {
	scp -q deploy/pi-setup.sh "$host:/tmp/hi-pi-setup.sh" || _error "could not copy the setup script"
	if [ "$1" = setup ]; then
		scp -q target/airplay/nqptp target/airplay/shairport-sync "$host:/tmp/" || _error "could not copy the AirPlay programs"
	fi
	ssh -t "$host" "sudo sh /tmp/hi-pi-setup.sh $1; rm -f /tmp/hi-pi-setup.sh /tmp/nqptp /tmp/shairport-sync"
}

deploy() {
	ssh "$host" 'command -v mpd >/dev/null && mkdir -p hi-pi .config/systemd/user' \
		|| _error "run make pi-setup first"
	rsync -a target/pi/release/hi-pi "$host:hi-pi/" || _error "could not copy the player"
	rsync -a --ignore-existing config.example.toml "$host:hi-pi/config.toml" || _error "could not copy the config"
	rsync -a deploy/hi-pi.service "$host:.config/systemd/user/" || _error "could not copy the service"
	ssh "$host" 'sync && systemctl --user daemon-reload && systemctl --user enable -q hi-pi && systemctl --user restart hi-pi && sleep 3 && systemctl --user --no-pager -n 5 status hi-pi'
}

host="$1"
cd "$(dirname "$0")/.." || exit 1

case "$2" in
	setup | status) runSetup "$2" ;;
	tailscale) ssh -t "$host" 'sudo tailscale up' ;;
	deploy) deploy ;;
	logs) ssh "$host" 'journalctl _SYSTEMD_USER_UNIT=hi-pi.service -n 50 --no-pager' ;;
	*) _error "usage: pi.sh <user@host> setup|status|tailscale|deploy|logs" ;;
esac
