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


def type_line(expr):
    """Replace the whole current line with expr (indentation is re-added by the
    editor or not, the check below only needs the text) and save, so the typed
    text can be read back from disk."""
    gui.key('Escape')
    gui.key('End')
    gui.key('shift+Home')
    gui.type(expr)


def on_disk(expr):
    gui.key('ctrl+s')
    time.sleep(1.5)
    return expr in (gui.project / 'Player.php').read_text()


try:
    gui.start()
    gui.open_file('Player.php')
    time.sleep(8)  # the project index has to see the docblock
    # Line 15 of the fixture is the empty "$this->" statement in demo().
    gui.key('ctrl+Home')
    for _ in range(14):
        gui.key('Down')
    type_line('$this->sc')
    time.sleep(3)
    shot = gui.shot('this-sc')
    popup_text = popup(shot)
    check('0 typed expression landed', on_disk('$this->sc'), 'file text after save, see 01-this-sc.png')
    check('1 score offered on ->', 'score' in popup_text)
    check('1 score labelled documented', 'documented' in popup_text, popup_text[:300])
    type_line('$this->na')
    time.sleep(3)
    shot = gui.shot('this-na')
    popup_text = popup(shot)
    check('2 real name offered', 'name' in popup_text)
    check('2 real name not labelled documented', 'documented' not in popup_text.split('name', 1)[-1][:120], popup_text[:300])
    type_line('$this->la')
    time.sleep(3)
    shot = gui.shot('this-la')
    popup_text = popup(shot)
    check('1 label offered and documented', 'label' in popup_text and 'documented' in popup_text)
    type_line('static::ma')
    time.sleep(3)
    shot = gui.shot('static-ma')
    check('3 typed static expression landed', on_disk('static::ma'))
    check('3 static make offered on ::', 'make' in popup(shot))
    type_line('static::sc')
    time.sleep(3)
    shot = gui.shot('static-sc')
    check('3 documented non-static score hidden on ::', 'documented' not in popup(shot))
finally:
    gui.stop()
    out = gui.out / 'result.txt'
    out.write_text('\n'.join(results) + '\n')
    print(out.read_text())
if any(r.startswith('FAIL') for r in results) or not results:
    sys.exit(1)
