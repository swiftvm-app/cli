#!/bin/sh
# Builds QEMU, which runs Windows machines, from sources whose checksums are known, as one program
# that needs no libraries beyond the system's, with the UEFI firmware it boots: <folder>/qemu-system-<arch>
# and <folder>/edk2-*.fd. Releases publish them (.github/workflows/qemu.yml), and machines download
# them into the cache the first time they need them.
#
# glib, pixman and libslirp, which QEMU needs, are built first as static libraries. Without pixman
# QEMU has no screendump, and the host can't see a Windows machine's screen. On Linux the program is
# fully static, built in an Alpine container for this computer's processor, with Docker, unless this
# runs in Alpine already. On a Mac it uses the system's libraries alone and is signed, ad hoc
# unless SIGN_IDENTITY names a certificate, with the entitlement that Hypervisor.framework needs.
# Needs a C compiler, meson, ninja, pkg-config, Python 3.11 or later and bzip2.
# Usage: scripts/build-qemu.sh <folder>
set -eu
qemu_version=11.1.4
qemu_sha256=2ec793f6eb71425797906837e05f7539df2ba580810d5bcfcbb06f2dc9b07458
glib_version=2.90.2
glib_sha256=edf473b4f5ee70a31d2410622ee605dc4a2c8c46dbc0ec53c9abbaf3960232fd
pixman_version=0.46.4
pixman_sha256=d09c44ebc3bd5bee7021c79f922fe8fb2fb57f7320f55e97ff9914d2346a591c
slirp_version=4.9.8
slirp_sha256=8e6419aba575d9b35a188ae3c1f2c4ba5140469100823561122bd890e5b94bae
alpine=alpine:3.22
[ $# = 1 ] || { echo "usage: $0 <folder>" >&2; exit 2; }
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$1"
out=$(cd "$1" && pwd)

case $(uname -m) in
    arm64 | aarch64) arch=aarch64 ;;
    x86_64 | amd64) arch=x86_64 ;;
    *) echo "build-qemu: no Windows machines on $(uname -m)" >&2; exit 1 ;;
esac

# Linux builds in Alpine, whose C library links statically.
if [ "$(uname)" = Linux ] && [ ! -e /etc/alpine-release ]; then
    command -v docker >/dev/null || { echo "build-qemu: docker isn't installed" >&2; exit 1; }
    docker run --rm -v "$root:/source:ro" -v "$out:/out" -e OWNER="$(id -u):$(id -g)" "$alpine" sh -euc '
        trap "chown -R \"\$OWNER\" /out" EXIT
        apk add --no-cache -q build-base meson ninja-build pkgconf python3 bzip2 perl bash \
            linux-headers zlib-dev zlib-static curl tar xz git >/dev/null
        sh /source/scripts/build-qemu.sh /out
    '
    exit 0
fi

sha256() {
    if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}
fetch() { # <url> <file> <sha256>
    curl -fsSL -o "$2" "$1"
    [ "$(sha256 "$2")" = "$3" ] || { echo "build-qemu: the checksum of $2 is wrong" >&2; exit 1; }
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
prefix=$work/prefix
cd "$work"

# pkg-config that gives what static libraries need too.
mkdir -p bin
cat > bin/pkg-config <<EOF
#!/bin/sh
exec $(command -v pkg-config || command -v pkgconf) --static "\$@"
EOF
chmod +x bin/pkg-config
export PATH="$work/bin:$PATH"
export PKG_CONFIG_PATH="$prefix/lib/pkgconfig"
export PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig:${PKG_CONFIG_LIBDIR:-/usr/lib/pkgconfig:/usr/share/pkgconfig}"

static="--default-library=static --libdir=lib --buildtype=release"
# Runs a step of the build, and shows what it said only if it fails.
quiet() {
    "$@" > "$work/step.log" 2>&1 || { tail -n 60 "$work/step.log" >&2; exit 1; }
}

fetch "https://download.gnome.org/sources/glib/${glib_version%.*}/glib-$glib_version.tar.xz" glib.tar.xz "$glib_sha256"
tar xf glib.tar.xz
# pcre2, libffi and, on a Mac, libintl come from the wraps that glib's source has, whose own
# checksums meson checks.
quiet meson setup glib-build "glib-$glib_version" --prefix="$prefix" $static \
    --force-fallback-for=pcre2,libffi \
    -Dtests=false -Dintrospection=disabled -Dnls=disabled -Dman-pages=disabled \
    -Ddocumentation=false -Dsysprof=disabled -Dlibmount=disabled -Dselinux=disabled -Dxattr=false
quiet meson install -C glib-build

fetch "https://cairographics.org/releases/pixman-$pixman_version.tar.gz" pixman.tar.gz "$pixman_sha256"
tar xzf pixman.tar.gz
quiet meson setup pixman-build "pixman-$pixman_version" --prefix="$prefix" $static \
    -Dtests=disabled -Ddemos=disabled -Dgtk=disabled -Dlibpng=disabled
quiet meson install -C pixman-build

fetch "https://gitlab.freedesktop.org/slirp/libslirp/-/archive/v$slirp_version/libslirp-v$slirp_version.tar.gz" slirp.tar.gz "$slirp_sha256"
tar xzf slirp.tar.gz
quiet meson setup slirp-build "libslirp-v$slirp_version" --prefix="$prefix" $static
quiet meson install -C slirp-build

fetch "https://download.qemu.org/qemu-$qemu_version.tar.xz" qemu.tar.xz "$qemu_sha256"
tar xf qemu.tar.xz
case $(uname) in
    Darwin) set -- --enable-hvf ;;
    Linux) set -- --enable-kvm --static ;;
esac
[ "$arch" = aarch64 ] && set -- "$@" --enable-fdt=internal
# QEMU's configure reads TOML, which Python has done by itself since 3.11. A Mac's own Python is older.
python=
for candidate in python3.15 python3.14 python3.13 python3.12 python3.11 python3; do
    if command -v "$candidate" >/dev/null && "$candidate" -c 'import tomllib' 2>/dev/null; then
        python=$(command -v "$candidate")
        break
    fi
done
[ -n "$python" ] || { echo "build-qemu: QEMU needs Python 3.11 or later" >&2; exit 1; }
set -- --python="$python" "$@"
mkdir qemu-build
cd qemu-build
quiet "../qemu-$qemu_version/configure" --prefix="$prefix" --target-list="$arch-softmmu" \
    --without-default-features --disable-docs --disable-tools --disable-werror \
    --enable-slirp --enable-pixman "$@"
quiet make -j"$(getconf _NPROCESSORS_ONLN)"
quiet make install
cd "$work"

program=qemu-system-$arch
cp "$prefix/bin/$program" "$out/$program"
case $arch in
    aarch64) firmware="edk2-aarch64-code.fd edk2-arm-vars.fd" ;;
    x86_64) firmware="edk2-x86_64-code.fd edk2-i386-vars.fd" ;;
esac
for file in $firmware; do
    cp "$prefix/share/qemu/$file" "$out/$file"
done
if [ "$(uname)" = Darwin ]; then
    identity=${SIGN_IDENTITY:--}
    set -- --sign "$identity" --force --options runtime --entitlements "$root/config/qemu.entitlements"
    [ "$identity" = - ] || set -- --timestamp "$@"
    # codesign refuses a file that has extended attributes, which a copy may have picked up.
    xattr -c "$out/$program"
    codesign "$@" "$out/$program"
    # Nothing but the system's libraries.
    if otool -L "$out/$program" | tail -n +2 | grep -v -e '^\s*/usr/lib/' -e '^\s*/System/'; then
        echo "build-qemu: $program links libraries that a Mac doesn't have" >&2
        exit 1
    fi
fi
echo "$out/$program"
