#!/usr/bin/env python3
"""Exercise the Configure modal in a neutral workspace.

Run with: python3 scripts/qa/configure-dialog-hosted.py BINARY OUT_DIR "Lapce Dark" :92
Repeat with "Lapce Light" and a separate OUT_DIR to capture both themes.
"""
import sys, time
try:
    import tomllib
except ModuleNotFoundError:
    import toml as tomllib
from pathlib import Path
from PIL import Image

from qa_gui import Gui

binary, out = sys.argv[1:3]
theme = sys.argv[3] if len(sys.argv) > 3 else "Lapce Dark"
source = '<?php\n\nfinal class StockItem {\n    public string $sku = "A-100";\n}\n'
gui = Gui(binary, out, sys.argv[4] if len(sys.argv) > 4 else ':92', 18769,
          {'stock.php': source, 'README.md': '# Inventory\n'}, fixture_args=None)
root = gui.project / 'inventory'
root.mkdir()
for name in ('stock.php', 'README.md'):
    (gui.project / name).rename(root / name)
gui.project = root
confs = []
for profile in ('lapce-debug', 'lapce-nightly'):
    p = gui.home / '.config' / profile
    p.mkdir(parents=True, exist_ok=True)
    f = p / 'settings.toml'
    f.write_text(f'[core]\nmodal = false\ncolor-theme = "{theme}"\n[ui]\nshow-menu-bar = true\nshow-toolbar = true\n[editor]\nfont-size = 14\nautosave-interval = 0\n[ai-chat]\nenabled = false\n[ai-autocomplete]\nenabled = false\n')
    (p / 'language-servers.toml').write_text('enabled = false\nauto-install = false\n')
    confs.append(f)


def values():
    return [tomllib.loads(f.read_text())['editor']['font-size'] for f in confs]


def snap(name):
    time.sleep(.6)
    return gui.shot(name)


def evidence(shot, name):
    Image.open(shot).crop((x, y, x+w, y+h)).save(Path(out)/f'{name}.png')


def open_dialog():
    gui.key('ctrl+comma')
    return gui.wait_text('configure gravity editor', 'configure-open', timeout=9, region=title)


def click_at(px, py):
    # Gui.start sets a fixed 1443x900 window. These are relative window coordinates.
    gui.run('mousemove', str(x+round(w*px)), str(y+round(h*py)), 'click', '1')
    time.sleep(.45)


def enter_size(value):
    click_at(.55,.284)
    gui.key('ctrl+a'); gui.type(str(value))
    return snap(f'staged-{value}')


try:
    gui.start()
    gui.key('ctrl+p'); time.sleep(.7); gui.type('stock.php'); time.sleep(.45); gui.key('Return'); time.sleep(1.2)
    geo = gui.geometry()
    x, y, w, h = (int(geo[k]) for k in ('X','Y','WIDTH','HEIGHT'))
    title = (x+int(w*.33), y+int(h*.10), x+int(w*.68), y+int(h*.20))
    nav = (x+int(w*.12), y+int(h*.15), x+int(w*.31), y+int(h*.46))
    heading = (x+int(w*.30), y+int(h*.15), x+int(w*.86), y+int(h*.24))
    form = (x+int(w*.32), y+int(h*.22), x+int(w*.85), y+int(h*.48))
    base = snap('workspace')
    evidence(base,'workspace-window')
    first = open_dialog(); evidence(first,'appearance-window')
    click_at(.22,.190)
    gui.run('key','--delay','110','t','e','r','m','i','n','a','l'); time.sleep(.7)
    filtered = gui.wait_text('terminal', 'category-search', timeout=7, region=nav)
    assert 'appearance' not in gui.text(filtered, nav), 'Category search left unmatched rows visible'
    gui.key('ctrl+a'); gui.key('BackSpace')
    gui.wait_text('appearance', 'category-search-cleared', timeout=7, region=nav)
    click_at(.58,.217)
    gui.wait_text('navigation breadcrumbs', 'appearance-borders', timeout=7, region=form)
    click_at(.40,.217)
    gui.wait_text('font size', 'appearance-general', timeout=7, region=form)
    outside = (x + int(w*.92), y + int(h*.32))
    gui.run('mousemove', *map(str, outside), 'click', '1')
    gui.type('outside-modal-sentinel')
    gui.wait_text('configure gravity editor', 'outside-click-kept-modal', timeout=7, region=title)
    for category, page_title, yrow in [('Editing','editing options',.267), ('Plugins','plugin manager',.344), ('Terminal','terminal settings',.370)]:
        click_at(.19,yrow)
        shot = gui.wait_text(page_title, category.lower(), timeout=7, region=heading)
        evidence(shot, f'{category.lower()}-window')
    click_at(.19,.216)
    enter_size(16)
    assert values() == [14,14], 'Typing wrote config before Apply'
    click_at(.756,.84)
    assert sorted(values()) == [14,16], f'Apply wrote wrong files: {values()}'
    gui.wait_text('configure gravity editor', 'apply-stays-open', timeout=6, region=title)
    enter_size(19)
    click_at(.796,.84)
    assert sorted(values()) == [14,16], f'Cancel changed disk config: {values()}'
    assert 'configure gravity editor' not in gui.text(snap('cancel-closed'), title), 'Cancel did not close'
    open_dialog(); enter_size(17)
    click_at(.830,.84)
    assert sorted(values()) == [14,17], f'OK wrote wrong files: {values()}'
    assert 'configure gravity editor' not in gui.text(snap('ok-closed'), title), 'OK did not close'
    open_dialog(); enter_size(20)
    gui.key('Escape'); time.sleep(.8)
    assert 'configure gravity editor' not in gui.text(snap('esc-closed'), title), 'Esc did not close'
    assert sorted(values()) == [14,17], f'Esc changed disk config: {values()}'
    gui.key('ctrl+s'); time.sleep(.6)
    assert (root / 'stock.php').read_text() == source, 'Keyboard input reached the underlying editor'
    print(f'{theme}: Apply/Cancel/OK/Esc passed with {values()}', flush=True)
finally:
    gui.stop()
