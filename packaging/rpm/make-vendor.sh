#!/usr/bin/env bash
# Build the vendor tarball for the RPM (Source1). Needs network; run it BEFORE the
# RPM build, never inside it. Usage: make-vendor.sh <source-tree> <out.tar.xz>
set -euo pipefail
src=$(readlink -f "$1"); out=$(readlink -f "$2")
cd "$src"
rm -rf vendor-rpm
# The in-tree vendor/floem fork stays as source; only registry and git crates are vendored.
cargo vendor --locked --versioned-dirs=false vendor-rpm >/dev/null
# Drop bundled copies of system libraries (Fedora policy). Their checksum files must be emptied.
for d in vendor-rpm/libgit2-sys/libgit2 vendor-rpm/openssl-src vendor-rpm/libz-sys/src/zlib; do
  rm -rf "$d"
done
for c in libgit2-sys openssl-src libz-sys; do
  [ -f "vendor-rpm/$c/.cargo-checksum.json" ] && python3 - "$c" <<'PY'
import json,sys
p=f"vendor-rpm/{sys.argv[1]}/.cargo-checksum.json"
j=json.load(open(p)); j["files"]={}; json.dump(j,open(p,"w"))
PY
done
mv vendor-rpm vendor-crates
tar --sort=name --mtime=@0 --owner=0 --group=0 -cJf "$out" vendor-crates
sha256sum "$out"
