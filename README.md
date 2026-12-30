# hipi-player

A music player for a Raspberry Pi with a touch screen and a USB DAC. It plays local files, and works without the internet.
Use case for this is a simple walk up, click and go music player.

- Plays songs from a USB drive and/or from a shared folder on the network
- Browse by genre, artist, album or playlist
- Works as an AirPlay 2 receiver. The latest of AirPlay and local music wins
- Web page to control the music, search, make playlists and change settings
- Switches between USB DACs for messing around with audio equipment
- Safe to unplug: the music drive is read-only so power loss has minimal impact

It is written in Rust with [Slint](https://slint.dev), and uses [MPD](https://www.musicpd.org) and [Shairport Sync](https://github.com/mikebrady/shairport-sync) for the sound.

## Set up a Pi

This needs a Raspberry Pi with 64-bit Raspberry Pi OS Lite (Debian Trixie), and Docker on your computer to build for it. It is tested on a Pi 3.

```sh
make pi-setup
# or make pi-setup HOST=admin@hi-pi.local
make deploy
# or make deploy HOST=admin@hi-pi.local
```

| Command | Action |
|---|---|
| `make pi-setup` | Install packages and set up the USB drive. Asks for the Pi password. Run it once |
| `make pi-share` | Connect a music folder shared by another computer. Asks for its login |
| `make pi-tailscale` | Connect the Pi to Tailscale. Prints a link to approve it |
| `make pi-status` | Show everything `pi-setup` changed |
| `make deploy` | Build the player, copy it to the Pi and restart it |
| `make logs` | Show its latest log lines |
| `make music-sync FROM=~/Music/songs` | Copy new songs to the USB drive in the Pi, then scan. Never deletes songs |

- Any USB drive works, in exFAT, FAT32 or ext4, only uses one if multiple are connected
- Everything is in `~/hi-pi` on the Pi. `make deploy` does not replace `~/hi-pi/config.toml`.
- The boot files are read-only. Before a system update, or a change to `/boot/firmware`, run `sudo mount -o remount,rw /boot/firmware` on the Pi

## Config

[config.example.toml](config.example.toml) explains each setting. Change `~/hi-pi/config.toml` on the Pi, then run `make deploy`.

- DAC names, order and levels are in `[[dacs]]`
	- change `level` if the dac has unusual audio levels
	- set `has_pops` if the dac is popping on song change
- `airplay_name` is the name in the AirPlay list, remove to disable
- The screen turns off after `sleep_minutes` without music or touch

## Macos Development

This needs [mise](https://mise.jdx.dev), `ffmpeg` and `mpd`. `make bootstrap` installs Rust with mise, and `make mac-setup` installs `mpd`.

The commands are tasks in [mise.toml](mise.toml), so `mise run test` does the same as `make test`.

| Command | Action |
|---|---|
| `make run` | Run it with test songs and two pretend DACs. Sound plays on the Mac output |
| `make test` | Lint and test it |
| `make test-pi` | Lint and test it in a container with the same Debian and MPD as the Pi |
| `make shots` | Save pictures of each screen in `dev/shots` |
| `make mac-run MAC=name` | Copy it to another Mac over SSH and open it there |
| `make mac-setup` | Install `mpd` with Homebrew and log every package it adds. Add `MAC=name` for another Mac |
| `make mac-status` | Show that log |
| `make mac-teardown` | Remove the logged packages and `~/hi-pi-player` |

To use other music, change `path` in `config.dev.toml`.

## Licence

[GPL-3.0-only](LICENSE). Slint is used under the same licence.

Some icons are from Google's [Material Icons](https://github.com/google/material-design-icons), under the Apache License 2.0. AirPlay is a trademark of Apple Inc. Tailscale is a trademark of Tailscale Inc. This project is not connected to either company.
