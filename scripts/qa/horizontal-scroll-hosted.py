#!/usr/bin/env python3
"""Real editor long-line, Shift+wheel and visible wrap-toggle acceptance."""
import csv, io, os
from pathlib import Path
import subprocess, sys, tempfile, time
from PIL import Image, ImageOps, ImageEnhance
binary = str(Path(sys.argv[1]).resolve())
out = Path(sys.argv[2]).resolve()
out.mkdir(parents=True, exist_ok=True)
root = Path(tempfile.mkdtemp(prefix='gravity-horizontal-'))
home = root / 'home'
config = home / '.config/lapce-nightly'
config.mkdir(parents=True)
settings = config / 'settings.toml'
settings.write_text('[core]\nmodal = false\n[ai-chat]\nenabled = false\n[ai-autocomplete]\nenabled = false\nauto-trigger = false\n')
source = root / 'horizontal.php'
source.write_text('<?php\n$values = ["LEFT_EDGE", ' + ', '.join('"appointment_field_%02d"' % i for i in range(300)) + ', "RIGHT_EDGE"];\necho "NEXT_LOGICAL_LINE";\n')
env = os.environ | {'HOME':str(home),'XDG_CONFIG_HOME':str(home/'.config'),'XDG_DATA_HOME':str(home/'.local/share'),'DISPLAY':':99'}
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
    rows = []
    # Crop independently: whole-screen OCR drops tiny code lines in sparse UI.
    for index, box in enumerate([(245,85,1450,180), (900,865,1443,900)]):
        crop = image.crop(box)
        crop = ImageEnhance.Contrast(ImageOps.invert(crop).convert('L')).enhance(2)
        ocr = out / (name + f'-crop{index}-ocr.png')
        crop.resize((crop.width*3,crop.height*3)).save(ocr)
        text = subprocess.run(['tesseract',str(ocr),'stdout','--psm','6','tsv'],capture_output=True,text=True,check=True,timeout=20).stdout
        for row in csv.DictReader(io.StringIO(text),delimiter='\t'):
            for field in ['left','top','width','height']:
                row[field] = str(int(row[field])//3 + (box[0] if field=='left' else box[1] if field=='top' else 0))
            rows.append(row)
    return rows

def click_word(target, name):
    rows = words(name)
    matches = [r for r in rows if r['text'].strip().lower() == target.lower()]
    if not matches:
        raise RuntimeError('Visible UI word not found: ' + target)
    row = matches[0]
    key('mousemove', str(int(row['left']) + int(row['width'])//2), str(int(row['top']) + int(row['height'])//2), 'click', '1')


with (out/'horizontal-xvfb.log').open('w') as xlog, (out/'horizontal-editor.log').open('w') as log:
    xvfb = subprocess.Popen(['Xvfb',':99','-screen','0','1500x1000x24'],stdout=xlog,stderr=subprocess.STDOUT)
    app = None
    try:
        time.sleep(2)
        app = subprocess.Popen([binary,str(source),'--new','--wait'],env=env,stdout=log,stderr=subprocess.STDOUT)
        for _ in range(50):
            if app.poll() is not None: raise RuntimeError('Native editor exited')
            found = subprocess.run(['xdotool','search','--onlyvisible','--class','lapce'],env=env,capture_output=True,text=True,timeout=5)
            if found.returncode == 0 and found.stdout.strip(): break
            time.sleep(.5)
        else: raise RuntimeError('No editor window')
        window = found.stdout.splitlines()[0]
        key('windowsize',window,'1443','900')
        key('windowfocus','--sync',window)
        time.sleep(4)
        initial = words('horizontal-default-no-wrap')
        visible = ' '.join(r['text'] for r in initial)
        if 'LEFT_EDGE' not in visible or 'NEXT_LOGICAL_LINE' not in visible:
            raise RuntimeError('Long line wrapped or logical next line not visible')
        if 'RIGHT_EDGE' in visible: raise RuntimeError('Fixture too short for horizontal overflow')
        key('mousemove','900','220')
        key('keydown','Shift_L')
        key('click','--repeat','12','--delay','40','5')
        key('keyup','Shift_L')
        shifted = words('horizontal-shift-wheel-right')
        # Compare the rendered line-number anchor strip directly. OCR of a
        # single small gutter digit is unreliable, pixels must stay identical.
        before_gutter = Image.open(out/'horizontal-default-no-wrap.png').crop((285,88,315,160))
        after_gutter = Image.open(out/'horizontal-shift-wheel-right.png').crop((285,88,315,160))
        if before_gutter.tobytes() != after_gutter.tobytes():
            raise RuntimeError('Shift+wheel changed vertical gutter anchor pixels')
        if 'LEFT_EDGE' in ' '.join(r['text'] for r in shifted):
            raise RuntimeError('Shift+wheel did not move horizontal viewport')
        key('keydown','Shift_L')
        key('click','--repeat','30','--delay','30','4')
        key('keyup','Shift_L')
        time.sleep(.5)
        reversed_rows = words('horizontal-reverse-restored')
        if 'LEFT_EDGE' not in ' '.join(r['text'] for r in reversed_rows):
            raise RuntimeError('Reverse Shift+wheel did not restore left edge')
        # Click the visible status-bar toggle; it persists through existing settings watcher.
        rows = words('horizontal-before-toggle')
        matches = [r for r in rows if r['text'].strip().lower() == 'off' and int(r['top']) > 700]
        if not matches: raise RuntimeError('Wrap Off status toggle not visible')
        row = matches[-1]
        toggle_point = (str(int(row['left'])+5),str(int(row['top'])+5))
        key('mousemove',*toggle_point,'click','1')
        time.sleep(2)
        wrapped = words('horizontal-wrap-on')
        if 'editor-width' not in settings.read_text(): raise RuntimeError('Wrap toggle not persisted')
        if 'NEXT_LOGICAL_LINE' in ' '.join(r['text'] for r in wrapped): raise RuntimeError('Wrap toggle did not reflow long line')
        shot('horizontal-toggle-on-visible')
        # Same control, fixed status-bar position; OCR On alone is unstable.
        key('mousemove',*toggle_point,'click','1')
        time.sleep(2)
        restored = words('horizontal-wrap-off-restored')
        if 'NEXT_LOGICAL_LINE' not in ' '.join(r['text'] for r in restored): raise RuntimeError('Wrap off did not restore logical lines')
        if 'wrap-style = "none"' not in settings.read_text(): raise RuntimeError('Restored none not persisted')
        key('windowsize',window,'900','700')
        time.sleep(1)
        shot('horizontal-narrow-status')
        app.terminate(); app.wait(timeout=5); app = None
        markdown = root/'wrapping.md'
        markdown.write_text('# Markdown wrapping\n\n' + ('readable prose continues here ' * 120) + '\nMARKDOWN_NEXT_LINE\n')
        app = subprocess.Popen([binary,str(markdown),'--new','--wait'],env=env,stdout=log,stderr=subprocess.STDOUT)
        time.sleep(4)
        found = subprocess.run(['xdotool','search','--onlyvisible','--class','lapce'],env=env,capture_output=True,text=True,check=True,timeout=5)
        markdown_window = found.stdout.splitlines()[0]
        key('windowsize',markdown_window,'1443','900')
        key('windowfocus','--sync',markdown_window)
        time.sleep(2)
        shot('horizontal-markdown-still-wraps')
        app.terminate(); app.wait(timeout=5); app = None
        large = root/'minified.php'
        large.write_text('<?php /*' + 'x' * 1048576 + '*/\n')
        started = time.monotonic()
        app = subprocess.Popen([binary,str(large),'--new','--wait'],env=env,stdout=log,stderr=subprocess.STDOUT)
        for _ in range(120):
            found = subprocess.run(['xdotool','search','--onlyvisible','--class','lapce'],env=env,capture_output=True,text=True,timeout=5)
            if found.returncode == 0 and found.stdout.strip(): break
            if app.poll() is not None: raise RuntimeError('1MiB line native exit')
            time.sleep(.5)
        else: raise RuntimeError('1MiB line startup exceeded60s')
        key('windowsize',found.stdout.splitlines()[0],'1443','900')
        key('windowfocus','--sync',found.stdout.splitlines()[0])
        time.sleep(3)
        key('key','ctrl+Home')
        typing_started = time.monotonic()
        key('type','--clearmodifiers','/*typed*/')
        key('key','ctrl+s')
        for _ in range(30):
            if large.read_text().startswith('/*typed*/'): break
            if app.poll() is not None: raise RuntimeError('1MiB typing native exit')
            time.sleep(.1)
        else: raise RuntimeError('1MiB line typing/save exceeded3s')
        typed = time.monotonic()
        key('mousemove','800','200','keydown','Shift_L','click','--repeat','5','5','keyup','Shift_L')
        shot('horizontal-minified-1mib-scrolled')
        key('key','ctrl+End')
        key('type','--clearmodifiers','/*tail*/')
        key('key','ctrl+s')
        for _ in range(30):
            if large.read_text().endswith('/*tail*/'): break
            time.sleep(.1)
        else: raise RuntimeError('1MiB line scroll/end typing-save exceeded3s')
        (out/'horizontal-large-line-latency.log').write_text(f'1MiB type-save: {typed-typing_started:.3f}s; scroll+end-type-save: {time.monotonic()-typed:.3f}s\n')
        (out/'horizontal-result.log').write_text(settings.read_text()+'\nDefault logical lines visible; Shift+wheel moved viewport; wrap On/Off persisted and reflowed.\n')
    finally:
        if app is not None and app.poll() is None: app.terminate(); app.wait(timeout=5)
        xvfb.terminate(); xvfb.wait(timeout=5)
