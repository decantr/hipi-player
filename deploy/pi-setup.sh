#!/bin/sh
# usage: sudo sh pi-setup.sh setup|status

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

listPackages() {
	dpkg-query -W -f '${db:Status-Abbrev} ${binary:Package}\n' | sed -n 's/^ii  *//p' | sort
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

addTailscaleSource() {
	source_url=https://pkgs.tailscale.com/stable/debian/trixie
	key="$state_dir/key"
	list="$state_dir/list"
	curl -fsS -o "$key" "$source_url.noarmor.gpg" || _error "could not download the Tailscale key"
	curl -fsS -o "$list" "$source_url.tailscale-keyring.list" || _error "could not download the Tailscale source"
	addFile /usr/share/keyrings/tailscale-archive-keyring.gpg <"$key"
	addFile /etc/apt/sources.list.d/tailscale.list <"$list"
	rm "$key" "$list"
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
	[ "$result" -eq 0 ] || _error "could not install the packages"
}

addMusicMount() {
	[ -d /mnt/music ] || { mkdir /mnt/music && record "folder /mnt/music"; }
	# Drives reformatted on a Mac can keep old format markers, so the types are tried and not detected
	addFile /etc/systemd/system/hi-pi-music@.service <<-EOF
		[Unit]
		Description=Music drive %I
		BindsTo=dev-%i.device
		After=dev-%i.device

		[Service]
		Type=oneshot
		RemainAfterExit=yes
		ExecCondition=/bin/sh -c '! mountpoint -q /mnt/music'
		ExecStart=/bin/sh -c 'mount -o ro,uid=$player_uid,gid=$player_uid -t exfat,vfat /dev/%I /mnt/music || mount -o ro -t ext4 /dev/%I /mnt/music'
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

allowMusicSync() {
	addFile /usr/local/sbin/hi-pi-music <<-'EOF'
		#!/bin/sh
		# Unlocks the music drive until its input closes, so a lost connection locks it again

		lock() {
			sync
			for _ in 1 2 3 4 5 6 7 8 9 10; do
				mount -o remount,ro /mnt/music && echo "locked" && exit 0
				sleep 1
			done
			echo "!! could not lock the music drive"
			exit 1
		}

		mountpoint -q /mnt/music || { echo "!! no music drive is connected"; exit 1; }
		trap lock EXIT
		trap 'exit 1' HUP INT TERM
		mount -o remount,rw /mnt/music || exit 1
		echo "unlocked"
		timeout 12h cat >/dev/null
	EOF
	chmod 755 /usr/local/sbin/hi-pi-music
	addSudoRule 020_hi-pi-music '/usr/local/sbin/hi-pi-music ""'
}

addSudoRule() {
	rule="$player_user ALL=(root) NOPASSWD: $2"
	# A mistake in this folder would stop sudo from working at all
	echo "$rule" | visudo -cqf - || _error "the sudo rule $1 is not valid"
	echo "$rule" | addFile "/etc/sudoers.d/$1"
	chmod 440 "/etc/sudoers.d/$1"
}

addPlayerService() {
	player_home=$(getent passwd "$player_user" | cut -d: -f6)
	# A service of the login account starts seconds later, because it waits for the login system
	addFile /etc/systemd/system/hi-pi.service <<-EOF
		[Unit]
		Description=hi-pi touch player
		StartLimitIntervalSec=0
		ConditionPathExists=$player_home/hi-pi/hi-pi
		# Before the graphics driver is ready, Slint uses the wrong screen size and renderer
		Wants=dev-dri-renderD128.device
		After=dev-dri-renderD128.device

		[Service]
		User=$player_user
		WorkingDirectory=$player_home/hi-pi
		ExecStart=$player_home/hi-pi/hi-pi config.toml
		RuntimeDirectory=hi-pi
		Environment=SLINT_SCALE_FACTOR=2
		Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$player_uid/bus
		LimitRTPRIO=5
		Restart=always
		RestartSec=5

		[Install]
		WantedBy=multi-user.target
	EOF
	addSudoRule 030_hi-pi-restart '/usr/bin/systemctl restart hi-pi.service'
	systemctl daemon-reload
	systemctl enable hi-pi.service
}

installAirplay() {
	for program in nqptp shairport-sync; do
		record "file /usr/local/bin/$program"
		install -m 755 "$(dirname "$0")/$program" "/usr/local/bin/$program" || _error "could not install $program"
	done
	# AirPlay 2 needs its timing service on ports that normal programs cannot open
	addFile /etc/systemd/system/nqptp.service <<-'EOF'
		[Unit]
		Description=AirPlay timing
		After=network.target

		[Service]
		ExecStart=/usr/local/bin/nqptp
		DynamicUser=yes
		LimitRTPRIO=6
		AmbientCapabilities=CAP_NET_BIND_SERVICE
		Restart=always

		[Install]
		WantedBy=multi-user.target
	EOF
	systemctl daemon-reload
	systemctl enable nqptp.service
	systemctl restart nqptp.service
}

useNetworkd() {
	mkdir -p /etc/systemd/network /etc/systemd/networkd.conf.d /etc/systemd/resolved.conf.d
	# Without the client setting, the router sees a new device and gives it another address
	addFile /etc/systemd/network/10-hi-pi.network <<-'EOF'
		[Match]
		Name=eth0

		[Network]
		DHCP=yes

		[DHCPv4]
		ClientIdentifier=mac
	EOF
	# Tailscale adds its own routes, and networkd would remove them
	addFile /etc/systemd/networkd.conf.d/hi-pi.conf <<-'EOF'
		[Network]
		ManageForeignRoutes=no
		ManageForeignRoutingPolicyRules=no
	EOF
	# Avahi already answers for hi-pi.local
	addFile /etc/systemd/resolved.conf.d/hi-pi.conf <<-'EOF'
		[Resolve]
		MulticastDNS=no
		LLMNR=no
	EOF
	record "enable systemd-networkd"
	systemctl enable systemd-networkd.service
	record "disable NetworkManager"
	# Stopping it now would cut the connection that runs this script
	systemctl disable NetworkManager.service NetworkManager-dispatcher.service \
		NetworkManager-wait-online.service wpa_supplicant.service
}

keepNetworkName() {
	# An IPv6 address change just after a cable is replugged makes Avahi see its own name as taken
	record "no IPv6 in /etc/avahi/avahi-daemon.conf"
	sed -i -e 's/^#*use-ipv6=.*/use-ipv6=no/' \
		-e 's/^#*publish-aaaa-on-ipv4=.*/publish-aaaa-on-ipv4=no/' /etc/avahi/avahi-daemon.conf
	systemctl restart avahi-daemon.service
}

reduceCardWrites() {
	# A power cut during a write can damage the SD card, so swap stays in memory
	mkdir -p /etc/rpi/swap.conf.d
	addFile /etc/rpi/swap.conf.d/90-hi-pi.conf <<-'EOF'
		[Main]
		Mechanism=zram
	EOF
	mkdir -p /etc/systemd/system/tailscaled.service.d /etc/systemd/timesyncd.conf.d
	addFile /etc/systemd/system/tailscaled.service.d/hi-pi.conf <<-'EOF'
		[Service]
		Environment=TS_LOGS_DIR=/run/tailscale
	EOF
	# The first try comes before the network is up, and the default wait after it is 30 seconds
	addFile /etc/systemd/timesyncd.conf.d/hi-pi.conf <<-'EOF'
		[Time]
		ConnectionRetrySec=5
	EOF
	# The time is noted at every NTP check, and NTP sets it again after a power cut
	addFile /etc/systemd/system/var-lib-systemd-timesync.mount <<-'EOF'
		[Unit]
		Description=Saved clock time in memory
		Before=systemd-timesyncd.service

		[Mount]
		What=tmpfs
		Where=/var/lib/systemd/timesync
		Type=tmpfs
		Options=size=64k,mode=0755,nosuid,nodev,noexec

		[Install]
		WantedBy=systemd-timesyncd.service
	EOF
	systemctl daemon-reload
	systemctl enable --now var-lib-systemd-timesync.mount
	systemctl restart tailscaled systemd-timesyncd
	maskUnits apt-daily.timer apt-daily-upgrade.timer man-db.timer dpkg-db-backup.timer logrotate.timer
}

maskUnits() {
	for unit in "$@"; do
		record "mask $unit"
		systemctl mask --now "$unit"
	done
}

disableUnused() {
	# The imager's first boot tool otherwise rewrites its files at every start
	addFile /etc/cloud/cloud-init.disabled </dev/null
	maskUnits bluetooth.service e2scrub_all.timer e2scrub_reap.service rpi-eeprom-update.service
	record "mask mpris-proxy.service"
	systemctl --global mask mpris-proxy.service
}

unlockBoot() {
	mount -o remount,rw /boot/firmware || _error "could not unlock /boot/firmware"
}

lockBoot() {
	# The Pi cannot start without these files, and a power cut can damage a writable FAT partition
	if ! grep -qE '^[^#]+[[:space:]]/boot/firmware[[:space:]]+vfat[[:space:]]+([^[:space:]]+,)?ro[,[:space:]]' /etc/fstab; then
		record "read-only /boot/firmware"
		sed -i -E 's|^([^#]+[[:space:]]/boot/firmware[[:space:]]+vfat[[:space:]]+[^[:space:]]+)|\1,ro|' /etc/fstab
	fi
	if grep -qE '^[^#]+[[:space:]]/boot/firmware[[:space:]].*[[:space:]]2[[:space:]]*$' /etc/fstab; then
		record "no start check of /boot/firmware"
		sed -i -E 's|^([^#]+[[:space:]]/boot/firmware[[:space:]].*[[:space:]])2[[:space:]]*$|\10|' /etc/fstab
	fi
	sync
	mount -o remount,ro /boot/firmware || _error "could not lock /boot/firmware"
}

setup() {
	mkdir -p "$state_dir"
	touch "$added_file"
	unlockBoot
	maskMpd
	addTailscaleSource
	installPackages
	addMusicMount
	allowMusicSync
	reduceCardWrites
	disableUnused
	useNetworkd
	keepNetworkName
	installAirplay
	addPlayerService
	if [ ! -e "/var/lib/systemd/linger/$player_user" ]; then
		# The player tells the AirPlay receiver to stop through the message bus of this account
		record "linger $player_user"
		loginctl enable-linger "$player_user"
	fi
	lockBoot
	_info "setup done, now restart the Pi, then run: make pi-tailscale and make player-deploy"
}

status() {
	[ -f "$added_file" ] || { _info "setup has changed nothing"; return; }
	_info "changes made by setup, from $added_file:"
	cat "$added_file"
}

packages="tailscale systemd-resolved mpd alsa-utils rsync libinput10 libxkbcommon0 libgbm1 libegl1 libgles2 libgl1-mesa-dri libfontconfig1 fonts-noto-core fonts-noto-cjk avahi-daemon libavahi-client3 libconfig11 libplist-2.0-4 libpopt0 libsodium23 libsoxr0"
state_dir=/var/lib/hi-pi-setup
added_file="$state_dir/added"
player_user="${SUDO_USER:-}"
[ "$(id -u)" -eq 0 ] && [ -n "$player_user" ] || _error "run this with sudo, from the account that runs the player"
player_uid=$(id -u "$player_user")

case "$1" in
	setup) setup ;;
	status) status ;;
	*) _error "usage: sudo sh pi-setup.sh setup|status" ;;
esac
