#!/bin/sh
# usage: mac-setup.sh setup|teardown|status

_info() {
	echo ":: $(date -u "+%F %T") : $1"
}

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

listFormulae() {
	brew list --formula -1 </dev/null | sort
}

setup() {
	if command -v mpd >/dev/null; then
		_info "mpd is already installed, nothing changed"
		return
	fi
	mkdir -p "$state_dir"
	listFormulae >"$state_dir/before"
	brew install mpd </dev/null
	listFormulae | comm -13 "$state_dir/before" - >>"$added_file"
	rm "$state_dir/before"
	command -v mpd >/dev/null || _error "mpd was not installed, run teardown to undo"
	_info "setup done"
	status
}

teardown() {
	if pgrep -f "hi-pi config.dev.toml" >/dev/null; then
		_error "close the player first"
	fi
	if [ -s "$added_file" ]; then
		# shellcheck disable=SC2046
		brew uninstall --formula $(cat "$added_file") </dev/null \
			|| _error "Homebrew could not remove everything, the undo log is kept"
	fi
	rm -f "$added_file"
	[ ! -d "$state_dir" ] || rmdir "$state_dir"
	rm -rf "$HOME/hi-pi-player"
	_info "teardown done"
}

status() {
	if [ -s "$added_file" ]; then
		_info "packages added by setup, from $added_file:"
		cat "$added_file"
	else
		_info "setup has added no packages"
	fi
	[ ! -d "$HOME/hi-pi-player" ] || _info "player copy: $HOME/hi-pi-player"
}

PATH="/opt/homebrew/bin:$PATH"
# Homebrew must not upgrade, clean up or remove packages that are not in the undo log
export PATH HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_AUTOREMOVE=1
state_dir="$HOME/.local/state/hi-pi"
added_file="$state_dir/brew-added"
command -v brew >/dev/null || _error "Homebrew is not installed"

case "$1" in
	setup) setup ;;
	teardown) teardown ;;
	status) status ;;
	*) _error "usage: mac-setup.sh setup|teardown|status" ;;
esac
