#!/bin/sh
# Sync to VM, build + test there, print only errors/warnings and test summary.
set -e
VM=${VM:?set VM=user@host}
cd "$(dirname "$0")"
rsync -az --delete --exclude target ./ "$VM:media-manager/"
ssh "$VM" '. ~/.cargo/env; cd media-manager && cargo build --color never 2>&1 | grep -E -A6 "^(error|warning)" | head -120; cargo test --color never 2>&1 | grep -E "^(test result|error|failures)" | head -20'
