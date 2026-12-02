#!/usr/bin/env bash
# Runs INSIDE a clean fedora container (see .github/workflows/rpm-build.yml).
# Vendoring needs network and happens first; the rpmbuild step itself is offline
# (unshare -n) to prove the build does not fetch anything.
set -uo pipefail
git config --global --add safe.directory '*'
out=/work/rpm-out; mkdir -p "$out"
exec > >(tee "$out/build.log") 2>&1
cat /etc/os-release | sed -n '1,3p'
dnf -y -q install --skip-unavailable --setopt=install_weak_deps=False \
  rpm-build rpmdevtools rpmlint cargo-rpm-macros rust cargo gcc gcc-c++ clang cmake git tar xz python3 \
  openssl-devel "pkgconfig(libgit2)" "pkgconfig(zlib)" libxkbcommon-x11-devel libxcb-devel wayland-devel vulkan-loader-devel fontconfig-devel \
  desktop-file-utils libappstream-glib 2>&1 | tail -15
echo "== packages that did not install"
for p in rpm-build rpmdevtools rpmlint cargo-rpm-macros rust cargo gcc gcc-c++ clang cmake git tar xz python3 \
  openssl-devel "pkgconfig(libgit2)" "pkgconfig(zlib)" libxkbcommon-x11-devel libxcb-devel wayland-devel vulkan-loader-devel fontconfig-devel \
  desktop-file-utils libappstream-glib; do rpm -q --whatprovides "$p" >/dev/null 2>&1 || echo "MISSING $p"; done
echo "== libgit2 candidates"; dnf -q repoquery 'libgit2*' 2>&1 | sort -u | head -10
echo "== toolchain"; rustc --version; cargo --version
msrv=$(sed -n 's/^rust-version *= *"\(.*\)"/\1/p' /work/src/Cargo.toml | head -1)
echo "project MSRV $msrv"
if ! printf '%s\n%s\n' "$msrv" "$(rustc --version | awk '{print $2}')" | sort -V -C; then
  echo "FINDING: Fedora rustc $(rustc --version | awk '{print $2}') is older than project MSRV $msrv"
  echo "$msrv" > "$out/MSRV_BLOCKER"
fi
cd /work/src
commit=$(git rev-parse HEAD); short=${commit:0:8}
rm -rf ~/rpmbuild; rpmdev-setuptree
git archive --format=tar.gz --prefix="editor.izdrail.com-$commit/" -o ~/rpmbuild/SOURCES/editor.izdrail.com-$short.tar.gz HEAD
bash packaging/rpm/make-vendor.sh /work/src ~/rpmbuild/SOURCES/gravity-editor-$short-vendor.tar.xz || { echo "VENDOR FAILED"; exit 1; }
rm -rf vendor-crates
sed "s/^%global commit .*/%global commit      $commit/" packaging/rpm/gravity-editor.spec > ~/rpmbuild/SPECS/gravity-editor.spec
echo "== rpmlint spec"; rm -rf /tmp/lint && mkdir /tmp/lint && cp ~/rpmbuild/SPECS/gravity-editor.spec /tmp/lint/ && (cd /tmp/lint && rpmlint gravity-editor.spec) 2>&1 | tee "$out/rpmlint-spec.txt"
echo "== licenses of vendored crates"; (cd /work/src && cargo metadata --locked --format-version 1 2>/dev/null | python3 -c '
import json,sys,collections
m=json.load(sys.stdin); c=collections.Counter(p.get("license") or "NONE" for p in m["packages"])
for k,v in c.most_common(): print(v,k)' | tee "$out/crate-licenses.txt" | head -60)
echo "== git/path sources"; grep -c 'source = "git' Cargo.lock; grep 'source = "git' Cargo.lock | sed 's/#.*//' | sort -u | tee "$out/git-sources.txt"
echo "== SRPM"; rpmbuild -bs ~/rpmbuild/SPECS/gravity-editor.spec 2>&1 | tail -3
echo "== offline binary build"; srpm=$(ls ~/rpmbuild/SRPMS/*.src.rpm)
dnf -y -q builddep "$srpm" 2>&1 | tail -3
unshare -rn rpmbuild --rebuild "$srpm" 2>&1 | tail -80; rc=${PIPESTATUS[0]}
echo "rpmbuild exit $rc"
cp ~/rpmbuild/SRPMS/*.rpm ~/rpmbuild/RPMS/*/*.rpm "$out/" 2>/dev/null
echo "== rpmlint packages"; rpmlint ~/rpmbuild/RPMS/*/*.rpm "$srpm" 2>&1 | tee "$out/rpmlint-rpm.txt" | tail -60
ls "$out"
exit 0
