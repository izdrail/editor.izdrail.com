"""Shared Xvfb/xdotool/OCR helpers for the hosted goal and git-history checks.

Same approach as chat-stream-hosted.py: real binary under Xvfb, OCR of the
captured pixels, loopback fixture. A pass is not visual acceptance, the
screenshots must still be opened and read.
"""
import csv
import io
import os
import shutil
import socket
import subprocess
import tempfile
import time
from pathlib import Path


class Gui:
    def __init__(self, binary, out, display, port, project_files, fixture_args=(), git_setup=None):
        self.binary = str(Path(binary).resolve())
        self.out = Path(out).resolve()
        self.out.mkdir(parents=True, exist_ok=True)
        self.display = display
        self.port = port
        self.home = Path(tempfile.mkdtemp(prefix='gravity-qa-home-', dir='/tmp'))
        self.project = Path(tempfile.mkdtemp(prefix='gravity-qa-project-', dir='/tmp'))
        for name, body in project_files.items():
            (self.project / name).write_text(body)
        if git_setup:
            git_setup(self.project)
        config = self.home / '.config/lapce-nightly'
        config.mkdir(parents=True)
        (config / 'settings.toml').write_text(
            '[core]\nmodal = false\ncolor-theme = "Lapce Dark"\n'
            '[editor]\nautosave-interval = 0\n'
            f'[ai-chat]\nenabled = true\nbackend = "ollama"\nendpoint = "http://127.0.0.1:{port}"\n'
            'model = "fixture-model"\nsave-history = false\n'
            '[ai-autocomplete]\nenabled = false\nauto-trigger = false\n')
        (config / 'language-servers.toml').write_text('enabled = false\nauto-install = false\n')
        self.env = os.environ | {
            'HOME': str(self.home), 'DISPLAY': display,
            'XDG_CONFIG_HOME': str(self.home / '.config'),
            'XDG_DATA_HOME': str(self.home / '.local/share')}
        for key in ['LAPCE_LLM_API_KEY', 'OPENAI_API_KEY', 'ANTHROPIC_API_KEY']:
            self.env.pop(key, None)
        self.fixture_args = None if fixture_args is None else list(fixture_args)
        self.procs = []
        self.window = None
        self.shots = 0

    # -- lifecycle
    def start(self):
        xlog = (self.out / 'xvfb.log').open('w')
        self.procs.append(subprocess.Popen(['Xvfb', self.display, '-screen', '0', '1500x1000x24'], stdout=xlog, stderr=subprocess.STDOUT))
        if self.fixture_args is not None:
            flog = (self.out / 'fixture.log').open('w')
            fixture = Path(__file__).with_name('ai_fixture_server.py')
            self.procs.append(subprocess.Popen(['python3', str(fixture), '--port', str(self.port), *self.fixture_args], stdout=flog, stderr=subprocess.STDOUT))
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                try:
                    with socket.create_connection(('127.0.0.1', self.port), timeout=.2):
                        break
                except OSError:
                    time.sleep(.1)
            else:
                raise RuntimeError('Loopback fixture did not accept connections')
        time.sleep(2)
        log = (self.out / 'editor.log').open('w')
        app = subprocess.Popen([self.binary, str(self.project), '--wait', '--new'], env=self.env, stdout=log, stderr=subprocess.STDOUT)
        self.procs.append(app)
        for _ in range(35):
            time.sleep(1)
            if app.poll() is not None:
                raise RuntimeError('Editor exited during startup')
            found = subprocess.run(['xdotool', 'search', '--onlyvisible', '--class', 'lapce'], env=self.env, text=True, capture_output=True)
            if found.returncode == 0 and found.stdout.strip():
                self.window = found.stdout.splitlines()[0]
                break
        else:
            raise RuntimeError('No editor window')
        self.run('windowsize', self.window, '1443', '900')
        self.run('windowfocus', '--sync', self.window)
        time.sleep(5)

    def stop(self):
        for process in reversed(self.procs):
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
        for item in self.home.rglob('*.log'):
            if item.is_file():
                shutil.copyfile(item, self.out / ('profile-' + '-'.join(item.relative_to(self.home).parts)))

    # -- input and capture
    def run(self, *args):
        subprocess.run(['xdotool', *args], env=self.env, check=True, timeout=10)

    def type(self, text):
        self.run('type', '--clearmodifiers', '--delay', '40', text)

    def key(self, name):
        self.run('key', name)

    def shot(self, name):
        self.shots += 1
        path = self.out / f'{self.shots:02d}-{name}.png'
        subprocess.run(['scrot', '-o', str(path)], env=self.env, check=True, timeout=10)
        return path

    def geometry(self):
        out = subprocess.check_output(['xdotool', 'getwindowgeometry', '--shell', self.window], env=self.env, text=True)
        return dict(line.split('=', 1) for line in out.splitlines() if '=' in line)

    def _tsv(self, image, box, psm):
        left, top, right, bottom = box
        bottom = min(bottom, image.height)
        if bottom - top > 300:
            # Tesseract returns nothing for a tall 3x upscaled strip once the red
            # error card is on screen (run 46544248465 frames 22 and 68, whole
            # panel reads as empty). Horizontal bands of <=260px read fine.
            rows = []
            band = top
            while band < bottom:
                rows += self._tsv(image, (left, band, right, min(bottom, band + 260)), psm)
                band += 200
            return rows
        from PIL import ImageOps, ImageStat
        crop = image.crop((left, top, min(right, image.width), min(bottom, image.height))).convert('RGB')
        if ImageStat.Stat(crop.convert('L')).median[0] < 128:
            crop = ImageOps.invert(crop)
        scaled = self.out / 'ocr-tmp.png'
        crop.resize((crop.width * 3, crop.height * 3)).save(scaled)
        data = subprocess.run(['tesseract', str(scaled), 'stdout', '--psm', str(psm), '--dpi', '150', 'tsv'], text=True, capture_output=True, check=True, timeout=30).stdout
        rows = list(csv.DictReader(io.StringIO(data), delimiter='\t', quoting=csv.QUOTE_NONE))
        for row in rows:
            row['left'] = str(left + int(row['left']) // 3)
            row['top'] = str(top + int(row['top']) // 3)
            row['width'] = str(max(1, int(row['width']) // 3))
            row['height'] = str(max(1, int(row['height']) // 3))
        return [r for r in rows if (r.get('text') or '').strip()]

    # Whole-window OCR finds nothing on a 1500x1000 screen (the 46456534896
    # capture proves it: page segmentation drops the small palette rows),
    # while a tight crop of the same pixels reads fine. So always crop.
    PALETTE = (440, 0, 1010, 130)       # command palette overlay under the title bar
    EDITOR = (250, 60, 1420, 570)       # editor area, where scratch views open

    def words(self, path, region='panel'):
        """OCR words. region: 'panel' (right chat strip), 'all', or a box (l, t, r, b) in screen pixels."""
        from PIL import Image
        image = Image.open(path)
        g = self.geometry()
        x, w = int(g['X']), int(g['WIDTH'])
        if region == 'panel':
            box = (max(0, x + w - 380), 50, image.width, image.height)
        elif region == 'all':
            box = (max(0, x), 0, image.width, image.height)
        else:
            box = region
        rows = []
        for psm in (6, 11):
            rows += self._tsv(image, box, psm)
        return rows

    def text(self, path, region='panel'):
        return ' '.join(w['text'] for w in self.words(path, region)).lower()

    def wait_text(self, needle, name, timeout=40, region='panel'):
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            last = self.shot(name)
            if needle.lower() in self.text(last, region):
                return last
            time.sleep(.5)
        raise RuntimeError(f'Missing UI text: {needle} (last capture {last})')

    def click_word(self, path, value, region='panel', index=0):
        value = value.lower().strip('.,:;')
        found = [w for w in self.words(path, region) if w['text'].lower().strip('.,:;') == value]
        if len(found) <= index:
            raise RuntimeError(f'Missing click target: {value}')
        w = found[index]
        self.run('mousemove', str(int(w['left']) + int(w['width']) // 2), str(int(w['top']) + int(w['height']) // 2), 'click', '1')

    def find_phrase(self, path, phrase, region='panel'):
        """Centre (x, y) of the first word of an exact word sequence, or None."""
        from PIL import Image
        want = [t.strip('.,:;') for t in phrase.lower().split()]
        g = self.geometry()
        x, w = int(g['X']), int(g['WIDTH'])
        image = Image.open(path)
        box = (max(0, x + w - 380), 50, image.width, image.height) if region == 'panel' else region
        for psm in (6, 11):
            rows = self._tsv(image, box, psm)
            toks = [r['text'].lower().strip('.,:;') for r in rows]
            for i in range(len(toks) - len(want) + 1):
                if toks[i:i + len(want)] == want:
                    r = rows[i]
                    return int(r['left']) + int(r['width']) // 2, int(r['top']) + int(r['height']) // 2
        return None

    def click_phrase(self, path, phrase, region='panel'):
        """Click the first word of an exact word sequence. click_word('Apply') hit the
        prose "Apply it," in the goal card, not the Apply all hunks button."""
        found = self.find_phrase(path, phrase, region)
        if found is None:
            raise RuntimeError(f'Missing click target: {phrase}')
        self.run('mousemove', str(found[0]), str(found[1]), 'click', '1')

    def click_window(self, from_right, from_bottom):
        """Click a point measured from the window's bottom-right corner (fixed 1443x900 layout)."""
        g = self.geometry()
        self.run('mousemove', str(int(g['X']) + int(g['WIDTH']) - from_right), str(int(g['Y']) + int(g['HEIGHT']) - from_bottom), 'click', '1')

    def palette(self, command):
        self.key('F1')
        time.sleep(1)
        self.type(command)
        time.sleep(1)
        self.shot('palette')
        self.key('Return')
        time.sleep(2)

    def open_file(self, name):
        self.key('ctrl+p')
        time.sleep(1)
        self.type(name)
        time.sleep(1)
        self.key('Return')
        time.sleep(2)
