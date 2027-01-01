#!/usr/bin/env bash
# Builds release packages. Run inside the matching build environment:
#
#   packaging/build.sh deb-appimage   on Ubuntu 22.04  -> dist/*.deb, dist/*.AppImage
#   packaging/build.sh rpm            on Fedora 41     -> dist/*.rpm
#   packaging/build.sh dolphin-plugin on Debian 13     -> target/plugins/drivedeck-badges-<arch>.so
#
# Run dolphin-plugin first: the other targets put its Dolphin badge plugin into their packages
# (built once on the oldest Plasma 6 base, Qt 6.8, it loads on every newer one). Without it they
# build without Dolphin badges, unless REQUIRE_PLUGIN=1 (the release workflow) makes that an error.
#
# Packages are built for the machine it runs on: x86_64 (amd64) or aarch64 (arm64).
#
# packaging/build-in-containers.sh runs both with podman or docker; the GitHub workflow uses
# the same targets. The OneDrive Client for Linux (abraunegg/onedrive) is not included: the app
# uses the one installed on the system, so it keeps getting updates from its own packages.
set -euo pipefail

# A custom tag also requires its trusted LINUXDEPLOY_SHA256 in the build environment.
LINUXDEPLOY_TAG="${LINUXDEPLOY_TAG:-1-alpha-20251107-1}"
APP=drivedeck
APPSTREAM_ID=io.github.sweatshopking.DriveDeck
OLD_APP=linux-onedrive-gui # the name before 0.5.0

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${CARGO_TARGET_DIR:-$ROOT/target}/package-work"
DIST="$ROOT/dist"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
BIN="$TARGET/release/$APP"
TAILNET="$TARGET/release/drivedeck-tailnet"
ARCH="$(uname -m)" # x86_64 or aarch64: the names linuxdeploy, AppImage and rpm use
case "$ARCH" in
    x86_64) DEB_ARCH=amd64 ;;
    aarch64) DEB_ARCH=arm64 ;;
    *) echo "error: unsupported architecture $ARCH" >&2; exit 1 ;;
esac
mkdir -p "$WORK" "$DIST"
PLUGIN="$ROOT/target/plugins/drivedeck-badges-$ARCH.so"

log() { printf '\n==> %s\n' "$*"; }

install_deps_ubuntu() {
    log "Installing build dependencies (apt)"
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends \
        ca-certificates curl git make gcc g++ pkg-config file dpkg-dev unzip \
        xz-utils libdbus-1-dev \
        libfontconfig1-dev libfreetype-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
        libx11-dev libxcursor-dev libxrandr-dev libxi-dev libgl1-mesa-dev libegl1-mesa-dev \
        desktop-file-utils appstream >/dev/null
}

install_deps_fedora() {
    log "Installing build dependencies (dnf)"
    dnf install -y -q \
        ca-certificates curl git make gcc gcc-c++ pkgconf-pkg-config file rpm-build unzip \
        xz dbus-devel \
        fontconfig-devel freetype-devel libxkbcommon-devel libxkbcommon-x11-devel wayland-devel \
        libX11-devel libXcursor-devel libXrandr-devel libXi-devel mesa-libGL-devel mesa-libEGL-devel \
        desktop-file-utils >/dev/null
}

install_deps_debian_kf6() {
    log "Installing build dependencies for the Dolphin plugin (apt)"
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq --no-install-recommends ca-certificates g++ make cmake extra-cmake-modules \
        qt6-base-dev libkf6kio-dev dbus python3-gi >/dev/null
}

# The Dolphin badge plugin, then its headless test: loaded the way Dolphin loads overlay plugins,
# answered by a stand-in for the tray's badge service.
build_dolphin_plugin() {
    log "Building the Dolphin badge plugin"
    local b="$WORK/dolphin" t="$WORK/dolphin-test"
    rm -rf "$b" "$t"
    cmake -S "$ROOT/plugins/dolphin" -B "$b" -DCMAKE_BUILD_TYPE=Release >/dev/null
    cmake --build "$b" >/dev/null
    cmake -S "$ROOT/plugins/dolphin/test" -B "$t" >/dev/null
    cmake --build "$t" >/dev/null
    log "Testing it"
    dbus-run-session -- sh -c "python3 '$ROOT/plugins/dolphin/test/fake-badges.py' & sleep 2; QT_PLUGIN_PATH='$b/bin' '$t/badges-test'"
    install -Dm644 "$b/bin/kf6/overlayicon/drivedeck-badges.so" "$PLUGIN"
    ls -la "$PLUGIN"
}

# Copies the Dolphin plugin to $1 (a folder), if it was built.
stage_plugin() {
    if [ -f "$PLUGIN" ]; then
        install -Dm644 "$PLUGIN" "$1/drivedeck-badges.so"
    elif [ "${REQUIRE_PLUGIN:-}" = 1 ]; then
        echo "error: $PLUGIN is missing (run packaging/build.sh dolphin-plugin first)" >&2
        exit 1
    else
        echo "warning: no Dolphin plugin ($PLUGIN): building without Dolphin badges" >&2
    fi
}

install_rust() {
    if ! command -v cargo >/dev/null; then
        log "Installing Rust"
        curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal >/dev/null
    fi
    # shellcheck disable=SC1091
    source "${CARGO_HOME:-$HOME/.cargo}/env"
}

# Go, for tailnet/: the distributions' own are too old. From Go's own module server, by its checksum.
install_go() {
    GO_VERSION=1.27.5
    local sum
    case "$DEB_ARCH" in
        amd64) sum=4759eb3a2fe575e774414e1d470f4ba6306dabcd41721064d788ef09836a1476 ;;
        arm64) sum=925e6c32e83fc4081e5728484cfb43feefb530e39d38ee355a9753dba7d0993e ;;
    esac
    local name="v0.0.1-go$GO_VERSION.linux-$DEB_ARCH" go="$WORK/go-$GO_VERSION"
    if [ ! -x "$go/bin/go" ]; then
        log "Getting Go $GO_VERSION"
        curl -fsSL -o "$WORK/go.zip" "https://proxy.golang.org/golang.org/toolchain/@v/$name.zip"
        echo "$sum  $WORK/go.zip" | sha256sum -c --quiet -
        rm -rf "$go" "$WORK/go-unpacked"
        unzip -q "$WORK/go.zip" -d "$WORK/go-unpacked"
        mv "$WORK/go-unpacked/golang.org/toolchain@$name" "$go"
        chmod +x "$go"/bin/* "$go"/pkg/tool/*/*
        rm -rf "$WORK/go.zip" "$WORK/go-unpacked"
    fi
    export PATH="$go/bin:$PATH" GOTOOLCHAIN=local GOFLAGS=-modcacherw
}

# The connection to a Nextcloud that's only on Tailscale (a program of its own, with nothing it needs from the system).
build_tailnet() {
    log "Building drivedeck-tailnet"
    "$ROOT/tailnet/build.sh" "$TAILNET" "$WORK/TAILNET-LICENSES.txt"
}

build_app() {
    log "Building $APP $VERSION"
    cargo build --release --locked
}

# Lays out the installed file tree shared by the .deb and .rpm.
stage_tree() {
    local dest="$1" qt_plugins="$2" # the distribution's Qt 6 plugin folder
    rm -rf "$dest"
    install -Dm755 "$BIN" "$dest/usr/bin/$APP"
    # the name before 0.5.0: login entries of earlier versions start it, and the app then moves
    # them (and the rest of the user's setup) to the new name
    ln -s "$APP" "$dest/usr/bin/$OLD_APP"
    # "Install it for me": the installer, and a polkit action that words its password prompt
    install -Dm755 "$ROOT/packaging/install-client" "$dest/usr/libexec/$APP/install-client"
    install -Dm755 "$TAILNET" "$dest/usr/libexec/$APP/drivedeck-tailnet"
    install -Dm644 "$WORK/TAILNET-LICENSES.txt" "$dest/usr/share/licenses/$APP/TAILNET-LICENSES.txt"
    install -Dm644 "$ROOT/packaging/$APPSTREAM_ID.policy" "$dest/usr/share/polkit-1/actions/$APPSTREAM_ID.policy"
    install -Dm644 "$ROOT/packaging/$APP.desktop" "$dest/usr/share/applications/$APP.desktop"
    install -Dm644 "$ROOT/packaging/$APPSTREAM_ID.metainfo.xml" "$dest/usr/share/metainfo/$APPSTREAM_ID.metainfo.xml"
    install -Dm644 "$ROOT/assets/$APP.svg" "$dest/usr/share/icons/hicolor/scalable/apps/$APP.svg"
    # (no PNG beside it: at large sizes that would win over the user's own copy in the colour they chose)
    install -Dm644 "$ROOT/assets/$APP-symbolic.svg" "$dest/usr/share/icons/hicolor/scalable/apps/$APP-symbolic.svg"
    for f in "$ROOT"/assets/icons/hicolor/scalable/status/*.svg; do
        install -Dm644 "$f" "$dest/usr/share/icons/hicolor/scalable/status/$(basename "$f")"
    done
    install -Dm644 "$ROOT/packaging/$APP-servicemenu.desktop" "$dest/usr/share/kio/servicemenus/$APP.desktop"
    chmod 755 "$dest/usr/share/kio/servicemenus/$APP.desktop"
    install -Dm644 "$ROOT/packaging/$APP-servicemenu-office.desktop" "$dest/usr/share/kio/servicemenus/$APP-office.desktop"
    chmod 755 "$dest/usr/share/kio/servicemenus/$APP-office.desktop"
    install -Dm644 "$ROOT/packaging/io.github.sweatshopking.DriveDeck.search-provider.ini" \
        "$dest/usr/share/gnome-shell/search-providers/io.github.sweatshopking.DriveDeck.search-provider.ini"
    install -Dm644 "$ROOT/LICENSE" "$dest/usr/share/licenses/$APP/LICENSE"
    install -Dm644 "$ROOT/packaging/THIRD-PARTY.md" "$dest/usr/share/doc/$APP/THIRD-PARTY.md"
    # Dolphin (Plasma 6) badges; harmless elsewhere: nothing else loads it
    stage_plugin "$dest$qt_plugins/kf6/overlayicon"
}

build_deb() {
    log "Packaging .deb"
    local stage="$WORK/deb"
    stage_tree "$stage" "/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)/qt6/plugins"
    mkdir -p "$stage/DEBIAN" "$WORK/debian"
    # dpkg-shlibdeps needs a debian/control to exist; it only reads the package name from it
    printf 'Source: %s\n\nPackage: %s\nArchitecture: %s\n' "$APP" "$APP" "$DEB_ARCH" >"$WORK/debian/control"
    local linked
    linked="$(cd "$WORK" && dpkg-shlibdeps -O "$stage/usr/bin/$APP" 2>/dev/null | sed 's/^shlibs:Depends=//')"
    # libraries the window opens at runtime (dlopen), which shlibdeps can't see
    local runtime="libxkbcommon0, libxkbcommon-x11-0, libegl1, libwayland-client0, libwayland-egl1, libx11-6, libxcursor1, libxrandr2, libxi6, systemd, xdg-utils"
    cat >"$stage/DEBIAN/control" <<EOF
Package: $APP
Version: $VERSION
Section: net
Priority: optional
Architecture: $DEB_ARCH
Maintainer: sweatshopking <336541686+sweatshopking@users.noreply.github.com>
Depends: $linked, $runtime
Recommends: onedrive (>= 2.5.0), kdialog | zenity
Provides: $OLD_APP
Conflicts: $OLD_APP
Replaces: $OLD_APP
Homepage: https://github.com/sweatshopking/DriveDeck
Description: DriveDeck for OneDrive: the easiest, most complete way to use OneDrive on Linux
 A friendly front end for the OneDrive Client for Linux (abraunegg/onedrive),
 which does the syncing and is installed separately. Sign in, choose folders,
 set sync times, pause, see what synced and share links, without using the
 command line.
EOF
    dpkg-deb --root-owner-group --build "$stage" "$DIST/${APP}_${VERSION}_${DEB_ARCH}.deb" >/dev/null
    dpkg-deb --info "$DIST/${APP}_${VERSION}_${DEB_ARCH}.deb" | sed -n '/Depends/p'
}

# Lists the distribution packages (and exact versions) that the libraries copied into an AppImage
# came from, so anyone can get the matching source, as their (L)GPL licenses ask.
bundled_sources() {
    local appdir="$1" lib pkg distro
    # read only the name: sourcing os-release would overwrite our own VERSION
    distro="$(. /etc/os-release && echo "$PRETTY_NAME")"
    echo "Libraries copied unmodified from $distro into this AppImage."
    echo "Their copyright and license files are in usr/share/doc/<package>/ inside the AppImage."
    echo "Source for each is available from https://launchpad.net/ubuntu/+source/<source>/<version>"
    echo "or with: apt-get source <source>=<version>"
    echo
    echo "source version"
    for lib in "$appdir"/usr/lib/*.so*; do
        pkg="$(dpkg -S "*/$(basename "$lib")" 2>/dev/null | head -1 | cut -d: -f1)" || true
        [ -n "$pkg" ] && dpkg-query -W -f='${source:Package} ${source:Version}\n' "$pkg"  || true
    done | sort -u
}

build_appimage() {
    log "Packaging AppImage"
    local appdir="$WORK/AppDir"
    rm -rf "$appdir"
    mkdir -p "$appdir/usr/share/icons/hicolor/scalable/status"
    cp "$ROOT"/assets/icons/hicolor/scalable/status/*.svg "$appdir/usr/share/icons/hicolor/scalable/status/"
    install -Dm644 "$ROOT/packaging/$APPSTREAM_ID.metainfo.xml" "$appdir/usr/share/metainfo/$APPSTREAM_ID.metainfo.xml"
    install -Dm644 "$ROOT/LICENSE" "$appdir/usr/share/licenses/$APP/LICENSE"
    install -Dm644 "$ROOT/packaging/THIRD-PARTY.md" "$appdir/usr/share/doc/$APP/THIRD-PARTY.md"
    # (`drivedeck --tailnet` starts it there; in usr/bin, linuxdeploy would try to patch it)
    install -Dm755 "$TAILNET" "$appdir/usr/libexec/$APP/drivedeck-tailnet"
    install -Dm644 "$WORK/TAILNET-LICENSES.txt" "$appdir/usr/share/licenses/$APP/TAILNET-LICENSES.txt"
    # offered from App settings, installed for everyone with one password prompt
    stage_plugin "$appdir/usr/share/$APP"
    local expected_sha256
    if [ "$LINUXDEPLOY_TAG" = "1-alpha-20251107-1" ]; then
        case "$ARCH" in
            x86_64) expected_sha256="c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d" ;;
            aarch64) expected_sha256="620095110d693282b8ebeb244a95b5e911cf8f65f76c88b4b47d16ae6346fcff" ;;
            *) echo "error: no pinned linuxdeploy checksum for $ARCH" >&2; return 1 ;;
        esac
    else
        expected_sha256="${LINUXDEPLOY_SHA256:-}"
    fi
    if [[ ! "$expected_sha256" =~ ^[[:xdigit:]]{64}$ ]]; then
        echo "error: set LINUXDEPLOY_SHA256 to the trusted SHA-256 for linuxdeploy $LINUXDEPLOY_TAG" >&2
        return 1
    fi
    expected_sha256="${expected_sha256,,}"
    local ld="$WORK/linuxdeploy-$ARCH-$expected_sha256.AppImage"
    if [ ! -f "$ld" ]; then
        local download
        download="$(mktemp "$WORK/linuxdeploy-$ARCH.XXXXXX")"
        if ! curl -fsSL -o "$download" "https://github.com/linuxdeploy/linuxdeploy/releases/download/$LINUXDEPLOY_TAG/linuxdeploy-$ARCH.AppImage"; then
            rm -f "$download"
            echo "error: failed to download linuxdeploy for $ARCH" >&2
            return 1
        fi
        local downloaded_sha256
        downloaded_sha256="$(sha256sum "$download" | cut -d ' ' -f1)"
        if [ "$downloaded_sha256" != "$expected_sha256" ]; then
            rm -f "$download"
            echo "error: linuxdeploy checksum mismatch for $ARCH (expected $expected_sha256, got $downloaded_sha256)" >&2
            return 1
        fi
        chmod +x "$download"
        mv "$download" "$ld"
    fi
    local actual_sha256
    actual_sha256="$(sha256sum "$ld" | cut -d ' ' -f1)"
    if [ "$actual_sha256" != "$expected_sha256" ]; then
        echo "error: cached linuxdeploy checksum mismatch for $ARCH (expected $expected_sha256, got $actual_sha256)" >&2
        return 1
    fi
    chmod +x "$ld"
    # containers have no FUSE, so let the tool unpack itself
    export APPIMAGE_EXTRACT_AND_RUN=1
    # The window opens these with dlopen, so linuxdeploy can't find them by itself; bundle them
    # (with libxcb-xkb, which linuxdeploy pulls in), as not every system has libxkbcommon-x11.
    local multiarch
    multiarch="$(dpkg-architecture -qDEB_HOST_MULTIARCH)"
    local dlopened=(--library "/usr/lib/$multiarch/libxkbcommon.so.0" --library "/usr/lib/$multiarch/libxkbcommon-x11.so.0")
    (
        cd "$WORK"
        LDAI_OUTPUT="$DIST/DriveDeck-${VERSION}-${ARCH}.AppImage" \
            "$ld" --appdir "$appdir" \
            --executable "$BIN" "${dlopened[@]}" \
            --desktop-file "$ROOT/packaging/$APP.desktop" \
            --icon-file "$ROOT/assets/$APP.svg" >"$WORK/linuxdeploy.log" 2>&1 || { tail -40 "$WORK/linuxdeploy.log"; exit 1; }
        bundled_sources "$appdir" >"$appdir/usr/share/licenses/$APP/BUNDLED-LIBRARIES.txt"
        LDAI_OUTPUT="$DIST/DriveDeck-${VERSION}-${ARCH}.AppImage" \
            "$ld" --appdir "$appdir" --output appimage >>"$WORK/linuxdeploy.log" 2>&1 || { tail -40 "$WORK/linuxdeploy.log"; exit 1; }
    )
    ls -la "$DIST"/*-"$ARCH".AppImage
}

build_rpm() {
    log "Packaging .rpm"
    local stage="$WORK/rpm-root"
    stage_tree "$stage" /usr/lib64/qt6/plugins
    local top="$WORK/rpmbuild"
    rm -rf "$top"
    mkdir -p "$top"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}
    local plugin_file=""
    [ -f "$stage/usr/lib64/qt6/plugins/kf6/overlayicon/drivedeck-badges.so" ] &&
        plugin_file=/usr/lib64/qt6/plugins/kf6/overlayicon/drivedeck-badges.so
    sed -e "s/@VERSION@/$VERSION/" -e "s|@PLUGIN@|$plugin_file|" "$ROOT/packaging/$APP.spec.in" >"$top/SPECS/$APP.spec"
    rpmbuild -bb --quiet \
        --define "_topdir $top" \
        --define "stage $stage" \
        "$top/SPECS/$APP.spec"
    cp "$top"/RPMS/"$ARCH"/*.rpm "$DIST/"
    rpm -qp --requires "$DIST"/*."$ARCH".rpm | grep -v '^rpmlib' | tr '\n' ' '
    echo
}

case "${1:-}" in
    deb-appimage)
        [ "${SKIP_DEPS:-}" = 1 ] || install_deps_ubuntu
        install_rust
        install_go
        build_app
        build_tailnet
        build_deb
        build_appimage
        ;;
    dolphin-plugin)
        [ "${SKIP_DEPS:-}" = 1 ] || install_deps_debian_kf6
        build_dolphin_plugin
        ;;
    rpm)
        [ "${SKIP_DEPS:-}" = 1 ] || install_deps_fedora
        install_rust
        install_go
        build_app
        build_tailnet
        build_rpm
        ;;
    *)
        echo "usage: $0 dolphin-plugin|deb-appimage|rpm" >&2
        exit 2
        ;;
esac
log "Done: $(ls "$DIST")"
