# RPM for Gravity Editor (gravity-editor)

Built in a clean Fedora container, offered through the GitHub Release only when Stefan says so.
Not for Fedora submission (dropped by Stefan, 2026-12-02).

Files: `gravity-editor.spec`, `make-vendor.sh` (vendor tarball; needs network, runs before rpmbuild),
`build-in-fedora.sh` (vendor, SRPM, offline rpmbuild, rpmlint), `gen-provides.py` (bundled crate
list for the spec), `.github/workflows/rpm-build.yml` (manual dispatch, publishes nothing).

Notes
- Builds `gravity` and `lapce-proxy`; installs desktop file, AppStream file and icon as
  `com.izdrail.GravityEditor`; uses system libgit2, OpenSSL and DejaVu fonts.
- The binary build runs without network. Upstream tests are not run (they need network and a display).
- Project MSRV is Rust 1.98.0; the CI log prints Fedora's rustc and writes MSRV_BLOCKER if it is older.
- Regenerate the Provides list with `gen-provides.py Cargo.lock` after dependency changes.
