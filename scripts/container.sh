#!/bin/sh
# usage: container.sh build|test|airplay

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

buildImage() {
	docker build -q --platform linux/arm64 -t "$1" - <"$2" >/dev/null || _error "could not build the container"
}

buildAirplay() {
	buildImage hi-pi-airplay deploy/airplay.Dockerfile
	mkdir -p target/airplay
	docker run --rm --platform linux/arm64 hi-pi-airplay tar -C /out -cf - . | tar -C target/airplay -xf -
}

runCargo() {
	buildImage hi-pi-build deploy/Dockerfile
	docker run --rm --platform linux/arm64 -v "$PWD:/src" -v hi-pi-cargo:/usr/local/cargo/registry hi-pi-build "$@"
}

cd "$(dirname "$0")/.." || exit 1
docker info >/dev/null 2>&1 || _error "Docker is not running, try: colima start"

case "$1" in
	build) runCargo cargo build --release ;;
	test) runCargo sh -c 'cargo clippy --all-targets -- -D warnings && cargo test -- --include-ignored' ;;
	airplay) buildAirplay ;;
	*) _error "usage: container.sh build|test|airplay" ;;
esac
