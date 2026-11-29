#!/bin/sh
set -eu
umask 022

package=media-manager
app_id=id.local.MediaManager
version=$(awk -F '"' '
    /^[[:space:]]*\[package\][[:space:]]*$/ { in_package = 1; next }
    /^[[:space:]]*\[/ { in_package = 0 }
    in_package && /^[[:space:]]*version[[:space:]]*=/ { print $2; exit }
' Cargo.toml)
case "$version" in
    ''|*[!0-9A-Za-z.+-]*)
        printf '%s\n' 'Could not read a package version from Cargo.toml.' >&2
        exit 1
        ;;
esac
architecture=$(dpkg --print-architecture)
stage="target/deb/${package}_${version}_${architecture}"
deb="$stage.deb"

CARGO_TARGET_DIR=target cargo build --release

rm -rf "$stage"
install -d -m 0755 \
    "$stage/DEBIAN" \
    "$stage/usr/bin" \
    "$stage/usr/share/applications" \
    "$stage/usr/share/icons/hicolor/scalable/apps" \
    "$stage/usr/share/doc/$package"
install -m 0755 -s "target/release/$package" "$stage/usr/bin/$package"
install -m 0644 "data/$app_id.desktop" "$stage/usr/share/applications/$app_id.desktop"
install -m 0644 "data/icons/$app_id.svg" "$stage/usr/share/icons/hicolor/scalable/apps/$app_id.svg"

cat > "$stage/usr/share/doc/$package/copyright" <<'EOF'
Media Manager
Copyright: Media Manager contributors.
The source tree does not specify a license.
EOF

cat > "$stage/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -eu

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q || true
fi
EOF
chmod 0755 "$stage/DEBIAN/postinst"
install -m 0755 "$stage/DEBIAN/postinst" "$stage/DEBIAN/postrm"

installed_size=$(du -sk "$stage" | cut -f1)
cat > "$stage/DEBIAN/control" <<EOF
Package: $package
Version: $version
Architecture: $architecture
Maintainer: Media Manager <noreply@example.com>
Section: graphics
Priority: optional
Installed-Size: $installed_size
Depends: libgtk-4-1 (>= 4.12), libadwaita-1-0 (>= 1.5), libmpv2, libgtk-4-media-gstreamer, gstreamer1.0-plugins-good, gstreamer1.0-libav, ffmpeg, libc6, libgl1 | libegl1
Description: Photo and video manager
 Browse folders with photo and video thumbnails, organize media into albums
 and tags, and play videos with the integrated mpv player.
EOF

dpkg-deb --build --root-owner-group "$stage" "$deb"
printf '%s\n' "$deb"
