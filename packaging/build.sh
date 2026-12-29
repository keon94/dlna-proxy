#!/bin/bash
# Builds a release package into /dist. Runs in the container, started by the Makefile.
set -euo pipefail

export CARGO_HOME=/build/cargo CARGO_TARGET_DIR=/build/$1
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

build() {
    cargo build --locked --release --features tray --bin dlna-proxy-tray --target "$1"
}

case "$1" in
windows)
    target=x86_64-pc-windows-gnu
    build $target
    output=/dist/dlna-proxy-$version-windows-x86_64.msi
    # wixl only finds files next to the .wxs
    folder=$(mktemp -d)
    cp "$CARGO_TARGET_DIR/$target/release/dlna-proxy-tray.exe" LICENSE assets/dlna-proxy.ico packaging/dlna-proxy.wxs "$folder"
    (cd "$folder" && wixl --arch x64 -D Version="$version" -o "$output" dlna-proxy.wxs)
    ;;
linux)
    target=x86_64-unknown-linux-gnu
    build $target
    output=/dist/dlna-proxy-$version-linux-x86_64.AppImage

    app=$(mktemp -d)
    chmod 755 "$app"
    install -Dm755 "$CARGO_TARGET_DIR/$target/release/dlna-proxy-tray" "$app/usr/bin/dlna-proxy-tray"
    install -Dm644 LICENSE "$app/usr/share/doc/dlna-proxy/LICENSE"
    install -m644 assets/dlna-proxy-tray.desktop assets/dlna-proxy.svg "$app"
    install -m644 assets/dlna-proxy.png "$app/.DirIcon"
    ln -s usr/bin/dlna-proxy-tray "$app/AppRun"
    desktop-file-validate "$app/dlna-proxy-tray.desktop"

    mksquashfs "$app" /tmp/app.squashfs -root-owned -noappend -no-progress -comp zstd > /dev/null
    cat /opt/appimage-runtime /tmp/app.squashfs > "$output"
    chmod 755 "$output"
    ;;
*)
    echo "Usage: build.sh windows|linux" >&2
    exit 2
    ;;
esac

ls -l "$output"
