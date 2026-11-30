#!/usr/bin/env python3
"""Synthetic check of Git: File History and Git: Compare With Branch or Tag."""
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from qa_gui import Gui


def setup(project):
    def git(*args):
        subprocess.run(['git', '-C', str(project), '-c', 'user.name=QA', '-c', 'user.email=qa@example.com', *args], check=True, timeout=20)
    git('init', '-q')
    (project / 'example.txt').write_text('one\n')
    git('add', '.')
    git('commit', '-q', '-m', 'first commit')
    git('branch', 'basebranch')
    (project / 'example.txt').write_text('two\n')
    git('commit', '-q', '-am', 'second change')


gui = Gui(sys.argv[1], sys.argv[2], ':98', 18764, {}, fixture_args=None, git_setup=setup)
try:
    gui.start()
    gui.open_file('example.txt')
    gui.shot('file-open')
    gui.palette('File History')
    # The list is a palette over the whole window, so OCR the window.
    listing = gui.wait_text('second', 'file-history-list', region=Gui.PALETTE)
    if 'first' not in gui.text(listing, Gui.PALETTE):
        raise RuntimeError('File history list is missing the first commit')
    gui.key('Return')
    shown = gui.wait_text('authordate', 'file-history-commit', timeout=20, region=Gui.EDITOR)
    if 'example.txt' not in gui.text(shown, Gui.EDITOR):
        raise RuntimeError('Commit view does not name example.txt')
    gui.palette('Compare With Branch')
    gui.wait_text('basebranch', 'compare-list', timeout=20, region=Gui.PALETTE)
    gui.key('Return')
    diff = gui.wait_text('diff', 'compare-diff', timeout=20, region=Gui.EDITOR)
    if gui.project.joinpath('example.txt').read_text() != 'two\n':
        raise RuntimeError('Read-only commands changed the file')
    (gui.out / 'result.txt').write_text('File History listed both commits and opened the commit view; Compare listed the branch and opened a diff; file unchanged. Pixels need inspection.\n')
finally:
    gui.stop()
