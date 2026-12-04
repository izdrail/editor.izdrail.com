#!/usr/bin/env python3
"""Diagnostic GUI check: @property/@method docblock members in the native PHP popup.

Real binary under Xvfb, no language server. A class docblock documents
`@property int $score`, `@method string label()` and `@method static self make()`;
the class also declares a real `name()` and a real `label()` is NOT declared. Inside
a method, `$this->` and `static::` completion must show:
  1. `score` and `label` on `->`, with the detail "documented"
  2. the real `name` on `->` WITHOUT "documented"
  3. `make` on `static::` and no `score` there (documented non-static members are
     not offered for `::`)
result.txt has one PASS/FAIL line per check, from OCR of the popup. A pass is not
visual acceptance: the numbered PNGs have to be opened and read.
"""
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).parent))
from qa_gui import Gui

CLASS = '''<?php
namespace App;

/**
 * @property int $score
 * @method string label()
 * @method static self make()
 */
class Player
{
    public function name(): string { return 'x'; }

    public function demo()
    {
        $this->
    }
}
'''
gui = Gui(sys.argv[1], sys.argv[2], ':99', 18767, {'Player.php': CLASS, 'composer.json': '{"name": "qa/doc-members"}\n'}, fixture_args=None)
results = []


def check(name, ok, detail=''):
    results.append(f"{'PASS' if ok else 'FAIL'} {name}{(': ' + detail) if detail else ''}")
    print(results[-1], flush=True)


def popup(path):
    return gui.text(path, (0, 0, 1500, 1000))


try:
    gui.start()
    gui.open_file('Player.php')
    time.sleep(8)  # the project index has to see the docblock
    # Put the cursor right after "$this->" (line 16) and ask for completion.
    gui.key('ctrl+Home')
    for _ in range(15):
        gui.key('Down')
    gui.key('End')
    gui.type('sc')
    time.sleep(3)
    shot = gui.shot('this-sc')
    text = popup(shot)
    check('1 score offered on ->', 'score' in text)
    check('1 score labelled documented', 'documented' in text, text[:300])
    gui.key('BackSpace')
    gui.key('BackSpace')
    gui.type('na')
    time.sleep(3)
    shot = gui.shot('this-na')
    text = popup(shot)
    check('2 real name offered', 'name' in text)
    check('2 real name not labelled documented', 'documented' not in text.split('name', 1)[-1][:120], text[:300])
    gui.key('BackSpace')
    gui.key('BackSpace')
    gui.type('la')
    time.sleep(3)
    shot = gui.shot('this-la')
    check('1 label offered and documented', 'label' in popup(shot) and 'documented' in popup(shot))
    for _ in range(2):
        gui.key('BackSpace')
    gui.key('Escape')
    for _ in range(7):
        gui.key('BackSpace')
    gui.type('static::ma')
    time.sleep(3)
    shot = gui.shot('static-ma')
    check('3 static make offered on ::', 'make' in popup(shot))
    gui.key('BackSpace')
    gui.key('BackSpace')
    gui.type('sc')
    time.sleep(3)
    shot = gui.shot('static-sc')
    check('3 documented non-static score hidden on ::', 'score' not in popup(shot).replace('static', ''))
finally:
    gui.stop()
    out = gui.out / 'result.txt'
    out.write_text('\n'.join(results) + '\n')
    print(out.read_text())
if any(r.startswith('FAIL') for r in results) or not results:
    sys.exit(1)
