#!/usr/bin/env python3
"""Print the Provides: bundled(crate(...)) lines for Cargo.lock (registry and git crates).

RPM versions cannot carry '+build' metadata or '-' (e.g. 0.11.0+wasi-snapshot-preview1,
1.0.0-rc.1): drop '+...' and turn '-' into '~' (pre-release sorts before the release).
"""
import re, sys
s = open(sys.argv[1] if len(sys.argv) > 1 else 'Cargo.lock').read().split('[[patch.unused]]')[0]
pk = set()
for blk in s.split('[[package]]')[1:]:
    n = re.search(r'name = "(.*)"', blk).group(1)
    v = re.search(r'version = "(.*)"', blk).group(1)
    if 'source = ' in blk:
        pk.add((n, v.split('+')[0].replace('-', '~')))
for n, v in sorted(pk):
    print(f'Provides:       bundled(crate({n})) = {v}')
