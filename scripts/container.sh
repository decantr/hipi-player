#!/bin/sh
# usage: container.sh build|test

_error() {
	echo "!! $(date -u "+%F %T") : $1"
	exit 1
}

runCargo() {
	docker run --rm --platform linux/arm64 -v "$PWD:/src" -v hi-pi-cargo:/usr/local/cargo/registry hi-pi-build "$@"
}

cd "$(dirname "$0")/.." || exit 1
docker info >/dev/null 2>&1 || _error "Docker is not running, try: colima start"
docker build -q --platform linux/arm64 -t hi-pi-build - <deploy/Dockerfile >/dev/null \
	|| _error "could not build the container"

case "$1" in
	build) runCargo cargo build --release ;;
	test) runCargo sh -c 'cargo clippy --all-targets -- -D warnings && cargo test -- --include-ignored' ;;
	*) _error "usage: container.sh build|test" ;;
esac
