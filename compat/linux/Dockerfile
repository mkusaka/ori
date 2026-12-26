# The environment of the Linux lane: what upstream v2.98.0 and ori need to be
# built and tested, with the libraries of the macOS build (libcurl, expat, zlib,
# iconv from the C library, pcre2). Neither of them is part of the image.
#
# Everything is pinned: the compiler by the digest of the image, the packages by
# the date of the archive.
FROM rust:1.100.1-slim-trixie@sha256:bdf548b9314415469f081d13981d641e7720fb716ca288af2006993cdf8fd819

ARG SNAPSHOT=20261220T000000Z
RUN set -eu; \
	rm -f /etc/apt/sources.list.d/*; \
	for suite in trixie trixie-updates; do \
		echo "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/$SNAPSHOT $suite main"; \
	done >/etc/apt/sources.list; \
	echo "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian-security/$SNAPSHOT trixie-security main" \
		>>/etc/apt/sources.list; \
	apt-get update; \
	DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends --allow-downgrades \
		gcc make libc6-dev pkg-config gettext \
		libcurl4-openssl-dev libexpat1-dev libpcre2-dev libssl-dev zlib1g-dev \
		perl liberror-perl libcgi-pm-perl libio-pty-perl libauthen-sasl-perl libemail-valid-perl \
		libio-socket-ssl-perl libnet-smtp-ssl-perl \
		python3 apache2 curl gnupg openssl openssh-client less locales procps unzip zip \
		acl gpgsm iproute2 libxml2-utils netcat-openbsd time; \
	printf 'en_US.UTF-8 UTF-8\nis_IS.UTF-8 UTF-8\nis_IS ISO-8859-1\nde_DE.UTF-8 UTF-8\nde_DE ISO-8859-1\nja_JP.UTF-8 UTF-8\npl_PL.UTF-8 UTF-8\n' >/etc/locale.gen; locale-gen; \
	rm -rf /var/lib/apt/lists/*; \
	! command -v git

# Root can read and write everything, which makes upstream skip tests. The
# directories become volumes, which take over the owner. GnuPG puts its sockets
# into /run/user, as the paths of the tests are too long for a socket. Without it,
# upstream skips the tests of signatures. In a virtual machine /run is empty after
# a start, and systemd-tmpfiles makes the directory again.
RUN useradd --create-home --uid 1000 tester && \
	install -d /run/user && install -d -m 700 -o tester -g tester /run/user/1000 && \
	mkdir -p /etc/tmpfiles.d && echo 'd /run/user/1000 0700 tester tester' >/etc/tmpfiles.d/ori.conf && \
	mkdir -p /ori/.work /cargo && chown -R tester:tester /ori /cargo
ENV CARGO_HOME=/cargo LANG=C.UTF-8 ORI_WORK=/ori/.work
USER tester
WORKDIR /ori
