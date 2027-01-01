#!/bin/sh
# usage: sudo sh pi-setup.sh setup|share|status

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

addShareService() {
	addFile /usr/local/sbin/hi-pi-share <<-EOF
		#!/bin/sh
		# usage: hi-pi-share, or hi-pi-share test to only try the connection

		folder=/mnt/share
		link=/run/hi-pi-share/music
		proof=/run/hi-pi-share/readable
		options="ro,credentials=$share_dir/login,uid=$player_uid,gid=$player_uid,iocharset=utf8,soft,echo_interval=2"
	EOF
	cat >>/usr/local/sbin/hi-pi-share <<-'EOF'

		isMounted() {
			# Asking the folder itself would hang while its computer is off
			grep -q " $folder cifs " /proc/mounts
		}

		isAnswering() {
			timeout 3 bash -c ': <>"/dev/tcp/$0/445"' "$host" 2>/dev/null
		}

		isReadable() {
			# The free space always comes from the computer, but the Pi can answer for a folder from memory
			rm -f "$proof"
			{ stat -f "$folder" >/dev/null 2>&1 && touch "$proof"; } &
			# Even a killed check can hang, so this does not wait for it
			for _ in 1 2 3 4 5; do
				sleep 1
				[ ! -e "$proof" ] || return 0
			done
			return 1
		}

		connect() {
			isMounted || message=$(mount -t cifs -o "$options" "$address" "$folder" 2>&1) || return 1
			[ -L "$link" ] || { ln -s "$folder" "$link" && echo "connected to $address"; }
		}

		disconnect() {
			# The player must lose sight of the share first, or it could hang on it
			rm -f "$link"
			isMounted && umount -f -l "$folder" && echo "disconnected from $address"
		}

		read -r address </etc/hi-pi-share/address || exit 1
		host=${address#//}
		host=${host%%/*}

		if [ "$1" = test ]; then
			isAnswering || { echo "!! $host does not answer"; exit 1; }
			test_folder=$(mktemp -d)
			mount -t cifs -o "$options" "$address" "$test_folder" && ls "$test_folder" >/dev/null && umount "$test_folder"
			result=$?
			rmdir "$test_folder"
			exit "$result"
		fi

		trap 'disconnect; exit 0' INT TERM
		failures=0
		last_message=
		while true; do
			pause=3
			if isAnswering && { ! isMounted || isReadable; }; then
				failures=0
				if connect; then
					last_message=
				else
					# Many quick tries with a wrong password can lock the account
					pause=30
					[ "$message" = "$last_message" ] || echo "!! $message" | head -n 1
					last_message="$message"
				fi
			else
				failures=$((failures + 1))
				[ "$failures" -lt 2 ] || disconnect
			fi
			sleep "$pause" &
			wait $!
		done
	EOF
	chmod 755 /usr/local/sbin/hi-pi-share
	[ -d /mnt/share ] || { mkdir /mnt/share && record "folder /mnt/share"; }
	addFile /etc/systemd/system/hi-pi-share.service <<-EOF
		[Unit]
		Description=Network music share
		After=network.target
		ConditionPathExists=$share_dir/address

		[Service]
		ExecStart=/usr/local/sbin/hi-pi-share
		RuntimeDirectory=hi-pi-share
		Restart=always
		RestartSec=5

		[Install]
		WantedBy=multi-user.target
	EOF
	systemctl daemon-reload
	systemctl enable hi-pi-share.service
}

ask() {
	printf '%s: ' "$1" >&2
	read -r answer
	echo "$answer"
}

setShare() {
	[ -x /usr/local/sbin/hi-pi-share ] || _error "run make pi-setup first"
	share_host=$(ask "Computer with the music, such as macmini.local")
	share_name=$(ask "Name of the shared folder")
	share_user=$(ask "User name on that computer")
	stty -echo
	share_password=$(ask "Password")
	stty echo
	echo
	[ -n "$share_host" ] && [ -n "$share_name" ] && [ -n "$share_user" ] || _error "an answer was empty, so nothing was changed"

	old_dir=$(mktemp -d)
	[ ! -e "$share_dir/address" ] || cp -p "$share_dir/address" "$share_dir/login" "$old_dir/"
	record "folder $share_dir"
	mkdir -p "$share_dir"
	chmod 700 "$share_dir"
	echo "//$share_host/$share_name" >"$share_dir/address"
	(umask 077 && printf 'username=%s\npassword=%s\n' "$share_user" "$share_password" >"$share_dir/login")
	if ! /usr/local/sbin/hi-pi-share test; then
		rm -f "$share_dir/address" "$share_dir/login"
		[ ! -e "$old_dir/address" ] || cp -p "$old_dir/address" "$old_dir/login" "$share_dir/"
		rm -r "$old_dir"
		_error "could not open the share, so nothing was changed"
	fi
	rm -r "$old_dir"

	config="$(getent passwd "$player_user" | cut -d: -f6)/hi-pi/config.toml"
	if [ -f "$config" ] && ! grep -q '^path = "/run/hi-pi-share/music"' "$config"; then
		printf '\n[[sources]]\nname = "Network"\npath = "/run/hi-pi-share/music"\nis_network = true\n' >>"$config"
	fi
	sync
	systemctl restart hi-pi-share.service
	systemctl try-restart hi-pi.service
	_info "the share is connected, and the player is scanning it"
}

addSudoRule() {
	rule="$player_user ALL=(root) NOPASSWD: $2"
	# A mistake in this folder would stop sudo from working at all
	echo "$rule" | visudo -cqf - || _error "the sudo rule $1 is not valid"
	echo "$rule" | addFile "/etc/sudoers.d/$1"
	chmod 440 "/etc/sudoers.d/$1"
}

addTouchRotation() {
	addFile /usr/local/sbin/hi-pi-touch <<-'EOF'
		#!/bin/sh
		# usage: hi-pi-touch <config.toml>
		# Slint turns only the picture, and the matrix for 90 in its guide is the one for 270

		rotation=$(sed -n 's/^rotation *= *\([0-9]*\).*/\1/p' "$1")
		data_dir=$(sed -n 's/^data_dir *= *"\(.*\)".*/\1/p' "$1")
		cd "$(dirname "$1")" || exit 1
		if [ "$(cat "$data_dir/flip-screen" 2>/dev/null)" = on ]; then
			rotation=$(((${rotation:-0} + 180) % 360))
		fi
		case "$rotation" in
			90) matrix="0 1 0 -1 0 1" ;;
			180) matrix="-1 0 1 0 -1 1" ;;
			270) matrix="0 -1 1 1 0 0" ;;
			*) matrix="1 0 0 0 1 0" ;;
		esac
		mkdir -p /run/udev/rules.d
		echo "ENV{ID_INPUT_TOUCHSCREEN}==\"1\", ENV{LIBINPUT_CALIBRATION_MATRIX}=\"$matrix\"" >/run/udev/rules.d/90-hi-pi-touch.rules
		udevadm control --reload

		# The sensor sometimes does not answer while the Pi starts, and Linux tries only once
		for device in /sys/bus/i2c/devices/*-005d; do
			for attempt in 1 2 3 4 5; do
				[ ! -e "$device" ] || [ -e "$device/driver" ] && break
				echo "touch sensor missing, attempt $attempt"
				echo "${device##*/}" >/sys/bus/i2c/drivers/Goodix-TS/bind
				sleep 0.5
			done
			# Linux asks the sensor for the finger only 41 times per second, which makes scrolling lag
			for poll in "$device"/input/input*/poll; do
				[ ! -e "$poll" ] || echo 12 >"$poll"
			done
		done
		udevadm trigger --subsystem-match=input --action=change
		udevadm settle --timeout=3
	EOF
	chmod 755 /usr/local/sbin/hi-pi-touch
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
		# So that it stops before the share, or a scan during a shutdown forgets the network songs
		After=hi-pi-share.service

		[Service]
		User=$player_user
		WorkingDirectory=$player_home/hi-pi
		# Runs as root, and the player starts even if it fails
		ExecStartPre=-+/usr/local/sbin/hi-pi-touch $player_home/hi-pi/config.toml
		ExecStart=$player_home/hi-pi/hi-pi config.toml
		RuntimeDirectory=hi-pi
		Environment=SLINT_SCALE_FACTOR=2
		Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$player_uid/bus
		LimitRTPRIO=5
		# MPD quits when the player dies, and then saves an unfinished scan and forgets songs. This leaves it no time
		KillSignal=SIGKILL
		SuccessExitStatus=SIGKILL
		# For the web page on port 80
		AmbientCapabilities=CAP_NET_BIND_SERVICE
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
	# A second IPv6 address, from the router, makes Avahi see its own name as taken
	addFile /etc/systemd/network/10-hi-pi.network <<-'EOF'
		[Match]
		Name=eth0

		[Network]
		DHCP=ipv4
		IPv6AcceptRA=no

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
	# Without an IPv6 address in the answer, a Mac waits 5 seconds each time it looks up the name
	sed -i -e 's/^#*use-ipv6=.*/use-ipv6=no/' \
		-e 's/^#*publish-aaaa-on-ipv4=.*/publish-aaaa-on-ipv4=yes/' /etc/avahi/avahi-daemon.conf
	mkdir -p /etc/systemd/system/avahi-daemon.service.d
	# The same happens when the IPv6 address arrives while Avahi starts
	addFile /etc/systemd/system/avahi-daemon.service.d/hi-pi.conf <<-'EOF'
		[Service]
		ExecStartPre=-/bin/sh -c 'for n in $(seq 20); do ip -6 addr show dev eth0 scope link -tentative | grep -q inet6 && exit; sleep 0.5; done'
	EOF
	systemctl daemon-reload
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

slowClockSooner() {
	# The normal 50 keeps the processor at full speed for seconds after each small task
	addFile /etc/tmpfiles.d/hi-pi.conf <<-'EOF'
		w /sys/devices/system/cpu/cpufreq/ondemand/sampling_down_factor - - - - 1
	EOF
}

rotateBootText() {
	grep -q 'fbcon=rotate' "$1" && return
	record "boot text direction in $1"
	# 1 matches rotation = 90 in the config, and 3 matches 270
	sed -i '1s/$/ fbcon=rotate:1/' "$1"
}

# Keeps the player and the Tailscale login writable when the system is read-only
useDataPartition() {
	device=/dev/mmcblk0p3
	if [ ! -b "$device" ]; then
		_info "the card has no third partition, so the player stays on the system partition"
		return
	fi
	grep -q '^LABEL=hi-pi-data' /etc/fstab && return
	player_home=$(getent passwd "$player_user" | cut -d: -f6)
	if [ -z "$(blkid -s TYPE -o value "$device")" ]; then
		mkfs.ext4 -q -L hi-pi-data "$device" || _error "could not format $device"
	fi
	[ "$(blkid -s LABEL -o value "$device")" = hi-pi-data ] || _error "$device holds something else"
	record "data partition in /etc/fstab"
	mkdir -p /data "$player_home/hi-pi"
	mountpoint -q /data || mount -o noatime "$device" /data || _error "could not mount $device"
	systemctl stop hi-pi.service tailscaled.service
	rsync -a --delete "$player_home/hi-pi" /data/ && rsync -a --delete /var/lib/tailscale /data/ \
		|| _error "could not copy to $device"
	chown "$player_user:" /data/hi-pi
	# With these folders in /etc/fstab, the player and Tailscale do not start when the partition is damaged
	addFile /etc/systemd/system/hi-pi-data.service <<-EOF
		[Unit]
		Description=Folders on the data partition
		After=data.mount
		Before=hi-pi.service tailscaled.service

		[Service]
		Type=oneshot
		RemainAfterExit=yes
		ExecCondition=mountpoint -q /data
		ExecStart=mount --bind /data/hi-pi $player_home/hi-pi
		ExecStart=mount --bind /data/tailscale /var/lib/tailscale

		[Install]
		WantedBy=multi-user.target
	EOF
	echo "LABEL=hi-pi-data /data ext4 noatime,nofail,errors=remount-ro,x-systemd.device-timeout=10s 0 2" >>/etc/fstab
	systemctl daemon-reload
	systemctl enable --now hi-pi-data.service || _error "could not use the folders of $device"
	systemctl start tailscaled.service hi-pi.service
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
	addShareService
	reduceCardWrites
	disableUnused
	useNetworkd
	keepNetworkName
	installAirplay
	addTouchRotation
	slowClockSooner
	addPlayerService
	if [ ! -e "/var/lib/systemd/linger/$player_user" ]; then
		# The player tells the AirPlay receiver to stop through the message bus of this account
		record "linger $player_user"
		loginctl enable-linger "$player_user"
	fi
	useDataPartition
	rotateBootText /boot/firmware/cmdline.txt
	lockBoot
	_info "setup done, now restart the Pi, then run: make pi-tailscale and make deploy"
}

status() {
	[ -f "$added_file" ] || { _info "setup has changed nothing"; return; }
	_info "changes made by setup, from $added_file:"
	cat "$added_file"
}

packages="tailscale systemd-resolved mpd alsa-utils rsync cifs-utils libinput10 libxkbcommon0 libgbm1 libegl1 libgles2 libgl1-mesa-dri libfontconfig1 fonts-noto-core fonts-noto-cjk avahi-daemon libavahi-client3 libconfig11 libplist-2.0-4 libpopt0 libsodium23 libsoxr0"
state_dir=/var/lib/hi-pi-setup
added_file="$state_dir/added"
player_user="${SUDO_USER:-}"
[ "$(id -u)" -eq 0 ] && [ -n "$player_user" ] || _error "run this with sudo, from the account that runs the player"
player_uid=$(id -u "$player_user")
share_dir=/etc/hi-pi-share

case "$1" in
	setup) setup ;;
	share) setShare ;;
	status) status ;;
	*) _error "usage: sudo sh pi-setup.sh setup|share|status" ;;
esac
