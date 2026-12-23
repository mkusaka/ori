# Sourced by lane.sh when LANE_IN=lima: a virtual machine takes the place of the
# container, and its disk that of the volumes. The steps are the same.
#
# The machine is described in lima.yaml and lives in .work/lima, apart from all
# others of the host. "lane.sh image" makes and starts it, "lane.sh stop" stops it.
LIMA_HOME=${ORI_WORK:-$root/.work}/lima
export LIMA_HOME
vm=ori
# The compiler of the image in the Dockerfile.
rust=rust-1.100.1-aarch64-unknown-linux-gnu
rust_sha256=480fe52727ce7372f0b2597c24e462bb3f25d1dc534a05c3e003cf7254e69153

# Without a network there is still a loopback interface, as in a container.
in_container () {
	network=$1 script=$2; shift 2
	case $network in
	none) isolate='unshare --net sh -c '\''ip link set lo up && exec "$@"'\'' sh' ;;
	*) isolate= ;;
	esac
	limactl shell --workdir / "$vm" sudo sh -c 'cd /ori && exec '"$isolate"' setpriv --reuid=tester --regid=tester \
		--init-groups --no-new-privs env -i HOME=/home/tester USER=tester LOGNAME=tester SHELL=/bin/sh LANG=C.UTF-8 \
		PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin TMPDIR=/var/tmp CARGO_HOME=/cargo ORI_WORK=/ori/.work "$@"' sh \
		JOBS="$jobs" ORI_COMMIT="$(git -C "$root" rev-parse HEAD)" sh -euc "$script" sh "$@"
}

# The commands of a RUN in the Dockerfile that begin with "$1".
run_of () {
	sed -n "/^RUN $1/,/[^\\\\]\$/{s/^RUN //;p;}" "$here/Dockerfile"
}

# Installs what the Dockerfile does, by the same commands, and the compiler.
make_image () {
	test ! -e "$LIMA_HOME/$vm" || die "$LIMA_HOME/$vm exists"
	grep -q "^FROM rust:$(echo "$rust" | cut -d- -f2)-slim-trixie@" "$here/Dockerfile" || die "the Dockerfile has another compiler"
	snapshot=$(sed -n 's/^ARG SNAPSHOT=//p' "$here/Dockerfile")
	mkdir -p "$LIMA_HOME"
	limactl start --tty=false --name "$vm" "$here/lima.yaml"
	{
		echo "set -eu; umask 022; SNAPSHOT=$snapshot"
		run_of 'set -eu'
		run_of useradd
		cat <<-EOF
		cd /var/tmp
		python3 -c 'import urllib.request as u; u.urlretrieve("https://static.rust-lang.org/dist/$rust.tar.xz", "rust.tar.xz")'
		echo "$rust_sha256  rust.tar.xz" | sha256sum -c
		mkdir rust && tar -xJf rust.tar.xz -C rust --strip-components=1
		./rust/install.sh --prefix=/usr/local --components=rustc,cargo,rust-std-aarch64-unknown-linux-gnu
		rm -rf rust rust.tar.xz
		EOF
	} | limactl shell --workdir / "$vm" sudo sh -c 'cat >/root/setup.sh && sh /root/setup.sh </dev/null'
	in_container none '
		rustc --version; python3 --version; nproc
		if command -v git; then echo >&2 "there is another Git"; exit 1; fi'
}

stop () {
	limactl stop "$vm"
}
