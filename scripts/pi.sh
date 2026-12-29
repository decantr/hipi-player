#!/bin/sh
# usage: pi.sh <user@host> setup|share|status|tailscale|deploy|logs

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

runSetup() {
	# The AirPlay receiver keeps its own folder in /tmp under the name of its program
	ssh "$host" 'rm -rf /tmp/hi-pi-setup && mkdir /tmp/hi-pi-setup' || _error "could not prepare the Pi"
	scp -q deploy/pi-setup.sh "$host:/tmp/hi-pi-setup/" || _error "could not copy the setup script"
	if [ "$1" = setup ]; then
		scp -q target/airplay/nqptp target/airplay/shairport-sync "$host:/tmp/hi-pi-setup/" || _error "could not copy the AirPlay programs"
	fi
	ssh -t "$host" "sudo sh /tmp/hi-pi-setup/pi-setup.sh $1; rm -r /tmp/hi-pi-setup"
}

deploy() {
	ssh "$host" '[ -e /etc/systemd/system/hi-pi.service ] && mkdir -p hi-pi' \
		|| _error "run make pi-setup first"
	rsync -a target/pi/release/hi-pi "$host:hi-pi/" || _error "could not copy the player"
	rsync -a --ignore-existing config.example.toml "$host:hi-pi/config.toml" || _error "could not copy the config"
	ssh "$host" 'sync && sudo -n systemctl restart hi-pi.service && sleep 3 && systemctl --no-pager -n 5 status hi-pi'
}

host="$1"
cd "$(dirname "$0")/.." || exit 1

case "$2" in
	setup | share | status) runSetup "$2" ;;
	tailscale) ssh -t "$host" 'sudo tailscale up' ;;
	deploy) deploy ;;
	logs) ssh "$host" 'journalctl -u hi-pi -n 50 --no-pager' ;;
	*) _error "usage: pi.sh <user@host> setup|share|status|tailscale|deploy|logs" ;;
esac
