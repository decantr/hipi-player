FROM debian:trixie-slim
RUN apt-get update \
	&& apt-get install -y --no-install-recommends \
		build-essential git ca-certificates autoconf automake libtool pkg-config systemd-dev xxd \
		libpopt-dev libconfig-dev libasound2-dev libavahi-client-dev libssl-dev libsoxr-dev \
		libplist-dev libplist-utils libsodium-dev uuid-dev libgcrypt-dev libglib2.0-dev \
		libavutil-dev libavcodec-dev libavformat-dev libswresample-dev \
	&& rm -rf /var/lib/apt/lists/*
# Both must use the same shared memory version, so change them together
RUN git clone -q --depth 1 --branch 1.2.9 https://github.com/mikebrady/nqptp /nqptp \
	&& cd /nqptp && autoreconf -fi && ./configure && make -j4
RUN git clone -q --depth 1 --branch 5.9 https://github.com/mikebrady/shairport-sync /shairport-sync \
	&& cd /shairport-sync && autoreconf -fi \
	&& ./configure --sysconfdir=/etc --with-alsa --with-avahi --with-ssl=openssl --with-soxr \
		--with-metadata --with-dbus-interface --with-mpris-interface --with-airplay-2 \
	&& make -j4
RUN mkdir /out && cp /nqptp/nqptp /shairport-sync/shairport-sync /out/ && strip /out/*
