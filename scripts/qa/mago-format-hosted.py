#!/usr/bin/env python3
"""GUI gate for the built-in Mago formatter (Format Document, Format Document With Mago).

Real binary under Xvfb, no language server, no Pint/php-cs-fixer in the project, so
Mago is the default PHP formatter. Checks, each against the saved file (the only
way to read the buffer from outside):
  1. unsaved edit: a line typed but never saved is formatted along with the file,
     and the older on-disk text never comes back
  2. undo reverts the whole format (one step), redo re-applies it
  3. "Format Document With Mago" from the palette formats too
  4. invalid PHP: the command shows a warning toast with a line number and the
     buffer is left untouched; plain Format Document also leaves it untouched
Frames are numbered PNGs in the output directory; a pass is not visual
acceptance, open them. result.txt carries one PASS/FAIL line per check.
"""
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).parent))
from qa_gui import Gui

UGLY = '<?php\n$x=[1,2,   3];\nfunction foo( $a,$b ){return $a+$b;}\n'
BAD = '<?php\n\n$a = ;\n'
gui = Gui(sys.argv[1], sys.argv[2], ':96', 18766, {'ugly.php': UGLY, 'bad.php': BAD}, fixture_args=None)
ugly = gui.project / 'ugly.php'
bad = gui.project / 'bad.php'
results = []


def check(name, ok, detail=''):
    results.append(f"{'PASS' if ok else 'FAIL'} {name}{(': ' + detail) if detail else ''}")
    print(results[-1], flush=True)


def save():
    gui.key('ctrl+s')
    time.sleep(1.5)


def screen_text(path):
    return gui.text(path, (0, 0, 1500, 1000))


try:
    gui.start()
    gui.open_file('ugly.php')
    time.sleep(3)
    gui.key('ctrl+End')
    gui.type('$z=1+2;')
    time.sleep(1)
    disk_before = ugly.read_text()
    check('precondition: edit is unsaved', '$z' not in disk_before)
    gui.shot('unsaved-before-format')

    gui.palette('Format Document')
    time.sleep(2)
    gui.shot('after-format-document')
    save()
    text = ugly.read_text()
    check('1 unsaved edit formatted', '$z = 1 + 2;' in text, repr(text))
    check('1 file content not reverted to disk version', '$x = [1, 2, 3];' in text and '$z' in text)

    gui.key('ctrl+z')
    time.sleep(1)
    gui.shot('after-undo')
    save()
    text = ugly.read_text()
    check('2 undo reverts the format in one step', '$z=1+2;' in text and '[1,2,   3]' in text, repr(text))
    gui.key('ctrl+shift+z')
    time.sleep(1)
    gui.shot('after-redo')
    save()
    text = ugly.read_text()
    check('2 redo re-applies the format', '$z = 1 + 2;' in text and '[1, 2, 3]' in text, repr(text))

    gui.key('ctrl+z')
    time.sleep(1)
    save()
    check('3 precondition: unformatted again', '$z=1+2;' in ugly.read_text())
    gui.palette('Format Document With Mago')
    time.sleep(2)
    gui.shot('after-format-with-mago')
    save()
    text = ugly.read_text()
    check('3 Format Document With Mago formats', '$z = 1 + 2;' in text and '[1, 2, 3]' in text, repr(text))

    gui.open_file('bad.php')
    time.sleep(3)
    gui.palette('Format Document With Mago')
    time.sleep(2)
    toast = gui.shot('parse-error-toast')
    seen = screen_text(toast)
    save()
    check('4 parse-error toast shows a line number', 'line 3' in seen or 'line3' in seen.replace(' ', ''), seen[:300])
    check('4 invalid buffer untouched by the command', bad.read_text() == BAD, repr(bad.read_text()))
    gui.palette('Format Document')
    time.sleep(2)
    gui.shot('plain-format-on-invalid')
    save()
    check('4 invalid buffer untouched by Format Document', bad.read_text() == BAD, repr(bad.read_text()))
finally:
    gui.stop()
    (gui.out / 'result.txt').write_text('\n'.join(results) + '\n')
    if any(r.startswith('FAIL') for r in results) or not results:
        print('Mago GUI gate failed', flush=True)
        sys.exit(1)
