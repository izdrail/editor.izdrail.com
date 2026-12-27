#!/usr/bin/env python3
"""Exercise persisted Debug settings through the real UI, including relaunch."""
import csv
import io
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from PIL import Image, ImageOps, ImageEnhance

binary = str(Path(sys.argv[1]).resolve())
out = Path(sys.argv[2]).resolve()
out.mkdir(parents=True, exist_ok=True)
root = Path(tempfile.mkdtemp(prefix='gravity-debug-settings-'))
home = root / 'home'
config = home / '.config/lapce-nightly'
config.mkdir(parents=True)
settings = config / 'settings.toml'
initial_logs = root / 'logs-before-restart'
custom_logs = root / 'logs-after-restart'
settings.write_text(f'[debug]\neditor-log-level = \"warn\"\neditor-log-directory = \"{initial_logs}\"\n[core]\nmodal = false\n[ai-chat]\nenabled = false\n[ai-autocomplete]\nenabled = false\nauto-trigger = false\n')
project = root / 'project'
project.mkdir()
env = os.environ | {'HOME': str(home), 'XDG_CONFIG_HOME': str(home / '.config'), 'XDG_DATA_HOME': str(home / '.local/share'), 'DISPLAY': ':99', 'RUST_BACKTRACE': 'full'}

def key(*args):
    subprocess.run(['xdotool', *args], env=env, check=True, timeout=5)

def shot(name):
    time.sleep(0.5)
    path = out / (name + '.png')
    subprocess.run(['scrot', '-o', str(path)], env=env, check=True, timeout=5)
    return path

def words(name):
    path = shot(name)
    # Dark-theme small text is missed by default page segmentation. Preserve
    # original screenshot, OCR an enlarged light-background derivative.
    image = Image.open(path).convert('RGB')
    enhanced = ImageEnhance.Contrast(ImageOps.invert(image).convert('L')).enhance(2)
    ocr = out / (name + '-ocr.png')
    enhanced.resize((image.width * 2, image.height * 2)).save(ocr)
    text = subprocess.run(['tesseract', str(ocr), 'stdout', '--psm', '11', 'tsv'], capture_output=True, text=True, check=True, timeout=20).stdout
    rows = list(csv.DictReader(io.StringIO(text), delimiter='\t'))
    for row in rows:
        for field in ['left', 'top', 'width', 'height']:
            row[field] = str(int(row[field]) // 2)
    return rows

def click_word(target, name):
    rows = words(name)
    matches = [r for r in rows if r['text'].strip().lower() == target.lower()]
    if not matches:
        raise RuntimeError('Visible UI word not found: ' + target)
    row = matches[0]
    key('mousemove', str(int(row['left']) + int(row['width'])//2), str(int(row['top']) + int(row['height'])//2), 'click', '1')

search_point = None
def search_settings(term):
    global search_point
    if search_point is not None:
        key('mousemove', *search_point, 'click', '1')
    else:
        # Restored settings tabs do not focus search. Discover its placeholder,
        # or reuse the field position already verified on the first launch.
        path = shot('debug-settings-search-before-focus')
        image = Image.open(path).convert('RGB').crop((475,85,1000,115))
        ocr = out/'debug-settings-search-placeholder-ocr.png'
        ImageOps.invert(image).resize((1575,90)).save(ocr)
        text = subprocess.run(['tesseract',str(ocr),'stdout','--psm','6','tsv'],capture_output=True,text=True,check=True,timeout=20).stdout
        rows = list(csv.DictReader(io.StringIO(text),delimiter='\t'))
        for row in rows:
            row['left'] = str(int(row['left'])//3+475)
            row['top'] = str(int(row['top'])//3+85)
        matches = [r for r in rows if r['text'].strip().lower() == 'search'
                   and int(r['top']) < 140 and int(r['left']) > 350]
        if matches:
            row = matches[0]
            key('mousemove', str(int(row['left'])+5), str(int(row['top'])+5), 'click', '1')
    # The full Settings tab already focuses search when placeholder is absent.
    key('key', 'ctrl+a')
    key('type', '--clearmodifiers', term)
    time.sleep(1)
    if search_point is None:
        matches = [r for r in words('debug-settings-search-filled')
                   if r['text'].strip().lower() == term.split()[0].lower()
                   and int(r['top']) < 140 and int(r['left']) > 350]
        if not matches:
            raise RuntimeError('Focused settings search did not render filter')
        row = matches[0]
        search_point = (str(int(row['left'])+5), str(int(row['top'])+5))

def open_settings():
    # The 05836c9 release run never opened the Settings tab here. Typing right
    # after F1 can be dropped on a loaded runner, so wait for the palette,
    # type with a delay and retry once if no Settings tab shows up.
    for attempt in range(2):
        key('key', 'F1')
        time.sleep(1.5)
        key('type', '--clearmodifiers', '--delay', '40', 'Open Full Settings Tab')
        time.sleep(1)
        key('key', 'Return')
        time.sleep(3)
        shot_path = shot('debug-settings-open-attempt-%d' % attempt)
        crop = Image.open(shot_path).convert('RGB').crop((220, 35, 465, 75))  # first tab only: the palette list starts further right
        crop_path = out / ('debug-settings-open-attempt-%d-ocr.png' % attempt)
        ImageOps.invert(crop).resize((980, 160)).save(crop_path)
        seen = subprocess.run(['tesseract', str(crop_path), 'stdout', '--psm', '6'], capture_output=True, text=True, timeout=20).stdout.lower()
        if 'settings' in seen:
            return
        key('key', 'Escape')
        time.sleep(1)
    # Fall through: the caller's own checks fail with their usual message.

def edit_port(value):
    rows = words('debug-settings-port-before-edit')
    matches = [r for r in rows if r['text'].strip() in ['9003', '9017']]
    if not matches:
        raise RuntimeError('Visible port input not found')
    row = matches[-1]
    key('mousemove', str(int(row['left'])+10), str(int(row['top'])+5), 'click', '1')
    key('key', 'ctrl+a')
    key('type', '--clearmodifiers', value)
    time.sleep(1)

with (out / 'debug-settings-xvfb.log').open('w') as xlog, (out / 'debug-settings-editor.log').open('w') as log:
    xvfb = subprocess.Popen(['Xvfb', ':99', '-screen', '0', '1500x1000x24'], stdout=xlog, stderr=subprocess.STDOUT)
    app = None
    try:
        time.sleep(2)
        for launch in range(2):
            app = subprocess.Popen([binary, str(project), '--new', '--wait'], env=env, stdout=log, stderr=subprocess.STDOUT)
            window = None
            for _ in range(40):
                if app.poll() is not None:
                    raise RuntimeError(f'Debug settings native exit {app.returncode}')
                found = subprocess.run(['xdotool', 'search', '--onlyvisible', '--class', 'lapce'], env=env, capture_output=True, text=True, timeout=5)
                if found.returncode == 0 and found.stdout.strip():
                    window = found.stdout.splitlines()[0]
                    break
                time.sleep(0.5)
            if window is None:
                raise RuntimeError('Debug settings window did not appear')
            key('windowsize', window, '1443', '900')
            key('windowfocus', '--sync', window)
            time.sleep(3)
            search_point = None
            open_settings()
            if launch == 0:
                # A section-name search retains its header and all fields.
                search_settings('debug')
                click_word('Test', 'debug-settings-section-dark')
                time.sleep(1)
                rows = words('debug-settings-listener-tested')
                rendered = ' '.join(r['text'] for r in rows).lower()
                if 'available' not in rendered and 'cannot' not in rendered:
                    raise RuntimeError('Listener test produced no visible result')
                search_settings('xdebug port')
                edit_port('0')
                shot('debug-settings-invalid-port')
                if re.search(r'xdebug-port\s*=\s*0\b', settings.read_text()):
                    raise RuntimeError('Invalid port was persisted')
                # Invalid value must remain editable, locate 0 rather than old9003.
                rows = words('debug-settings-invalid-message')
                rendered = ' '.join(r['text'] for r in rows).lower()
                if '65535' not in rendered:
                    raise RuntimeError('Specific invalid-port message absent')
                # Focus remains in the port field after rejected save.
                key('key', 'ctrl+a')
                key('type', '--clearmodifiers', '9017')
                time.sleep(1)
                shot('debug-settings-valid-port')
                if not re.search(r'xdebug-port\s*=\s*9017\b', settings.read_text()):
                    raise RuntimeError('Valid port not persisted')
                # Change the live logging filter through its actual settings row.
                search_settings('editor log level')
                click_word('warn', 'editor-diagnostics-level-before')
                key('key', 'ctrl+a')
                key('type', '--clearmodifiers', 'trace')
                time.sleep(2)
                shot('editor-diagnostics-live-trace')
                current = '\n'.join(p.read_text(errors='replace') for p in initial_logs.glob('lapce.*.log'))
                if 'Editor diagnostic log filter reloaded' not in current:
                    raise RuntimeError('Live trace setting did not enable debug log event')
                search_settings('editor log directory')
                # Existing path value is long: locate its unique final component.
                rows = words('editor-diagnostics-directory-before')
                matches = [r for r in rows if '/tmp/gravity-debug-settings-' in r['text'] and 350 < int(r['top']) < 500 and int(r['left']) > 350]
                if not matches:
                    raise RuntimeError('Custom editor directory value not visible')
                row = matches[-1]
                key('mousemove', str(int(row['left'])+10), str(int(row['top'])+5), 'click', '1')
                key('key', 'ctrl+a')
                key('type', '--clearmodifiers', str(custom_logs))
                time.sleep(2)
                shot('editor-diagnostics-directory-saved')
                if str(custom_logs) not in settings.read_text():
                    raise RuntimeError('Custom directory did not persist')
                if custom_logs.exists():
                    raise RuntimeError('Log location changed before restart')

            else:
                search_settings('xdebug port')
                rows = words('debug-settings-reopened-port')
                if not any(r['text'].strip() == '9017' for r in rows):
                    raise RuntimeError('Port9017 did not survive relaunch')
                if not list(custom_logs.glob('lapce.*.log')):
                    raise RuntimeError('Restart did not create editor log in configured directory')
                search_settings('debug')
                shot('editor-diagnostics-reopened-directory')
                search_settings('editor log level')
                rows = words('editor-diagnostics-reopened-trace')
                if not any(r['text'].strip() == 'trace' for r in rows):
                    raise RuntimeError('Trace log level did not survive restart')

            app.terminate()
            app.wait(timeout=5)
            app = None
        (out / 'debug-settings-persistence.log').write_text(settings.read_text() + '\nUI invalid0 rejected; valid9017 saved; relaunch rendered9017\n')
    finally:
        if app is not None and app.poll() is None:
            app.kill()
            app.wait(timeout=5)
        xvfb.terminate()
        xvfb.wait(timeout=5)
