FROM rust:1.95-trixie
RUN apt-get update \
	&& apt-get install -y --no-install-recommends \
		libinput-dev libudev-dev libxkbcommon-dev libgbm-dev libfontconfig-dev mpd ffmpeg \
	&& rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy
ENV CARGO_TARGET_DIR=/src/target/pi
WORKDIR /src
