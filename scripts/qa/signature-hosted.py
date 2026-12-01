#!/usr/bin/env python3
"""Diagnostic: signature help popup appears on "(" and follows "," and ")".

Types greet( then 'a', then ")" in a Python file served by a fixture LSP. Checks
the request log (what the editor asked) and the popup OCR (what it showed), and
names which of the two failed. Not a gate; read the PNGs and signature-lsp.log.
The bold active parameter is a pixel matter: compare typed-open.png and
typed-comma.png.
"""
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).parent))
from qa_gui import Gui

gui = Gui(sys.argv[1], sys.argv[2], ':97', 18765, {'signature_fixture.py': '\n'}, fixture_args=None)
lsp_log = gui.out / 'signature-lsp.log'
lsp_log.unlink(missing_ok=True)
fixture = Path(__file__).with_name('signature-lsp-fixture.py').resolve()
(gui.home / '.config/lapce-nightly/language-servers.toml').write_text(
    'enabled = true\nauto-install = false\n[servers.signature-fixture]\n'
    'languages = ["python"]\ncommand = "python3"\nargs = '
    + json.dumps([str(fixture), str(lsp_log)]) + '\n')
FULL = 'greet(name: str, times: int)'


def requests():
    if not lsp_log.exists():
        return []
    return [json.loads(line) for line in lsp_log.read_text().splitlines() if line.strip()]


def popup(path):
    return gui.text(path, (0, 0, 1500, 1000)).lower().replace(' ', '')


def note(message):
    print(message, flush=True)


try:
    gui.start()
    gui.open_file('signature_fixture.py')
    time.sleep(3)
    gui.key('ctrl+End')
    gui.type('greet(')
    time.sleep(3)
    opened = gui.shot('typed-open')
    note('REQUESTS after "(": ' + json.dumps([(r['before'], r['active']) for r in requests()]))
    if not any(r['active'] == 0 for r in requests()):
        raise RuntimeError('NO signatureHelp REQUEST with active=0 after typing "(": the trigger did not fire or the fixture is not wired (signature-lsp.log, typed-open.png). Not a rendering finding.')
    shown_open = FULL.replace(' ', '') in popup(opened)
    note(f'RESULT popup_after_open={shown_open}')
    gui.type("'a',")
    time.sleep(3)
    comma = gui.shot('typed-comma')
    note('REQUESTS after ",": ' + json.dumps([(r['before'], r['active']) for r in requests()]))
    if not any(r['active'] == 1 for r in requests()):
        raise RuntimeError('NO signatureHelp REQUEST with active=1 after typing ",": see signature-lsp.log, typed-comma.png.')
    gui.type(')')
    time.sleep(2)
    closed = gui.shot('typed-close')
    hidden = FULL.replace(' ', '') not in popup(closed)
    shown_comma = FULL.replace(' ', '') in popup(comma)
    note(f'RESULT popup_after_comma={shown_comma} hidden_after_close={hidden}')
    (gui.out / 'result.txt').write_text(
        f'signature help diagnostic: popup_after_open={shown_open} popup_after_comma={shown_comma} hidden_after_close={hidden}. '
        'Frames typed-open, typed-comma, typed-close; log signature-lsp.log. Bold parameter needs pixel inspection.\n')
    problems = []
    if not shown_open:
        problems.append('popup not in typed-open.png OCR')
    if not shown_comma:
        problems.append('popup not in typed-comma.png OCR')
    if not hidden:
        problems.append('popup still visible in typed-close.png OCR after ")"')
    if problems:
        raise RuntimeError('Requests were sent but: ' + '; '.join(problems))
finally:
    gui.stop()
