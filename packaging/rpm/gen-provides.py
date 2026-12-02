#!/usr/bin/env python3
"""Print the Provides: bundled(crate(...)) lines for Cargo.lock (registry and git crates)."""
import re, sys
s = open(sys.argv[1] if len(sys.argv) > 1 else 'Cargo.lock').read()
pk = set()
for blk in s.split('[[package]]')[1:]:
    n = re.search(r'name = "(.*)"', blk).group(1)
    v = re.search(r'version = "(.*)"', blk).group(1)
    if 'source = ' in blk:
        pk.add((n, v))
for n, v in sorted(pk):
    print(f'Provides:       bundled(crate({n})) = {v}')
