#!/bin/sh
# Turn target/deb/*.deb into a flat, signed apt repository in target/apt.
# Its files are uploaded as release assets, so apt reads them from
# https://github.com/<repo>/releases/latest/download.
# Needs APT_SIGNING_KEY (armored private key without a passphrase) and REPO_URL.
set -eu
: "${APT_SIGNING_KEY:?set the APT_SIGNING_KEY secret, see README.md}"
: "${REPO_URL:?set REPO_URL}"

out=target/apt
rm -rf "$out"
mkdir -p "$out"
cp target/deb/*.deb "$out/"

GNUPGHOME=$(mktemp -d)
export GNUPGHOME
trap 'gpgconf --kill all; rm -rf "$GNUPGHOME"' EXIT
printf '%s\n' "$APT_SIGNING_KEY" | gpg --batch --quiet --import

cd "$out"
apt-ftparchive packages . > Packages
apt-ftparchive -o APT::FTPArchive::Release::Origin=media-manager \
    -o APT::FTPArchive::Release::Label=media-manager release . > "$GNUPGHOME/Release"
gpg --batch --quiet --clearsign -o InRelease "$GNUPGHOME/Release"

# One file for users to install: repository address plus the public key.
{
    printf 'Types: deb\nURIs: %s\nSuites: ./\nArchitectures: %s\nSigned-By:\n' \
        "$REPO_URL" "$(dpkg --print-architecture)"
    gpg --batch --armor --export | sed 's/^$/./; s/^/ /'
} > media-manager.sources
