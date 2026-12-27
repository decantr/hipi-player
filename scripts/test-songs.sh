#!/bin/sh
# usage: test-songs.sh <folder>

_info() {
	echo ":: $(date -u "+%F %T") : $1"
}

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

makeSong() {
	ffmpeg -nostdin -y -v error -f lavfi -i "color=c=$5:size=640x360" -frames:v 1 "$cover" \
		|| _error "could not make the cover for $1"
	ffmpeg -nostdin -y -v error \
		-f lavfi -i "sine=frequency=$4:duration=20" -i "$cover" \
		-map 0:a -map 1:v -c:v copy -disposition:v attached_pic \
		-af volume=-20dB -metadata "title=$2" -metadata "artist=$3" -metadata "genre=$6" \
		-metadata "album=$7" -metadata "track=$8" \
		"$folder/$1" || _error "could not make $1"
}

folder="$1"
[ -n "$folder" ] || _error "usage: test-songs.sh <folder>"
command -v ffmpeg >/dev/null || _error "ffmpeg is not installed"
mkdir -p "$folder"
cover="$(mktemp -d)/cover.jpg"
trap 'rm -rf "$(dirname "$cover")"' EXIT

makeSong one.mp3 "Blue Tone" "The Sines" 220 steelblue "Jazz" "Tones" 2/2
makeSong two.mp3 "Green Tone" "The Sines" 262 seagreen "Jazz" "Tones" 1/2
makeSong three.m4a "A Much Longer Title That Needs More Than One Line" "Low Pass Filter" 294 indianred "Drum & Bass"
makeSong four.mp3 "Quoted" "Someone" 330 goldenrod "Rock \"n\" Roll"
makeSong five.mp3 "No Genre Here" "Unknown" 349 slategray ""
# ffmpeg cannot write cover art to Opus files
ffmpeg -nostdin -y -v error -f lavfi -i "sine=frequency=392:duration=20" -af volume=-20dB \
	-metadata "title=Opus Tone" -metadata "artist=The Sines" -metadata "genre=Electronic" "$folder/six.opus" \
	|| _error "could not make six.opus"
_info "songs written to $folder"
