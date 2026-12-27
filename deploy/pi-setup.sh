#!/bin/sh
# usage: sudo sh pi-setup.sh setup|teardown|status

_info() {
	echo ":: $(date -u "+%F %T") : $1"
}

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

record() {
	grep -qxF "$1" "$added_file" || echo "$1" >>"$added_file"
}

listAdded() {
	sed -n "s/^$1 //p" "$added_file"
}

listPackages() {
	dpkg-query -W -f '${db:Status-Abbrev} ${binary:Package}\n' | sed -n 's/^ii  *//p' | sort
}

runAsUser() {
	runuser -u "$player_user" -- env "XDG_RUNTIME_DIR=/run/user/$(id -u "$player_user")" "$@"
}

addFile() {
	if [ -e "$1" ] && ! grep -qxF "file $1" "$added_file"; then
		_error "$1 already exists and was not made by this script"
	fi
	record "file $1"
	cat >"$1"
}

maskMpd() {
	# The player runs its own MPD, and the packaged one would take the same port
	record "mask mpd"
	systemctl mask mpd.service mpd.socket
	systemctl --global mask mpd.service mpd.socket
}

installPackages() {
	apt-get update || _error "could not update the package list"
	listPackages >"$state_dir/before"
	# shellcheck disable=SC2086
	DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends $packages
	result=$?
	listPackages | comm -13 "$state_dir/before" - | while read -r name; do
		record "package $name"
	done
	rm "$state_dir/before"
	[ "$result" -eq 0 ] || _error "could not install the packages, run teardown to undo"
}

addMusicMount() {
	[ -d /mnt/music ] || { mkdir /mnt/music && record "folder /mnt/music"; }
	# Drives reformatted on a Mac can keep old format markers, so the types are tried and not detected
	addFile /etc/systemd/system/hi-pi-music@.service <<-'EOF'
		[Unit]
		Description=Music drive %I
		BindsTo=dev-%i.device
		After=dev-%i.device

		[Service]
		Type=oneshot
		RemainAfterExit=yes
		ExecCondition=/bin/sh -c '! mountpoint -q /mnt/music'
		ExecStart=/bin/mount -o ro -t exfat,vfat,ext4 /dev/%I /mnt/music
		ExecStop=/bin/umount -l /mnt/music
	EOF
	addFile /etc/udev/rules.d/90-hi-pi-music.rules <<-'EOF'
		# The excluded partition type is the EFI partition that macOS adds
		ACTION!="remove", SUBSYSTEM=="block", ENV{DEVTYPE}=="partition", ENV{ID_BUS}=="usb", ENV{ID_PART_ENTRY_TYPE}!="c12a7328-f81f-11d2-ba4b-00a0c93ec93b", TAG+="systemd", ENV{SYSTEMD_WANTS}+="hi-pi-music@%k.service"
	EOF
	systemctl daemon-reload
	udevadm control --reload
	udevadm trigger --subsystem-match=block
}

setup() {
	mkdir -p "$state_dir"
	touch "$added_file"
	maskMpd
	installPackages
	addMusicMount
	if [ ! -e "/var/lib/systemd/linger/$player_user" ]; then
		# Lets the player start at boot, before anyone logs in
		record "linger $player_user"
		loginctl enable-linger "$player_user"
	fi
	_info "setup done, now run: make player-deploy"
}

teardown() {
	[ -f "$added_file" ] || _error "nothing to undo, $added_file does not exist"
	runAsUser systemctl --user disable --now hi-pi.service
	rm -rf "$player_home/hi-pi" "$player_home/.config/systemd/user/hi-pi.service" "$player_home/.config/systemd/user/hi-pi.service.d"
	systemctl stop 'hi-pi-music@*.service'
	listAdded file | while read -r path; do rm -f "$path"; done
	listAdded folder | while read -r path; do rmdir "$path"; done
	systemctl daemon-reload
	udevadm control --reload
	names=$(listAdded package)
	if [ -n "$names" ]; then
		# shellcheck disable=SC2086
		apt-get purge -y $names || _error "could not remove the packages, the undo log is kept"
	fi
	if grep -qxF "mask mpd" "$added_file"; then
		systemctl unmask mpd.service mpd.socket
		systemctl --global unmask mpd.service mpd.socket
	fi
	listAdded linger | while read -r name; do loginctl disable-linger "$name"; done
	rm -r "$state_dir"
	_info "teardown done"
}

status() {
	[ -f "$added_file" ] || { _info "setup has changed nothing"; return; }
	_info "changes made by setup, from $added_file:"
	cat "$added_file"
}

packages="mpd alsa-utils rsync libinput10 libxkbcommon0 libgbm1 libegl1 libgles2 libgl1-mesa-dri libfontconfig1 fonts-noto-core fonts-noto-cjk"
state_dir=/var/lib/hi-pi-setup
added_file="$state_dir/added"
player_user="${SUDO_USER:-}"
[ "$(id -u)" -eq 0 ] && [ -n "$player_user" ] || _error "run this with sudo, from the account that runs the player"
player_home=$(getent passwd "$player_user" | cut -d: -f6)
[ -n "$player_home" ] || _error "no home folder for $player_user"

case "$1" in
	setup) setup ;;
	teardown) teardown ;;
	status) status ;;
	*) _error "usage: sudo sh pi-setup.sh setup|teardown|status" ;;
esac
