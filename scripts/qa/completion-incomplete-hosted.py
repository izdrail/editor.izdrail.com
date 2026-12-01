#!/usr/bin/env python3
"""Diagnostic: does the editor re-request completion when a list is isIncomplete?

Typing "a" gets a truncated isIncomplete list without avocado_target. Typing "v"
next must make the editor re-request (prefix "av"), and the popup must then show
avocado_target. If it only filters the stale list, the request log shows no "av"
request and the popup is empty: a silent miss. Exits non-zero on a miss.
This is a diagnostic, not a gate. Read the PNGs and completion-lsp.log.
"""
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).parent))
from qa_gui import Gui

gui = Gui(sys.argv[1], sys.argv[2], ':97', 18764, {'incomplete_fixture.py': '\n'}, fixture_args=None)
lsp_log = gui.out / 'completion-lsp.log'
lsp_log.unlink(missing_ok=True)
fixture = Path(__file__).with_name('completion-lsp-fixture.py').resolve()
(gui.home / '.config/lapce-nightly/language-servers.toml').write_text(
    'enabled = true\nauto-install = false\n[servers.completion-fixture]\n'
    'languages = ["python"]\ncommand = "python3"\nargs = '
    + json.dumps([str(fixture), str(lsp_log)]) + '\n')


def requests():
    if not lsp_log.exists():
        return []
    return [json.loads(line) for line in lsp_log.read_text().splitlines() if line.strip()]


def note(message):
    print(message, flush=True)


try:
    gui.start()
    gui.open_file('incomplete_fixture.py')
    time.sleep(3)
    gui.key('ctrl+End')
    gui.type('a')
    time.sleep(3)
    first = gui.shot('typed-a')
    after_a = requests()
    note('REQUESTS after "a": ' + json.dumps([(r['prefix'], r['incomplete']) for r in after_a]))
    if not any(r['prefix'] == 'a' for r in after_a):
        raise RuntimeError('NO COMPLETION REQUEST for prefix "a": the fixture server is not wired or completion did not trigger; frame typed-a.png. Not an isIncomplete finding.')
    gui.type('v')
    time.sleep(3)
    second = gui.shot('typed-av')
    after_av = requests()
    note('REQUESTS after "av": ' + json.dumps([(r['prefix'], r['incomplete']) for r in after_av]))
    popup_text = gui.text(second, (0, 0, 1500, 1000)).lower()
    rerequested = any(r['prefix'] == 'av' for r in after_av)
    shown = 'avocado_target' in popup_text
    note(f'RESULT re_requested_for_av={rerequested} popup_shows_avocado_target={shown}')
    (gui.out / 'result.txt').write_text(
        f'isIncomplete diagnostic: re_requested_for_av={rerequested} popup_shows_avocado_target={shown}. '
        'Frames typed-a and typed-av, request log completion-lsp.log. Pixels need inspection.\n')
    if not rerequested:
        raise RuntimeError('STALE FILTER: server list was isIncomplete, the editor did not re-request for prefix "av" (completion-lsp.log). Frame typed-av.png.')
    if not shown:
        raise RuntimeError('RE-REQUESTED BUT NOT SHOWN: request for "av" was sent but avocado_target is not in the popup OCR. Frame typed-av.png.')
finally:
    gui.stop()
