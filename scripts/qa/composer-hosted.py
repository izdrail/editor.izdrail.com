#!/usr/bin/env python3
"""Capture synthetic composer states. PNG review is a separate acceptance gate."""
import os
import re
import resource
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from PIL import Image

binary = str(Path(sys.argv[1]).resolve())
out = Path(sys.argv[2]).resolve()
out.mkdir(parents=True, exist_ok=True)
home = Path(tempfile.mkdtemp(prefix='gravity-gui-', dir='/tmp'))
# The native index correctly excludes target/**. Keep the opened workspace
# outside the artifact directory (CI passes target/gui-acceptance as out).
project = Path(tempfile.mkdtemp(prefix='gravity-php-project-', dir='/tmp'))
source = '<?php\nnamespace App;\nfinal class UserService { public function name(): string { return "Synthetic"; } }\n'
(project / 'example.php').write_text(source)
for index in range(10):
    (project / f'multi_647_{index:02}.php').write_text('<?php // Synthetic mention navigation fixture.\n')
config = home / '.config/lapce-nightly'
config.mkdir(parents=True, exist_ok=True)
(config / 'settings.toml').write_text('[core]\nmodal = false\n[ai-chat]\nenabled = true\nbackend = "local"\nsave-history = false\n[ai-autocomplete]\nenabled = false\nauto-trigger = false\n')
# Test-only user binding invokes the existing panel command, not an icon coordinate.
(config / 'keymaps.toml').write_text('[[keymaps]]\nkey = \"ctrl+shift+F9\"\ncommand = \"toggle_source_control_focus\"\n[[keymaps]]\nkey = \"ctrl+shift+F8\"\ncommand = \"new_terminal_tab\"\n[[keymaps]]\nkey = \"ctrl+shift+F7\"\ncommand = \"toggle_debug_visual\"\n')
# Only the deterministic local Python fixture runs. PHP and all package
# downloads remain disabled; the composer never contacts a language service.
lsp_log = out / 'navigation-lsp.log'
lsp_fixture = Path(__file__).with_name('navigation-lsp-fixture.py').resolve()
import json
(config / 'language-servers.toml').write_text(
    'enabled = true\nauto-install = false\n[servers.navigation-fixture]\n'
    'languages = ["python"]\ncommand = "python3"\nargs = '
    + json.dumps([str(lsp_fixture), str(lsp_log)]) + '\n')
# Real Bash through a forwarding PTY records exact synthetic UI input bytes.
pty_audit = out / 'terminal-pty-audit'
pty_audit.mkdir(exist_ok=True)
pty_fixture = Path(__file__).with_name('terminal-pty-fixture.py').resolve()
with (config / 'settings.toml').open('a') as settings:
    settings.write('\n[terminal.default-profile]\nlinux = "qa-pty"\n[terminal.profiles.qa-pty]\ncommand = "python3"\narguments = ' + json.dumps([str(pty_fixture), str(pty_audit)]) + '\n')
# Bound crash dumps on this disposable hosted runner, never retry a crash.
core_limit = 512 * 1024 * 1024
_, core_hard_limit = resource.getrlimit(resource.RLIMIT_CORE)
if core_hard_limit != resource.RLIM_INFINITY:
    core_limit = min(core_limit, core_hard_limit)
resource.setrlimit(resource.RLIMIT_CORE, (core_limit, core_hard_limit))
env = os.environ | {'RUST_BACKTRACE': 'full', 'GRAVITY_QA_PROJECT_SCAN_DELAY_MS': '4000', 'LAPCE_DEBUG_UI_TRACE': '1', 'LAPCE_TERMINAL_UI_TRACE': '1', 'LAPCE_SCM_TRACE': '1', 'HOME': str(home), 'DISPLAY': ':97', 'XDG_CONFIG_HOME': str(home / '.config'), 'XDG_DATA_HOME': str(home / '.local/share')}
for name in ['LAPCE_LLM_API_KEY', 'OPENAI_API_KEY', 'ANTHROPIC_API_KEY']:
    env.pop(name, None)

def run(*args):
    subprocess.run(['xdotool', *args], env=env, check=True, timeout=10)

def assert_composer_text(expected):
    # Re-read only, never paste, retype, or send Copy twice. X input and
    # clipboard ownership can settle after xdotool has returned. The two
    # checkpoints use distinct drafts so a prior successful copy cannot pass.
    wanted = expected.encode('utf-8')
    run('key', 'ctrl+a', 'ctrl+c'); time.sleep(0.3)
    deadline = time.monotonic() + 2.0
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            break
        try:
            result = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env,
                                    capture_output=True, check=False, timeout=remaining)
        except subprocess.TimeoutExpired:
            break
        if time.monotonic() <= deadline and result.returncode == 0 and result.stdout == wanted:
            return
        time.sleep(min(0.05, max(0, deadline - time.monotonic())))
    raise RuntimeError('Composer draft focus/copy mismatch; inspect preserved PNGs and logs')

def shot(name):
    time.sleep(1)
    subprocess.run(['scrot', '-o', str(out / (name + '.png'))], env=env, check=True, timeout=10)

with (out / 'xvfb.log').open('w') as xlog, (out / 'editor.log').open('w') as log:
    xvfb = subprocess.Popen(['Xvfb', ':97', '-screen', '0', '1500x1000x24'], stdout=xlog, stderr=subprocess.STDOUT)
    app = None
    try:
        time.sleep(2)
        app = subprocess.Popen([binary, str(project), '--wait', '--new'], env=env, stdout=log, stderr=subprocess.STDOUT)
        window = None
        for _ in range(30):
            time.sleep(1)
            if app.poll() is not None:
                raise RuntimeError(f'Editor exited before GUI capture (status {app.returncode}); see preserved startup logs')
            found = subprocess.run(['xdotool', 'search', '--onlyvisible', '--class', 'lapce'], env=env, text=True, capture_output=True)
            if found.returncode == 0 and found.stdout.strip():
                window = found.stdout.splitlines()[0]
                break
        if window is None:
            raise RuntimeError('No editor window within 30 seconds')
        run('windowsize', window, '1443', '796')
        run('windowmap', '--sync', window)
        time.sleep(5)
        run('windowfocus', '--sync', window)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', '--delay', '40', 'example.php')
        run('key', 'Return'); time.sleep(2)
        run('key', 'Escape', 'F1'); time.sleep(1)
        run('type', '--clearmodifiers', '--delay', '40', 'toggle ai chat')
        run('key', 'Return'); time.sleep(2)
        shot('00-initial')
        # Pointer opening must survive the composer help footer changing height.
        run('mousemove', '1195', '727', 'click', '1'); time.sleep(2); shot('00b-pointer-mode-menu')
        run('mousemove', '600', '220', 'click', '1'); shot('00b1-mode-outside-dismissed')
        run('key', 'Escape'); time.sleep(1)
        run('mousemove', '1290', '727', 'click', '1'); time.sleep(2); shot('00c-pointer-model-menu')
        run('mousemove', '600', '220', 'click', '1'); shot('00c1-model-outside-dismissed')
        # Keep an already-open overlay visible while resizing: this tests
        # live window-bound clamping, not a guessed narrow trigger position.
        run('mousemove', '1290', '727', 'click', '1'); time.sleep(1)
        run('windowsize', window, '850', '640'); shot('00c2-model-menu-narrow')
        run('mousemove', '350', '180', 'click', '1'); shot('00c3-model-narrow-dismissed')
        run('windowsize', window, '1443', '796'); time.sleep(2)
        run('mousemove', '1195', '727', 'click', '1'); time.sleep(1)
        run('windowsize', window, '850', '640'); shot('00b2-mode-menu-narrow')
        run('mousemove', '350', '180', 'click', '1'); shot('00b3-mode-narrow-dismissed')
        run('windowsize', window, '1443', '796'); time.sleep(2)
        run('key', 'Escape'); time.sleep(1)
        run('mousemove', '1250', '675', 'click', '1'); time.sleep(1)
        shot('00a-empty-focused')
        run('type', '--clearmodifiers', 'Hosted synthetic draft, never send')
        shot('01-draft')
        assert_composer_text('Hosted synthetic draft, never send')
        run('key', 'End')
        run('key', 'Tab'); shot('02-mode')
        run('key', 'Down'); shot('03-mode-list')
        run('key', 'Page_Down'); shot('03a-mode-page')
        run('key', 'Home'); shot('03b-mode-home')
        run('key', 'Escape'); run('key', 'Tab', 'Right'); shot('04-model')
        run('key', 'Down'); shot('05-model-list')
        run('key', 'End'); shot('05a-model-end')
        run('key', 'Home'); shot('05b-model-home')
        run('key', 'Escape'); run('key', 'Tab', 'Right', 'Right'); shot('06-send-focus')
        run('key', 'Right'); run('type', '--clearmodifiers', ' after focus return'); shot('07-draft-return')
        run('key', 'shift+Return'); run('type', '--clearmodifiers', 'Second unsent line'); shot('07a-newline')
        run('key', 'shift+Tab'); shot('07b-reverse-send-focus')
        run('key', 'Right')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', '@example'); time.sleep(3); shot('07c-mention')
        run('key', 'shift+Tab'); shot('07d-mention-blur')
        run('key', 'Right'); time.sleep(1); shot('07e-mention-return')
        run('key', 'F5'); time.sleep(3); shot('07e1-mention-refresh')
        run('key', 'Tab'); shot('07f-mention-insert')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', '@no_such_synthetic_file_641'); shot('07g-mention-empty')
        run('key', 'shift+Tab'); shot('07h-empty-blur')
        run('key', 'Right'); run('key', 'ctrl+a'); run('type', '--clearmodifiers', '@newly_created_645'); shot('07i-before-new-file')
        added = project / 'newly_created_645.php'
        added_source = '<?php // Synthetic file created after the first index.\n'
        added.write_text(added_source)
        run('key', 'F5'); time.sleep(3); shot('07j-new-file-refreshed')
        run('key', 'Tab'); shot('07k-new-file-inserted')
        if added.read_text() != added_source:
            raise RuntimeError('New synthetic file changed')
        added.unlink()
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', '@newly_created_645')
        run('key', 'F5'); time.sleep(3); shot('07l-deleted-file-refreshed')
        run('key', 'Tab'); shot('07m-deleted-file-tab')
        run('key', 'Escape'); run('key', 'ctrl+a'); run('type', '--clearmodifiers', '@multi_647_'); shot('07n-mention-multi')
        run('key', 'Page_Down'); shot('07o-mention-page')
        run('key', 'End'); shot('07p-mention-end')
        run('key', 'Home'); shot('07q-mention-home')
        run('type', '--clearmodifiers', '09'); shot('07q1-mention-filtered')
        run('key', 'BackSpace', 'BackSpace'); shot('07q2-mention-expanded')
        run('key', 'Tab'); shot('07r-mention-picked')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', '@multi_647_')
        run('key', 'End', 'Page_Up'); shot('07s-mention-page-up')
        run('key', 'Escape'); shot('07t-mention-dismissed')
        run('type', '--clearmodifiers', '09'); shot('07u-mention-reopened')
        run('key', 'shift+Tab'); shot('07v-mention-reverse-focus')
        run('key', 'Right'); shot('07w-mention-focus-restored')
        run('key', 'Left'); shot('07x-mention-caret-away')
        run('key', 'Right'); shot('07y-mention-caret-return')
        run('key', 'ctrl+a'); shot('07z-mention-selection')
        run('type', '--clearmodifiers', '@example'); shot('07za-mention-replaced')
        run('key', 'Tab'); run('type', '--clearmodifiers', 'caret after inserted path'); shot('07zb-mention-caret-after-insert')
        run('key', 'Escape')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'Final unsent synthetic draft')
        assert_composer_text('Final unsent synthetic draft')
        run('key', 'End')
        run('mousemove', '600', '220', 'click', '1'); shot('08-outside')
        # Core editing acceptance uses a separate disposable source file.
        # Save only this disposable fixture to expose accidental *buffer* edits,
        # which a disk-only unchanged assertion cannot see.
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'example.php'); run('key', 'Return'); time.sleep(1)
        run('key', 'ctrl+s'); time.sleep(1)
        if (project / 'example.php').read_text() != source:
            raise RuntimeError('Composer traversal changed the disposable source buffer')
        # Keep the source tab so the Open Editors scenario has two real rows.
        run('mousemove', '410', '51', 'click', '--repeat', '2', '--delay', '100', '1')
        # Explorer file row: pointer focus, then native Tab to the next file.
        # Activate only the disposable fixture, never create/rename/delete.
        run('mousemove', '95', '375', 'click', '1'); shot('00-explorer-row-focused')
        run('key', 'Tab'); shot('00-explorer-next-row-keyboard')
        run('key', 'Return'); shot('00-explorer-keyboard-open')
        # Open Editors row uses a disposable target already opened above.
        run('mousemove', '105', '145', 'click', '1'); shot('00-open-editors-row-focused')
        run('key', 'Tab', 'Tab'); shot('00-open-editors-next-focus')
        run('key', 'shift+Tab', 'Tab'); shot('00-open-editors-return-focus')
        run('key', 'Return'); shot('00-open-editors-keyboard-activate')
        # Existing terminal tab header, never the PTY content area.
        def terminal_events():
            log.flush()
            return [line.split('TERMINAL_UI ', 1)[1].strip() for line in (out / 'editor.log').read_text().splitlines() if 'TERMINAL_UI ' in line]
        start = len(terminal_events())
        run('mousemove', '350', '490', 'mousedown', '1')
        run('mousemove', '600', '220', 'mouseup', '1'); time.sleep(0.5)
        shot('00-terminal-header-focus')
        headers = [e for e in terminal_events()[start:] if e.startswith('event=focus:header:')]
        if not headers:
            raise RuntimeError('Terminal header focus seed missed')
        header_identity = headers[-1]
        run('key', 'Tab'); shot('00-terminal-header-next-focus')
        if not terminal_events()[-1].startswith('event=focus:close:'):
            raise RuntimeError('Terminal header Tab missed close')
        close_identity = terminal_events()[-1]
        run('key', 'shift+Tab'); shot('00-terminal-header-return-focus')
        if terminal_events()[-1] != header_identity:
            raise RuntimeError('Terminal reverse traversal did not return to same header')
        run('key', 'Return'); shot('00-terminal-header-keyboard-activate')
        run('key', 'space'); time.sleep(0.5)
        events = terminal_events()[start:]
        if events != [header_identity, close_identity, header_identity, 'event=activate:header', 'event=activate:header']:
            raise RuntimeError('Terminal header sequence or activation isolation failed')
        (out / 'terminal-keyboard-assertions.log').write_text('same_header_reverse=true\nclose_not_activated=true\nenter_space_header_only=true\n' + '\n'.join(events))
        # Separate disposable shells exercise both activation keys against
        # the same surviving original real PTY, plus modified-key isolation.
        original_pty_files = list(pty_audit.glob('*.input'))
        if len(original_pty_files) != 1:
            raise RuntimeError('Expected one audited original PTY')
        original_pty = original_pty_files[0]
        before_pty = original_pty.read_bytes()
        (out / 'terminal-pty-before.log').write_text(before_pty.hex() + '\n')
        shot('00-terminal-original-before-second')
        terminal_settings_file = config / 'settings.toml'
        terminal_dark_settings = terminal_settings_file.read_text()
        for close_key, suffix in [('Return', 'enter'), ('space', 'space-light')]:
            if suffix.endswith('light'):
                terminal_settings_file.write_text(terminal_dark_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1))
                time.sleep(3)
            run('key', 'ctrl+shift+F8'); time.sleep(3)
            start = len(terminal_events())
            run('mousemove', '570', '490', 'mousedown', '1')
            run('mousemove', '700', '220', 'mouseup', '1'); time.sleep(0.5)
            shot('00-terminal-second-header-' + suffix)
            headers = [e for e in terminal_events()[start:] if e.startswith('event=focus:header:')]
            if not headers or headers[-1] == header_identity:
                raise RuntimeError('New disposable terminal header not focused')
            run('key', 'Tab'); shot('00-terminal-second-close-focus-' + suffix)
            if not terminal_events()[-1].startswith('event=focus:close:') or terminal_events()[-1] == close_identity:
                raise RuntimeError('New terminal close target is not distinct')
            new_close_identity = terminal_events()[-1]
            run('key', 'shift+Tab')
            if terminal_events()[-1] != headers[-1]:
                raise RuntimeError('Second close reverse traversal missed header')
            run('key', 'Tab')
            if terminal_events()[-1] != new_close_identity:
                raise RuntimeError('Second header did not return to same close')
            shot('00-terminal-second-close-return-' + suffix)
            closes_before = terminal_events().count('event=activate:close')
            run('key', 'ctrl+Return'); time.sleep(1)
            shot('00-terminal-second-modified-no-close-' + suffix)
            if terminal_events().count('event=activate:close') != closes_before or original_pty.read_bytes() != before_pty:
                raise RuntimeError('Ctrl+Enter closed terminal or wrote to original PTY')
            run('key', close_key); time.sleep(2)
            shot('00-terminal-second-closed-' + suffix)
            if terminal_events().count('event=activate:close') != closes_before + 1:
                raise RuntimeError('Disposable terminal close must activate exactly once')
            # Native traversal immediately after destroying the focused close
            # must not write Tab or activation bytes into surviving PTY.
            tab_start = len(terminal_events())
            run('key', 'Tab'); shot('00-terminal-after-close-tab-' + suffix)
            post_tab = terminal_events()[tab_start:]
            (out / ('terminal-post-close-tab-' + suffix + '.log')).write_text('\n'.join(post_tab))
            after_pty = original_pty.read_bytes()
            (out / ('terminal-pty-after-' + suffix + '.log')).write_text(after_pty.hex() + '\n')
            (out / 'terminal-pty-all-input.log').write_text('\n'.join(f.name + '=' + f.read_bytes().hex() for f in pty_audit.glob('*.input')))
            if before_pty != after_pty:
                raise RuntimeError('Second terminal close/traversal leaked bytes into original PTY')
            if not any(e.startswith(('event=focus:header:', 'event=focus:close:')) for e in post_tab):
                raise RuntimeError('Post-close Tab did not reach a traced terminal header/next target')
            start = len(terminal_events())
            run('mousemove', '350', '490', 'mousedown', '1')
            run('mousemove', '600', '220', 'mouseup', '1'); time.sleep(0.5)
            if header_identity not in terminal_events()[start:] and terminal_events()[-1] != header_identity:
                raise RuntimeError('Original terminal header not preserved after close')
        terminal_settings_file.write_text(terminal_dark_settings); time.sleep(3)
        # A non-active disposable second tab must close by pointer without
        # selecting its header. Original prompt survives, no PTY bytes.
        run('key', 'ctrl+shift+F8'); time.sleep(3)
        run('mousemove', '350', '490', 'mousedown', '1')
        run('mousemove', '700', '220', 'mouseup', '1'); time.sleep(0.5)
        run('key', 'Return'); time.sleep(1)
        run('mousemove', '675', '490'); shot('00-terminal-pointer-nonactive-hover')
        pointer_start = len(terminal_events())
        pointer_closes = terminal_events().count('event=activate:close')
        run('click', '1'); time.sleep(2)
        shot('00-terminal-pointer-nonactive-closed')
        if terminal_events().count('event=activate:close') != pointer_closes + 1:
            raise RuntimeError('Pointer non-active close missed')
        if 'event=activate:header' in terminal_events()[pointer_start:]:
            raise RuntimeError('Pointer close also activated header')
        if original_pty.read_bytes() != before_pty:
            raise RuntimeError('Pointer close leaked input into original PTY')
        def close_last_keyboard(tag):
            run('mousemove', '350', '490', 'mousedown', '1')
            run('mousemove', '700', '220', 'mouseup', '1'); time.sleep(0.5)
            final_close_start = len(terminal_events())
            run('key', 'Tab', 'Return'); time.sleep(2)
            shot('00-terminal-last-closed-' + tag)
            new_focus = [e for e in terminal_events()[final_close_start:] if e.startswith('event=focus:new:')]
            if not new_focus:
                raise RuntimeError('Last close did not restore live New Terminal button focus')
        close_last_keyboard('new')
        # X focus moves to the root and back, not an in-app control. Empty
        # New Terminal must survive OS-level blur without FocusLost cleanup.
        run('windowfocus', '0'); time.sleep(1)
        run('windowfocus', '--sync', window); time.sleep(1)
        shot('00-terminal-empty-after-window-blur')
        final_inputs = {f.name: f.read_bytes() for f in pty_audit.glob('*.input')}
        def terminal_tab_count(name):
            from PIL import Image
            Image.open(out / (name + '.png')).crop((290, 470, 1140, 512)).resize((1700, 84)).save(out / 'terminal-count-crop.png')
            text = subprocess.run(['tesseract', str(out / 'terminal-count-crop.png'), 'stdout', '--psm', '11'], text=True, capture_output=True, check=True).stdout.lower()
            return text.count('linux') + text.count('default')
        new_actions = terminal_events().count('event=activate:new')
        creations = terminal_events().count('event=create:tab')
        run('key', 'x', 'shift+x'); time.sleep(0.5)
        shot('00-terminal-empty-after-letter')
        if terminal_events().count('event=create:tab') != creations:
            raise RuntimeError('Letter on empty New created a shell')
        run('key', 'ctrl+x'); time.sleep(0.5)
        shot('00-terminal-empty-after-ctrl-x')
        if terminal_events().count('event=create:tab') != creations:
            raise RuntimeError('Ctrl+x fallback created a shell')
        run('key', 'ctrl+Return'); time.sleep(1)
        shot('00-terminal-empty-after-ctrl-enter')
        empty_pixels = subprocess.run(['tesseract', str(out / '00-terminal-empty-after-ctrl-enter.png'), 'stdout', '--psm', '11'], text=True, capture_output=True, check=True).stdout
        if terminal_tab_count('00-terminal-empty-after-ctrl-enter') != 0 or 'Default' in empty_pixels or 'SYNTHETIC_PTY' in empty_pixels:
            raise RuntimeError('Ctrl+Enter created an unexpected profiled or default shell')
        if terminal_events().count('event=create:tab') != creations or len(list(pty_audit.glob('*.input'))) != len(final_inputs) or terminal_events().count('event=activate:new') != new_actions:
            raise RuntimeError('Ctrl+Enter incorrectly created terminal')
        run('key', 'Return'); time.sleep(3); shot('00-terminal-new-enter-recovered')
        if terminal_tab_count('00-terminal-new-enter-recovered') != 1 or terminal_events().count('event=create:tab') != creations + 1 or len(list(pty_audit.glob('*.input'))) != len(final_inputs) + 1 or any(f.read_bytes() for f in pty_audit.glob('*.input')):
            raise RuntimeError('New Enter failed or leaked input')
        close_last_keyboard('space')
        run('key', 'space'); time.sleep(3); shot('00-terminal-new-space-recovered')
        if any(f.read_bytes() for f in pty_audit.glob('*.input')):
            raise RuntimeError('New Space leaked input')
        # Last pointer close retains the previous hide-panel behavior.
        run('mousemove', '475', '490', 'click', '1'); time.sleep(2)
        shot('00-terminal-pointer-last-hidden')
        # Shell exit, not a close control, must also hide the terminal.
        run('key', 'ctrl+shift+F8'); time.sleep(3)
        run('mousemove', '600', '600', 'click', '1')
        run('type', '--clearmodifiers', 'exit'); run('key', 'Return'); time.sleep(3)
        shot('00-terminal-shell-exit-hidden')
        run('key', 'ctrl+shift+F8'); time.sleep(3)
        close_last_keyboard('palette')
        palette_creations = terminal_events().count('event=create:tab')
        run('key', 'F1'); time.sleep(1); shot('00-terminal-empty-palette-shortcut')
        from PIL import Image
        Image.open(out / '00-terminal-empty-palette-shortcut.png').crop((470, 0, 980, 365)).resize((1020, 730)).save(out / 'terminal-palette-ocr.png')
        palette_text = subprocess.run(['tesseract', str(out / 'terminal-palette-ocr.png'), 'stdout', '--psm', '6'], text=True, capture_output=True, check=True).stdout.lower()
        if not any(word in palette_text for word in ['toggle', 'command', 'open folder']):
            raise RuntimeError('Empty New shortcut did not visibly open command palette')
        if terminal_tab_count('00-terminal-empty-palette-shortcut') != 0 or terminal_events().count('event=create:tab') != palette_creations:
            raise RuntimeError('Empty-panel palette shortcut created a shell')
        run('type', '--clearmodifiers', 'zz_terminal_palette_focus_probe'); time.sleep(1)
        shot('00-terminal-empty-palette-typed')
        run('key', 'Escape'); time.sleep(1)
        run('key', 'ctrl+shift+F8'); time.sleep(3)
        close_last_keyboard('editor')
        run('mousemove', '600', '220', 'click', '1'); time.sleep(1)
        shot('00-terminal-empty-editor-click')
        run('key', 'ctrl+shift+F8'); time.sleep(3)
        close_last_keyboard('tab')
        final_inputs = {f.name: f.read_bytes() for f in pty_audit.glob('*.input')}
        run('key', 'Tab'); time.sleep(2); shot('00-terminal-last-closed-tab')
        if final_inputs != {f.name: f.read_bytes() for f in pty_audit.glob('*.input')}:
            raise RuntimeError('Last-tab Tab routed to dead/replacement PTY')
        run('key', 'ctrl+s'); time.sleep(1)
        if (project / 'multi_647_00.php').read_text() != '<?php // Synthetic mention navigation fixture.\n':
            raise RuntimeError('Post-last-close Tab silently changed source buffer')
        run('key', 'ctrl+shift+F8'); time.sleep(3)
        close_last_keyboard('shift-tab')
        reverse_creates = terminal_events().count('event=create:tab')
        run('key', 'shift+Tab'); time.sleep(2); shot('00-terminal-last-closed-shift-tab')
        run('key', 'ctrl+s'); time.sleep(1)
        if terminal_events().count('event=create:tab') != reverse_creates or (project / 'multi_647_00.php').read_text() != '<?php // Synthetic mention navigation fixture.\n':
            raise RuntimeError('Last-close ShiftTab created shell or changed source')
        run('key', 'ctrl+shift+F8'); time.sleep(3)
        close_last_keyboard('body')
        body_creates = terminal_events().count('event=create:tab')
        run('mousemove', '600', '600', 'click', '1')
        run('key', 'x'); time.sleep(2); shot('00-terminal-empty-body-typed')
        if terminal_events().count('event=create:tab') != body_creates:
            raise RuntimeError('Empty terminal body focus-away unexpectedly created a shell')
        # Focus-away hides the empty panel. The subsequent probe targets the
        # editor, not a PTY; remove it and verify the disposable buffer.
        run('key', 'Escape', 'ctrl+z', 'ctrl+s'); time.sleep(1)
        if (project / 'multi_647_00.php').read_text() != '<?php // Synthetic mention navigation fixture.\n':
            raise RuntimeError('Body focus-away probe did not restore disposable source')

        (out / 'terminal-second-tab-assertions.log').write_text('enter_space_close_once=true\nmodified_no_close=true\noriginal_pty_unchanged=true\npost_close_tab_no_input=true\noriginal_header_preserved=true\n' + '\n'.join(terminal_events()))
        # UI041: open configuration palette only. Never select a config.
        run('key', 'ctrl+shift+F7'); time.sleep(2)
        shot('00-debug-panel-initial')
        from PIL import Image
        Image.open(out / '00-debug-panel-initial.png').crop((0, 75, 249, 180)).resize((996, 420)).save(out / 'debug-label-ocr.png')
        tsv = subprocess.run(['tesseract', str(out / 'debug-label-ocr.png'), 'stdout', '--psm', '6', 'tsv'], text=True, capture_output=True, check=True).stdout
        import csv, io
        words = list(csv.DictReader(io.StringIO(tsv), delimiter='\t'))
        target = next((w for w in words if w.get('text', '').lower() == 'configuration...'), None)
        if target is None:
            target = next((w for w in words if w.get('text', '').lower().startswith('configuration')), None)
        if target is None:
            raise RuntimeError('Cannot find visible debug configuration control')
        debug_x = int((int(target['left']) + int(target['width']) / 2) / 4)
        debug_y = int((int(target['top']) + int(target['height']) / 2) / 4) + 75
        run('mousemove', str(debug_x), str(debug_y), 'mousedown', '1')
        run('mousemove', '700', '220', 'mouseup', '1'); time.sleep(0.5)
        run('key', 'shift+Tab', 'Tab'); time.sleep(0.5)
        shot('00-debug-configuration-focus')
        run('key', 'Tab'); shot('00-debug-configuration-next')
        run('key', 'shift+Tab'); shot('00-debug-configuration-return')
        creates_before_debug = terminal_events().count('event=create:tab')
        # Preserve the native keyboard target across a live theme change.
        # Escape from a palette may restore editor focus, so it is not a
        # reliable starting point for a canceled-pointer focus seed.
        debug_settings = (config / 'settings.toml').read_text()
        (config / 'settings.toml').write_text(debug_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1))
        time.sleep(3)
        shot('00-debug-configuration-light')
        run('key', 'Tab'); shot('00-debug-configuration-light-next')
        run('key', 'shift+Tab'); shot('00-debug-configuration-light-return')
        (config / 'settings.toml').write_text(debug_settings); time.sleep(3)
        def debug_events():
            # Rust eprintln! writes through stderr directly; flushing the
            # Python handle is not required for child visibility.
            return [line.split('DEBUG_UI ', 1)[1].strip() for line in (out / 'editor.log').read_text().splitlines() if 'DEBUG_UI ' in line]
        identities = [e for e in debug_events() if e.startswith('event=focus:')]
        if not identities:
            raise RuntimeError('Missing debug configuration focus identity')
        target_identity = identities[-1]
        before_enter = debug_events().count('event=activate:release')
        # A release without a matching press must not open anything.
        run('keyup', 'Return'); shot('00-debug-configuration-unowned-release')
        if debug_events().count('event=activate:release') != before_enter:
            raise RuntimeError('Unowned Return release activated configuration')
        run('key', 'ctrl+Return'); shot('00-debug-configuration-modified')
        run('keydown', 'Return'); time.sleep(1.5); shot('00-debug-configuration-held')
        if debug_events().count('event=activate:release') != before_enter:
            raise RuntimeError('Held or modified Return activated configuration')
        run('keyup', 'Return'); time.sleep(2); shot('00-debug-configuration-palette')
        if debug_events().count('event=activate:release') != before_enter + 1:
            raise RuntimeError('Return release did not activate exactly once')
        escape_start = len(debug_events())
        run('key', 'Escape'); time.sleep(1)
        run('keyup', 'Return'); shot('00-debug-configuration-post-escape-release')
        if debug_events().count('event=activate:release') != before_enter + 1:
            raise RuntimeError('Post-Escape Return release activated configuration')
        # Escape restores editor routing but may leave Floem's old view ID.
        # Move actual pointer focus away first, then seed the same control.
        # No editor key is sent until native focus ownership is observed.
        run('mousemove', '600', '220', 'click', '1'); time.sleep(0.5)
        escape_start = len(debug_events())
        run('mousemove', str(debug_x), str(debug_y), 'mousedown', '1')
        run('mousemove', '700', '220', 'mouseup', '1'); time.sleep(1)
        for attempt in range(12):
            if target_identity in debug_events()[escape_start:]:
                break
            start_focus = len(debug_events())
            run('key', 'shift+Tab'); time.sleep(1)
            if target_identity in debug_events()[start_focus:]:
                break
        else:
            raise RuntimeError('Native reverse traversal did not reacquire debug configuration identity')
        shot('00-debug-configuration-space-target')
        before_space = debug_events().count('event=activate:release')
        run('keydown', 'space'); time.sleep(1.5); shot('00-debug-configuration-space-held')
        if debug_events().count('event=activate:release') != before_space:
            raise RuntimeError('Held Space activated before release')
        run('keyup', 'space'); shot('00-debug-configuration-space-palette')
        if debug_events().count('event=activate:release') != before_space + 1:
            raise RuntimeError('Space release did not activate exactly once')
        run('key', 'Escape'); time.sleep(1)
        run('keyup', 'space'); shot('00-debug-configuration-space-unowned-release')
        if debug_events().count('event=activate:release') != before_space + 1:
            raise RuntimeError('Unowned Space release activated configuration')
        run('key', 'ctrl+s'); time.sleep(1)
        if (project / 'multi_647_00.php').read_text() != '<?php // Synthetic mention navigation fixture.\n':
            raise RuntimeError('Debug configuration traversal changed source buffer')
        if terminal_events().count('event=create:tab') != creates_before_debug:
            raise RuntimeError('Debug configuration UI created a terminal/process')
        # UI-042: resize the actual sidebar, preserve the existing handlers.
        # Record empty guidance in both themes, then add/remove one disposable
        # local breakpoint via the existing editor gutter without a DAP session.
        def breakpoint_text(name, width):
            Image.open(out / (name + '.png')).crop((0, 615, width - 2, 770)).resize((width * 3, 465)).save(out / 'debug-breakpoints-ocr.png')
            return subprocess.run(['tesseract', str(out / 'debug-breakpoints-ocr.png'), 'stdout', '--psm', '6'], capture_output=True, text=True, check=True).stdout.lower()
        initial = Image.open(out / '00-debug-panel-initial.png').convert('RGB')
        # Existing separator is a dark continuous vertical boundary at 249.
        if sum(initial.getpixel((249, y)) == initial.getpixel((249, 300)) for y in range(200, 600)) < 390:
            raise RuntimeError('Initial sidebar separator is not at expected 249px')
        for width, previous in [(400, 249), (180, 400)]:
            run('mousemove', str(previous), '300', 'mousedown', '1', 'mousemove', str(width), '300', 'mouseup', '1')
            time.sleep(1)
            for theme in ['dark', 'light']:
                themed = debug_settings if theme == 'dark' else debug_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1)
                if theme == 'light' and themed == debug_settings:
                    raise RuntimeError('Light theme replacement did not change settings')
                (config / 'settings.toml').write_text(themed); time.sleep(3)
                shot(f'00-debug-breakpoints-{width}-{theme}-empty')
            (config / 'settings.toml').write_text(debug_settings); time.sleep(3)
        breakpoint_probe = None
        for gutter_x, gutter_y in [(188, 94), (200, 94), (212, 94), (188, 112), (200, 112), (212, 112)]:
            run('mousemove', str(gutter_x), str(gutter_y), 'click', '1'); time.sleep(1)
            shot('00-debug-breakpoints-180-dark-populated')
            populated = breakpoint_text('00-debug-breakpoints-180-dark-populated', 180)
            if 'click the editor' not in populated and ('multi' in populated or '.php' in populated):
                breakpoint_probe = (gutter_x - 180, gutter_y)
                break
        if breakpoint_probe is None:
            raise RuntimeError('Bounded gutter probes did not produce visible populated breakpoint row')
        (config / 'settings.toml').write_text(debug_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1)); time.sleep(3)
        shot('00-debug-breakpoints-180-light-populated')
        run('mousemove', '180', '300', 'mousedown', '1', 'mousemove', '400', '300', 'mouseup', '1'); time.sleep(1)
        shot('00-debug-breakpoints-400-light-populated')
        (config / 'settings.toml').write_text(debug_settings); time.sleep(3)
        shot('00-debug-breakpoints-400-dark-populated')
        # UI-044: focus a populated navigation row without firing the jump.
        # Probe only synthetic saved bytes, never a DAP configuration.
        def breakpoint_focus(role):
            matches = [e for e in debug_events() if e.startswith('event=breakpoint:' + role + ':focus:')]
            return matches[-1] if matches else None
        def breakpoint_activations(role):
            return debug_events().count('event=breakpoint:' + role + ':activate:release')
        run('mousemove', '180', '666', 'mousedown', '1', 'mousemove', '700', '220', 'mouseup', '1')
        time.sleep(0.5)
        if not breakpoint_focus('jump'):
            raise RuntimeError('Breakpoint row focus seed failed')
        shot('00-debug-breakpoint-row-focus')
        # Follow native traversal, requiring a fresh focus trace per step.
        def breakpoint_tab_to(role):
            for _ in range(6):
                before = len(debug_events())
                run('key', 'Tab'); time.sleep(0.3)
                if any(e.startswith('event=breakpoint:' + role + ':focus:') for e in debug_events()[before:]):
                    return breakpoint_focus(role)
            raise RuntimeError('Native Tab did not reach breakpoint ' + role)
        remove_id = breakpoint_tab_to('remove')
        shot('00-debug-breakpoint-remove-focus')
        toggle_id = breakpoint_tab_to('toggle')
        shot('00-debug-breakpoint-toggle-focus')
        # A theme update must not recreate the focused control.
        (config / 'settings.toml').write_text(debug_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1)); time.sleep(3)
        shot('00-debug-breakpoint-toggle-light')
        run('key', 'shift+Tab'); time.sleep(0.3)
        if breakpoint_focus('remove') != remove_id:
            raise RuntimeError('Reverse traversal lost breakpoint remove identity')
        shot('00-debug-breakpoint-remove-light')
        run('key', 'shift+Tab'); time.sleep(0.3)
        shot('00-debug-breakpoint-row-light')
        run('key', 'Tab'); time.sleep(0.3)
        run('key', 'Tab'); time.sleep(0.3)
        if breakpoint_focus('toggle') != toggle_id:
            raise RuntimeError('Breakpoint toggle focus identity changed')
        (config / 'settings.toml').write_text(debug_settings); time.sleep(3)
        run('key', 'shift+Tab', 'shift+Tab'); time.sleep(0.3)
        shot('00-debug-breakpoint-row-native-dark')
        run('key', 'Tab', 'Tab'); time.sleep(0.3)
        shot('00-debug-breakpoint-toggle-native-dark')
        toggle_sync_before = debug_events().count('event=breakpoint:toggle:sync')
        remove_sync_baseline = debug_events().count('event=breakpoint:remove:sync')
        toggle_before = breakpoint_activations('toggle')
        jump_before = breakpoint_activations('jump')
        run('keyup', 'Return'); run('key', 'ctrl+Return'); time.sleep(0.3)
        if breakpoint_activations('toggle') != toggle_before:
            raise RuntimeError('Unowned or modified breakpoint key activated')
        run('keydown', 'space'); time.sleep(0.5)
        shot('00-debug-breakpoint-toggle-held')
        if breakpoint_activations('toggle') != toggle_before:
            raise RuntimeError('Held Space toggled breakpoint before release')
        run('keyup', 'space'); time.sleep(0.5)
        shot('00-debug-breakpoint-disabled')
        run('keyup', 'space'); time.sleep(0.3)
        if breakpoint_activations('toggle') != toggle_before + 1 or breakpoint_activations('jump') != jump_before:
            raise RuntimeError('Toggle release did not activate exactly once without jump')
        run('keydown', 'Return'); time.sleep(0.5)
        if breakpoint_activations('toggle') != toggle_before + 1:
            raise RuntimeError('Held Enter toggled before release')
        run('keyup', 'Return'); time.sleep(0.5)
        shot('00-debug-breakpoint-enabled')
        if breakpoint_activations('toggle') != toggle_before + 2 or breakpoint_focus('toggle') != toggle_id:
            raise RuntimeError('Toggle did not retain its identity')
        run('key', 'shift+Tab'); time.sleep(0.3)
        run('key', 'shift+Tab'); time.sleep(0.3)
        row_before = breakpoint_activations('jump')
        run('key', 'Return'); time.sleep(1)
        shot('00-debug-breakpoint-row-jumped')
        run('keyup', 'Return'); time.sleep(0.3)
        if breakpoint_activations('jump') != row_before + 1:
            raise RuntimeError('Breakpoint row Enter did not navigate once or left armed state')
        Image.open(out / '00-debug-breakpoint-row-jumped.png').crop((405, 35, 1138, 130)).resize((1466, 190)).save(out / 'breakpoint-jump-ocr.png')
        jump_text = subprocess.run(['tesseract', str(out / 'breakpoint-jump-ocr.png'), 'stdout', '--psm', '6'], text=True, capture_output=True, check=True).stdout.lower()
        if 'multi_647_00' not in jump_text:
            raise RuntimeError('Breakpoint jump target tab title not visible')
        run('key', 'ctrl+s'); time.sleep(0.3)
        if (project / 'multi_647_00.php').read_text() != '<?php // Synthetic mention navigation fixture.\n':
            raise RuntimeError('Breakpoint keyboard controls changed source bytes')
        # Remove is destructive to this view identity. No implicit editor
        # typing is sent after removal; unowned releases must remain inert.
        run('mousemove', '180', '666', 'mousedown', '1', 'mousemove', '700', '220', 'mouseup', '1')
        time.sleep(0.5)
        if not debug_events()[-1].startswith('event=breakpoint:jump:focus:'):
            raise RuntimeError('Second breakpoint row focus seed failed')
        breakpoint_tab_to('remove')
        remove_before = breakpoint_activations('remove')
        jump_before = breakpoint_activations('jump')
        run('keydown', 'space'); time.sleep(0.5)
        if breakpoint_activations('remove') != remove_before:
            raise RuntimeError('Held Remove activated early')
        run('keyup', 'space'); time.sleep(1)
        run('keyup', 'space'); time.sleep(0.3)
        shot('00-debug-breakpoint-keyboard-removed')
        if breakpoint_activations('remove') != remove_before + 1 or breakpoint_activations('jump') != jump_before:
            raise RuntimeError('Keyboard Remove did not fire once without jump')
        if 'click the editor' not in breakpoint_text('00-debug-breakpoint-keyboard-removed', 400):
            raise RuntimeError('Keyboard Remove did not restore empty guidance')
        if debug_events().count('event=breakpoint:toggle:sync') != toggle_sync_before + 2 or debug_events().count('event=breakpoint:remove:sync') != remove_sync_baseline + 1:
            raise RuntimeError('Breakpoint sync count differs from action count')
        # Pointer checkbox and Remove must not bubble into row navigation.
        run('mousemove', str(400 + breakpoint_probe[0]), str(breakpoint_probe[1]), 'click', '1'); time.sleep(1)
        jump_action_before = debug_events().count('event=breakpoint:jump:action')
        sync_before = debug_events().count('event=breakpoint:toggle:sync')
        run('mousemove', '39', '666', 'click', '1'); time.sleep(0.5)
        shot('00-debug-breakpoint-pointer-disabled')
        if debug_events().count('event=breakpoint:toggle:sync') != sync_before + 1 or debug_events().count('event=breakpoint:jump:action') != jump_action_before:
            raise RuntimeError('Pointer checkbox failed or bubbled into row')
        remove_sync_before = debug_events().count('event=breakpoint:remove:sync')
        run('mousemove', '21', '666', 'click', '1'); time.sleep(0.5)
        shot('00-debug-breakpoint-pointer-removed')
        if debug_events().count('event=breakpoint:remove:sync') != remove_sync_before + 1 or debug_events().count('event=breakpoint:jump:action') != jump_action_before:
            raise RuntimeError('Pointer Remove failed')
        if 'click the editor' not in breakpoint_text('00-debug-breakpoint-pointer-removed', 400):
            raise RuntimeError('Pointer Remove did not restore empty guidance')
        # Recreate for the existing pointer gutter add/remove regression.
        run('mousemove', str(400 + breakpoint_probe[0]), str(breakpoint_probe[1]), 'click', '1'); time.sleep(1)
        shot('00-debug-breakpoint-gutter-recreated')
        Image.open(out / '00-debug-breakpoint-gutter-recreated.png').crop((55, 655, 398, 690)).resize((1029, 105)).save(out / 'breakpoint-recreated-row-ocr.png')
        recreated_row = subprocess.run(['tesseract', str(out / 'breakpoint-recreated-row-ocr.png'), 'stdout', '--psm', '7'], text=True, capture_output=True, check=True).stdout.lower()
        if 'multi' not in recreated_row:
            raise RuntimeError('Gutter recreation did not produce breakpoint row')
        # Same location removes it; restored-empty assertion follows.
        run('mousemove', str(400 + breakpoint_probe[0]), str(breakpoint_probe[1]), 'click', '1'); time.sleep(1)
        shot('00-debug-breakpoints-400-dark-restored')
        restored = breakpoint_text('00-debug-breakpoints-400-dark-restored', 400)
        if 'click the editor' not in restored or 'multi' in restored:
            raise RuntimeError('Breakpoint restore did not remove the only visible row')
        run('mousemove', '400', '300', 'mousedown', '1', 'mousemove', '249', '300', 'mouseup', '1')
        run('key', 'ctrl+s'); time.sleep(1)
        if (project / 'multi_647_00.php').read_text() != '<?php // Synthetic mention navigation fixture.\n':
            raise RuntimeError('Breakpoints layout interaction changed source bytes')
        if terminal_events().count('event=create:tab') != creates_before_debug:
            raise RuntimeError('Breakpoints layout interaction created a terminal/process')
        gutter_file = project / 'gutter_fixture.py'
        gutter_original = ''.join(f'# Synthetic gutter line {i}\n' for i in range(1, 101))
        gutter_file.write_text(gutter_original)
        run('mousemove', '600', '220', 'click', '1')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'gutter_fixture.py'); run('key', 'Return'); time.sleep(4)
        run('key', 'ctrl+Home'); time.sleep(2)
        for region, wheel_x in [('breakpoint', 260), ('line-number', 310), ('lens', 278), ('action', 337)]:
            run('key', 'ctrl+Home'); time.sleep(1)
            shot('00-debug-gutter-before-wheel-' + region)
            run('mousemove', str(wheel_x), '94', 'click', '5'); time.sleep(1)
            shot('00-debug-gutter-after-wheel-' + region)
            wheel_before = Image.open(out / ('00-debug-gutter-before-wheel-' + region + '.png')).crop((255, 90, 335, 200)).tobytes()
            wheel_after = Image.open(out / ('00-debug-gutter-after-wheel-' + region + '.png')).crop((255, 90, 335, 200)).tobytes()
            if wheel_before == wheel_after:
                raise RuntimeError('Wheel over gutter ' + region + ' did not change visible line numbers')
        run('key', 'ctrl+Home'); time.sleep(2)
        for control, x in [('lens', 278), ('action', 337)]:
            run('mousemove', str(x), '94', 'click', '1'); time.sleep(1)
            shot('00-debug-gutter-' + control + '-menu')
            Image.open(out / ('00-debug-gutter-' + control + '-menu.png')).crop((350, 103, 755, 141)).resize((1215, 114)).save(out / 'gutter-menu-ocr.png')
            menu_text = subprocess.run(['tesseract', str(out / 'gutter-menu-ocr.png'), 'stdout', '--psm', '6'], text=True, capture_output=True, check=True).stdout.lower()
            menu_text = ' '.join(menu_text.split())
            if 'synthetic gutter ' + control not in menu_text:
                raise RuntimeError('Gutter ' + control + ' did not open its existing menu')
            empty_text = breakpoint_text('00-debug-gutter-' + control + '-menu', 249)
            if 'click the editor gutter' not in ' '.join(empty_text.split()):
                raise RuntimeError('Gutter ' + control + ' unexpectedly changed breakpoint state')
            run('key', 'Escape'); time.sleep(1)
        run('key', 'ctrl+s'); time.sleep(1)
        if gutter_file.read_text() != gutter_original:
            raise RuntimeError('Gutter controls changed disposable source bytes')
        # All Return keys below target the file palette, never the composer.
        core_file = project / 'core_pairs.php'
        core_original = '<?php\n()\n()\n'
        core_file.write_text(core_original)
        # Terminal owns ordinary typing after header activation. Reacquire
        # the editor before invoking its file palette, never type a path at PTY.
        run('mousemove', '600', '220', 'click', '1'); time.sleep(0.5)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'core_pairs.php')
        run('key', 'Return'); time.sleep(2)
        run('key', 'ctrl+Home', 'Down', 'Right', 'ctrl+alt+Down')
        shot('09-core-pair-carets')
        run('key', 'BackSpace'); shot('09a-core-pairs-deleted')
        run('key', 'ctrl+s'); time.sleep(1)
        if core_file.read_text() != '<?php\n\n\n':
            raise RuntimeError('Multi-caret Backspace did not remove both empty pairs')
        run('key', 'ctrl+z'); shot('09b-core-pairs-undo')
        run('key', 'ctrl+s'); time.sleep(1)
        if core_file.read_text() != core_original:
            raise RuntimeError('One undo did not restore both empty pairs')
        run('key', 'ctrl+shift+z'); shot('09c-core-pairs-redo')
        run('key', 'ctrl+s'); time.sleep(1)
        if core_file.read_text() != '<?php\n\n\n':
            raise RuntimeError('One redo did not delete both empty pairs')
        enter_file = project / 'core_enter.php'
        enter_file.write_text('<?php\n{}\n')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'core_enter.php')
        run('key', 'Return'); time.sleep(2)
        run('key', 'ctrl+Home', 'Down', 'Right'); shot('09d-core-enter-before')
        run('key', 'Return'); shot('09e-core-enter-expanded')
        run('key', 'ctrl+s'); time.sleep(1)
        if enter_file.read_text() != '<?php\n{\n  \n}\n':
            raise RuntimeError('Smart Enter did not expand an empty PHP brace pair')
        run('key', 'ctrl+z'); shot('09f-core-enter-undo')
        run('key', 'ctrl+s'); time.sleep(1)
        if enter_file.read_text() != '<?php\n{}\n':
            raise RuntimeError('One undo did not restore the empty brace pair')
        run('key', 'ctrl+shift+z'); shot('09g-core-enter-redo')
        run('key', 'ctrl+s'); time.sleep(1)
        if enter_file.read_text() != '<?php\n{\n  \n}\n':
            raise RuntimeError('One redo did not restore the expanded PHP brace pair')
        jump_source = project / 'jump_source.php'
        jump_target = project / 'jump_target.php'
        jump_source.write_text("<?php\nrequire './jump_target.php';\n")
        jump_target.write_text("<?php // Ctrl-click destination fixture.\n")
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'jump_source.php')
        run('key', 'Return'); time.sleep(2)
        shot('10-file-reference-source')
        run('mousemove', '500', '112', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(2); shot('10a-file-reference-target')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'jump_source.php')
        run('key', 'Return'); time.sleep(2)
        run('mousemove', '500', '112', 'click', '1')
        time.sleep(.08)
        run('keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(2); shot('10b-file-reference-rapid-click')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'jump_source.php')
        run('key', 'Return'); time.sleep(2)
        run('key', 'ctrl+Home', 'Down', 'End')
        run('type', '--clearmodifiers', ' // unsaved navigation check')
        shot('10c-file-reference-after-edit-source')
        run('mousemove', '450', '112', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(2); shot('10d-file-reference-after-edit-target')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'jump_source.php')
        run('key', 'Return'); time.sleep(2)
        # First plain click selects this source tab; a second click on the
        # same point carries a multi-click count while the modifier changes.
        run('mousemove', '440', '112', 'click', '1')
        time.sleep(.08)
        run('keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(2); shot('10e-file-reference-switched-target')
        if jump_source.read_text() != "<?php\nrequire './jump_target.php';\n":
            raise RuntimeError('Navigation unexpectedly saved the edited source')
        if jump_target.read_text() != "<?php // Ctrl-click destination fixture.\n":
            raise RuntimeError('Navigation changed the destination file')
        lsp_source = project / 'lsp_source.py'
        lsp_target = project / 'lsp_target.py'
        lsp_source.write_text('probe()\n# source symbol begins at the same coordinates as target\n')
        lsp_target.write_text("probe = 'Cross-file LSP destination at line 1 column 1'\n")
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'lsp_source.py')
        run('key', 'Return'); time.sleep(3)
        shot('11-lsp-equal-coordinates-source')
        run('mousemove', '355', '95', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(3); shot('11a-lsp-equal-coordinates-target')
        events = [json.loads(line) for line in lsp_log.read_text().splitlines()]
        if not any(event['method'] == 'textDocument/definition' for event in events):
            raise RuntimeError('Ctrl-click never reached the local LSP definition fixture')
        if any(event['method'] == 'textDocument/references' for event in events):
            raise RuntimeError('Cross-file coordinate collision incorrectly requested references')
        if lsp_source.read_text() != 'probe()\n# source symbol begins at the same coordinates as target\n':
            raise RuntimeError('LSP navigation changed source bytes')
        delayed_source = project / 'lsp_delayed.py'
        delayed_source.write_text('probe()\n# delayed definition response fixture\n')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'lsp_delayed.py')
        run('key', 'Return'); time.sleep(2)
        run('mousemove', '355', '95', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        # Wait for provider receipt, then change the document before its
        # intentionally delayed reply. The old response must not navigate.
        for _ in range(30):
            delayed_events = [json.loads(line) for line in lsp_log.read_text().splitlines()]
            received = any(event['method'] == 'textDocument/definition'
                and event['params']['textDocument']['uri'].endswith('/lsp_delayed.py')
                for event in delayed_events)
            if received:
                break
            time.sleep(.05)
        if not received:
            raise RuntimeError('Delayed definition fixture never received the click')
        run('key', 'End'); run('type', '--clearmodifiers', ' # unsaved revision after request')
        time.sleep(3); shot('11b-lsp-stale-response-after-edit')
        run('mousemove', '355', '95', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(3); shot('11c-lsp-fresh-response-after-edit')
        delayed_events = [json.loads(line) for line in lsp_log.read_text().splitlines()]
        delayed_requests = [event for event in delayed_events
            if event['method'] == 'textDocument/definition'
            and event['params']['textDocument']['uri'].endswith('/lsp_delayed.py')]
        if len(delayed_requests) != 2:
            raise RuntimeError('Expected both stale and fresh delayed definition requests')
        if delayed_source.read_text() != 'probe()\n# delayed definition response fixture\n':
            raise RuntimeError('Navigation unexpectedly saved the revised LSP source')
        settings_file = config / 'settings.toml'
        initial_settings = settings_file.read_text()
        settings_file.write_text(initial_settings + '\n[editor]\nauto-close-quotes = false\nauto-close-brackets = true\nskip-existing-closing = true\n')
        time.sleep(3)
        pairing_file = project / 'pairing_controls.php'
        pairing_file.write_text('')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'pairing_controls.php')
        run('key', 'Return'); time.sleep(2)
        run('type', '--clearmodifiers', '(')
        run('key', 'ctrl+s'); time.sleep(1); shot('12-pairing-brackets-enabled')
        if pairing_file.read_text() != '()':
            raise RuntimeError('Bracket pairing did not stay enabled independently')
        run('key', 'ctrl+a', 'BackSpace'); run('type', '--clearmodifiers', '"')
        run('key', 'ctrl+s'); time.sleep(1); shot('12a-pairing-quotes-disabled')
        if pairing_file.read_text() != '"':
            raise RuntimeError('Quote pairing setting did not reload or disable insertion')
        settings_file.write_text(initial_settings + '\n[editor]\nauto-close-quotes = true\nauto-close-brackets = true\nskip-existing-closing = false\n')
        time.sleep(3)
        run('key', 'ctrl+a', 'BackSpace'); time.sleep(1); run('type', '--clearmodifiers', '(')
        run('type', '--clearmodifiers', ')')
        run('key', 'ctrl+s'); time.sleep(1); shot('12b-pairing-closer-skip-disabled')
        if pairing_file.read_text() != '())':
            raise RuntimeError('Closer skip setting did not disable skipping independently')
        settings_file.write_text(initial_settings + '\n[editor]\nsmart-enter = false\nsmart-indent = true\n')
        time.sleep(3)
        enter_controls = project / 'enter_controls.php'
        enter_controls.write_text('<?php\n  {}\n')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'enter_controls.php')
        run('key', 'Return'); time.sleep(2)
        run('key', 'ctrl+Home', 'Down', 'End', 'Left', 'Return')
        run('key', 'ctrl+s'); time.sleep(1); shot('12c-smart-enter-disabled-indent-kept')
        if enter_controls.read_text() != '<?php\n  {\n  }\n':
            raise RuntimeError('Disabled Smart Enter should retain indentation without pair expansion')
        settings_file.write_text(initial_settings + '\n[editor]\nsmart-enter = false\nsmart-indent = false\n')
        time.sleep(3)
        run('key', 'ctrl+z'); run('key', 'Return')
        run('key', 'ctrl+s'); time.sleep(1); shot('12d-smart-indent-disabled')
        if enter_controls.read_text() != '<?php\n  {\n}\n':
            raise RuntimeError('Disabled smart indentation should insert a plain newline')
        settings_file.write_text(initial_settings + '\n[editor]\nauto-surround = false\n')
        time.sleep(3)
        literal_file = project / 'quote_literals.php'
        literal_file.write_text('\\"')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'quote_literals.php')
        run('key', 'Return'); time.sleep(2)
        run('key', 'ctrl+Home', 'Right')
        run('type', '--clearmodifiers', '"')
        run('key', 'ctrl+s'); time.sleep(1); shot('12e-escaped-quote-literal')
        if literal_file.read_text() != '\\""':
            raise RuntimeError('Escaped quote was skipped instead of inserted literally')
        run('key', 'ctrl+End', 'ctrl+shift+Home')
        run('type', '--clearmodifiers', ')')
        run('key', 'ctrl+s'); time.sleep(1); shot('12f-selection-replaced-by-closer')
        if literal_file.read_text() != ')':
            raise RuntimeError('Explicit selected range was not replaced by closer')
        context_file = project / 'pairing_context.php'
        context_text = '<?php\n// comment \n$value = "a value";\n\n'
        context_file.write_text(context_text)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'pairing_context.php')
        run('key', 'Return'); time.sleep(3)
        run('key', 'ctrl+Home', 'Down', 'End')
        run('type', '--clearmodifiers', '(')
        run('key', 'ctrl+s'); time.sleep(1); shot('13-pairing-comment-literal')
        expected_context = context_text.replace('// comment ', '// comment (')
        if context_file.read_text() != expected_context:
            raise RuntimeError('Comment context added an unwanted partner')
        run('key', 'ctrl+Home', 'Down', 'Down', 'End', 'Left', 'Left')
        run('type', '--clearmodifiers', '(')
        run('key', 'ctrl+s'); time.sleep(1); shot('13a-pairing-string-literal')
        expected_context = expected_context.replace('a value', 'a value(')
        if context_file.read_text() != expected_context:
            raise RuntimeError('String interior added an unwanted partner')
        run('key', 'ctrl+End')
        run('type', '--clearmodifiers', '(')
        run('key', 'ctrl+s'); time.sleep(1); shot('13b-pairing-code-partner')
        if context_file.read_text() != expected_context + '()':
            raise RuntimeError('Current PHP code context did not add a partner')
        bracket_file = project / 'bracket_highlights.php'
        bracket_text = '<?php\n{[()]}\n'
        bracket_file.write_text(bracket_text)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'bracket_highlights.php')
        run('key', 'Return'); time.sleep(3)
        run('key', 'ctrl+Home', 'Down', 'Home'); shot('14-bracket-opening-highlight')
        run('key', 'Right', 'Right'); shot('14a-bracket-inner-highlight')
        run('key', 'End', 'Left'); shot('14b-bracket-closing-highlight')
        run('key', 'Right'); shot('14c-bracket-after-closing-highlight')
        run('key', 'ctrl+shift+backslash'); shot('14d-bracket-jump-from-adjacent')
        if bracket_text.splitlines()[1] != '{[()]}':
            raise RuntimeError('Bracket fixture must have no trailing spaces')
        def assert_bracket_suffix(expected, name):
            # Escape dismisses any palette; copy must prove editor focus and
            # the command landing before resetting the cursor for probe two.
            run('key', 'Escape')
            # First select one character to reject a pre-existing selection,
            # then select to EOL to prove the exact target within this fixture.
            for key, wanted, probe in [('shift+Right', expected[0], 'char'), ('shift+End', expected, 'suffix')]:
                sentinel = 'BRACKET_CURSOR_' + name + '_' + probe
                subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input=sentinel, env=env, text=True, check=True, timeout=5)
                run('key', key); time.sleep(.15); run('key', 'ctrl+c'); time.sleep(.3)
                copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
                shot(name + '-' + probe + '-selection')
                if copied == sentinel or copied != wanted:
                    raise RuntimeError('Bracket jump cursor mismatch (palette must be closed and editor focused): ' + name + '/' + probe)
                # Never rely on Left collapsing a selection to its start.
                run('key', 'Home')
                for _ in range(6 - len(expected)):
                    run('key', 'Right')
        assert_bracket_suffix('{[()]}', '14d1-accelerator-opening')
        # The palette invokes the same existing movement without relying on
        # keyboard-layout translation of the backslash accelerator.
        run('key', 'F1'); time.sleep(1)
        run('type', '--clearmodifiers', 'match pairs'); shot('14e-match-pairs-command')
        run('key', 'Return'); time.sleep(1); shot('14f-match-pairs-command-result')
        assert_bracket_suffix('}', '14f1-palette-closing')
        run('key', 'ctrl+shift+backslash'); shot('14e-bracket-jump-back')
        assert_bracket_suffix('{[()]}', '14e1-accelerator-return')
        if bracket_file.read_text() != bracket_text:
            raise RuntimeError('Bracket navigation changed source bytes')
        run('key', 'End', 'shift+Left'); shot('14f-shift-arrow-still-selects')
        # Lexical adjacent matching must skip misleading quoted/comment braces.
        lexical_file = project / 'lexical_brackets.php'
        lexical_line = "{ $x = '}'; /* } */ [] }"
        lexical_text = '<?php\n' + lexical_line + '\n('
        lexical_file.write_text(lexical_text)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'lexical_brackets.php'); run('key', 'Return'); time.sleep(3)
        run('key', 'ctrl+Home', 'Down', 'Home'); shot('14g-lexical-opening')
        run('key', 'ctrl+shift+backslash'); shot('14h-lexical-jump-closing')
        def assert_lexical_cursor(expected, name):
            sentinel = 'LEXICAL_CURSOR_' + name
            subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input=sentinel, env=env, text=True, check=True, timeout=5)
            run('key', 'shift+End'); time.sleep(.15); run('key', 'ctrl+c'); time.sleep(.3)
            copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
            shot(name + '-selection')
            if copied == sentinel or copied != expected:
                raise RuntimeError('Lexical bracket cursor mismatch: ' + name)
            run('key', 'Home')
            for _ in range(len(lexical_line) - len(expected)):
                run('key', 'Right')
        assert_lexical_cursor('}', '14h1-lexical-closing')
        run('key', 'ctrl+shift+backslash')
        assert_lexical_cursor(lexical_line, '14h2-lexical-opening')
        # Jump is a no-op on a quoted brace, not a jump to a code brace.
        run('key', 'Home')
        for _ in range(lexical_line.index("'}'") + 1):
            run('key', 'Right')
        run('key', 'ctrl+shift+backslash'); shot('14i-quoted-brace-no-match')
        assert_lexical_cursor(lexical_line[lexical_line.index("'}'") + 1:], '14i1-quoted-no-jump')
        run('key', 'ctrl+End'); shot('14j-unmatched-dark')
        # Early settings rely on the dark default, so replacing a nonexistent
        # explicit dark line would silently leave this capture dark.
        bracket_dark_settings = settings_file.read_text()
        # Strip this key in any section; restore the byte-exact prior text below.
        bracket_light_settings = re.sub(r'(?m)^color-theme\s*=.*\n?', '', bracket_dark_settings)
        bracket_light_settings = bracket_light_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1)
        if bracket_light_settings == bracket_dark_settings or 'color-theme = "Lapce Light"' not in bracket_light_settings:
            raise RuntimeError('Unmatched bracket light-theme fixture did not change settings')
        settings_file.write_text(bracket_light_settings)
        time.sleep(3); shot('14k-unmatched-light')
        settings_file.write_text(bracket_dark_settings)
        time.sleep(3)
        if lexical_file.read_text() != lexical_text:
            raise RuntimeError('Lexical bracket navigation changed source bytes')
        blade_paint_text = "<p>{{ $x }} {!! $x !!}</p>\n<?php $x = '('; ?>\n@php $y = '{'; @endphp\n"
        (project / 'blade_delimiter_paint.blade.php').write_text(blade_paint_text)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'blade_delimiter_paint.blade.php'); run('key', 'Return'); time.sleep(3)
        shot('14l-blade-host-tags-dark')
        settings_file.write_text(bracket_light_settings)
        time.sleep(3); shot('14m-blade-host-tags-light')
        settings_file.write_text(bracket_dark_settings)
        time.sleep(3)
        if (project / 'blade_delimiter_paint.blade.php').read_text() != blade_paint_text:
            raise RuntimeError('Blade paint capture changed source bytes')
        # Real native movement/copy on HTML, Blade and Vue. Core snapshot
        # tests alone do not establish editor focus, cursor routing or painting.
        def assert_mixed_suffix(line, expected, capture, retry_noop=None):
            for attempt in range(3):
                sentinel = 'MIXED_CURSOR_' + capture + '_' + str(attempt)
                subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input=sentinel, env=env, text=True, check=True, timeout=5)
                run('key', 'shift+End'); time.sleep(.15); run('key', 'ctrl+c'); time.sleep(.3)
                copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
                shot(capture + '-attempt-' + str(attempt))
                if copied != expected and (retry_noop is None or copied != retry_noop or attempt == 2):
                    raise RuntimeError('Mixed-language editor cursor mismatch: ' + capture)
                # Fixtures have no leading indentation, so Home is unambiguous
                # even with smart-home enabled. Never collapse via Left.
                run('key', 'Home')
                for _ in range(len(line) - len(copied)):
                    run('key', 'Right')
                if copied == expected:
                    if attempt > 0:
                        print('WARN mixed bracket lexer settle: ' + capture + ' passed attempt ' + str(attempt + 1), flush=True)
                    return
                # Only an exact no-op is retryable while syntax catches up.
                # Wrong target text, stale clipboard and last-attempt no-op fail.
                time.sleep(2)
                run('key', 'ctrl+shift+backslash')
        for mixed_index, extension in enumerate(['html', 'blade.php', 'vue']):
            script_line = "<script>function run() { const s = '}'; /* } */ [] }</script>"
            style_line = "<style>a { content: '}'; /* } */ }</style>"
            boundary_line = '<script>{</script><script>}</script>'
            marker = '<div>mixed fixture ' + extension + '</div>'
            mixed_text = marker + '\n' + script_line + '\n' + style_line + '\n' + boundary_line + '\n'
            mixed_file = project / ('mixed_bracket_nav.' + extension)
            mixed_file.write_text(mixed_text)
            run('key', 'ctrl+p'); time.sleep(1)
            run('type', '--clearmodifiers', mixed_file.name); run('key', 'Return'); time.sleep(3)
            prefix = '14n' + str(mixed_index) + '-' + extension.replace('.', '-')
            run('key', 'ctrl+Home')
            assert_mixed_suffix(marker, marker, prefix + '-file-marker')
            # Full screenshot includes the active filename and status language;
            # Blade must display Blade, not PHP, in manual pixel review.
            shot(prefix + '-active-file-language')
            for row, line, label in [(1, script_line, 'script'), (2, style_line, 'style')]:
                run('key', 'ctrl+Home')
                for _ in range(row):
                    run('key', 'Down')
                run('key', 'Home')
                for _ in range(line.index('{')):
                    run('key', 'Right')
                run('key', 'ctrl+shift+backslash')
                assert_mixed_suffix(line, line[line.rfind('}'):], prefix + '-' + label + '-closing', retry_noop=line[line.index('{'):])
                run('key', 'ctrl+shift+backslash')
                assert_mixed_suffix(line, line[line.index('{'):], prefix + '-' + label + '-opening')
            # Positive script/style jumps above prove the same accelerator
            # works before accepting this boundary-specific no-op.
            run('key', 'ctrl+Home', 'Down', 'Down', 'Down', 'Home')
            for _ in range(boundary_line.index('{')):
                run('key', 'Right')
            run('key', 'ctrl+shift+backslash')
            assert_mixed_suffix(boundary_line, boundary_line[boundary_line.index('{'):], prefix + '-boundary-no-jump')
            if mixed_file.read_text() != mixed_text:
                raise RuntimeError('Mixed bracket navigation changed disk source: ' + extension)
        enclosing_text = "<?php\n{ $x = '('; /* [ */ target(); }\n$x = '('; /* [ */ target();\n"
        (project / 'enclosing_lexical.php').write_text(enclosing_text)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'enclosing_lexical.php'); run('key', 'Return'); time.sleep(3)
        enclosing_settings = settings_file.read_text()
        for theme, base in [('dark',bracket_dark_settings),('light',bracket_light_settings)]:
            for row, line, capture in [(1,enclosing_text.splitlines()[1],'14o-enclosing-code-pair'),(2,enclosing_text.splitlines()[2],'14p-enclosing-no-false-string-pair')]:
                run('key', 'ctrl+Home')
                for _ in range(row):
                    run('key', 'Down')
                run('key', 'Home')
                for _ in range(line.index('target')+2):
                    run('key', 'Right')
                shots=[]
                for enabled in [False,True]:
                    current=re.sub(r'(?m)^highlight-matching-brackets\s*=.*\n?', '', base)
                    current=re.sub(r'(?m)^highlight-scope-lines\s*=.*\n?', '', current)
                    current=current.replace('[editor]\n','[editor]\nhighlight-scope-lines = false\nhighlight-matching-brackets = ' + str(enabled).lower() + '\n',1)
                    if current == base or ('highlight-matching-brackets = ' + str(enabled).lower()) not in current:
                        raise RuntimeError('Enclosing pixel fixture failed to update [editor] settings')
                    settings_file.write_text(current); time.sleep(3)
                    name=capture+'-'+theme+('-on' if enabled else '-off')
                    shot(name); shots.append(Image.open(out/(name+'.png')).convert('RGB'))
                    # Native selection/copy also proves the caret survived the
                    # settings reload; always reset with unindented Home.
                    sentinel='ENCLOSING_CARET_'+name
                    subprocess.run(['xclip','-selection','clipboard','-i'],input=sentinel,env=env,text=True,check=True,timeout=5)
                    run('key','shift+End'); time.sleep(.15); run('key','ctrl+c'); time.sleep(.3)
                    copied=subprocess.run(['xclip','-selection','clipboard','-o'],env=env,text=True,capture_output=True,check=True,timeout=5).stdout
                    if copied!=line[line.index('target')+2:]:
                        raise RuntimeError('Enclosing caret lost during settings reload: '+name)
                    run('key','Home')
                    for _ in range(line.index('target')+2):
                        run('key','Right')
                # Compare on/off pixels around bracket cells, excluding the
                # target identifier/caret. This fixture uses the fixed editor
                # font and window geometry already used by the earlier gates.
                # Both endpoint cells must change only for the genuine pair.
                from PIL import ImageChops
                diff=ImageChops.difference(shots[0],shots[1])
                x0,y0=338,94+row*18
                cells=[(x0-2,y0-4,x0+10,y0+15)]
                if row==1:
                    end=x0+(len(line)-1)*7.22
                    cells.append((int(end)-2,y0-4,int(end)+11,y0+15))
                changed=[sum(max(pixel)>20 for pixel in diff.crop(cell).getdata()) for cell in cells]
                if row==1 and not all(count>=4 for count in changed):
                    raise RuntimeError('Enclosing bracket endpoint pixel change missing: '+theme+' '+str(changed))
                if row==2:
                    # No pair means no outline pixels anywhere on the code
                    # row outside the caret area (scope lines disabled).
                    caret_x=int(x0+(line.index('target')+2)*7.22)
                    regions=[(330,y0-4,caret_x-4,y0+15),(caret_x+5,y0-4,950,y0+15)]
                    pixels=sum(max(pixel)>20 for region in regions for pixel in diff.crop(region).getdata())
                    if pixels>4:
                        raise RuntimeError('False enclosing highlight pixel change: '+theme+' '+str(pixels))
        settings_file.write_text(enclosing_settings); time.sleep(3)
        if (project / 'enclosing_lexical.php').read_text() != enclosing_text:
            raise RuntimeError('Enclosing lexical capture changed source bytes')
        run('key', 'ctrl+comma'); time.sleep(3); shot('16-settings-dark-wide')
        run('type', '--clearmodifiers', 'zz_no_setting_677')
        shot('16a-settings-no-results')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'font size')
        shot('16b-settings-filtered-sections')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'editor')
        shot('16c-settings-section-search')
        run('windowsize', window, '850', '640'); time.sleep(2)
        shot('16d-settings-dark-narrow')
        run('key', 'ctrl+a', 'BackSpace')
        shot('16e-settings-dark-narrow-reset')
        settings_file.write_text(settings_file.read_text().replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1))
        time.sleep(3); shot('16f-settings-light-narrow')
        run('windowsize', window, '1443', '796'); time.sleep(2)
        shot('16g-settings-light-wide')
        run('type', '--clearmodifiers', 'auto close quotes')
        shot('17-settings-toggle-filtered')
        run('key', 'Tab'); shot('17a-settings-toggle-keyboard-focus')
        run('key', 'space'); time.sleep(2); shot('17b-settings-toggle-keyboard-off')
        if 'auto-close-quotes = false' not in settings_file.read_text():
            raise RuntimeError('Keyboard settings toggle did not persist false')
        # Persistence reload rebuilds the boolean row, so reacquire the
        # visible search field before testing an independent dropdown.
        run('mousemove', '650', '99', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'keymap preset')
        shot('17c-settings-dropdown-filtered')
        run('key', 'Tab', 'space'); shot('17d-settings-dropdown-keyboard-open')
        run('key', 'Down'); shot('17e-settings-dropdown-keyboard-moved')
        run('key', 'Escape'); shot('17f-settings-dropdown-keyboard-cancel')
        run('mousemove', '650', '99', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'lexer')
        shot('17g-lexer-setting-default')
        run('key', 'Tab', 'space'); shot('17h-lexer-setting-options')
        run('key', 'Down', 'Return'); time.sleep(2)
        shot('17i-lexer-setting-lexilla')
        if 'lexer = "lexilla"' not in settings_file.read_text():
            raise RuntimeError('Lexer dropdown did not persist Lexilla')
        run('mousemove', '650', '99', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'lexer')
        run('key', 'Tab', 'space', 'Up', 'Return'); time.sleep(2)
        shot('17j-lexer-setting-logos-restored')
        if 'lexer = "logos"' not in settings_file.read_text():
            raise RuntimeError('Lexer dropdown did not persist Logos')

        settings_file.write_text(settings_file.read_text().replace('color-theme = "Lapce Light"', 'color-theme = "Lapce Dark"'))
        time.sleep(3); shot('18-composer-footer-dark-wide')
        run('mousemove', '1250', '660', 'click', '1')
        run('type', '--clearmodifiers', 'Footer wrapping preview only, never send')
        shot('18b-composer-footer-focused-wide')

        run('windowsize', window, '850', '640'); time.sleep(2)
        shot('18a-composer-footer-dark-narrow')
        run('mousemove', '690', '505', 'click', '1')
        shot('18c-composer-footer-focused-narrow')
        run('windowsize', window, '1443', '796'); time.sleep(2)
        run('mousemove', '650', '99', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'font size')
        shot('19-settings-search-before-section')
        run('mousemove', '300', '236', 'click', '1'); time.sleep(2)
        shot('19a-settings-section-clears-search')
        run('mousemove', '650', '99', 'click', '1')
        run('type', '--clearmodifiers', 'keymap preset')
        run('key', 'Tab', 'space', 'Down', 'Return'); time.sleep(2)
        shot('20-settings-dropdown-accepted')
        if 'keymap-preset = "vscode"' not in settings_file.read_text():
            raise RuntimeError('Dropdown keyboard acceptance did not persist vscode')
        run('mousemove', '650', '99', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'editor: font size')
        time.sleep(1); shot('21-settings-numeric-before')
        numeric_settings_before = settings_file.read_text()
        run('key', 'Tab')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'invalid-number')
        time.sleep(1); shot('21a-settings-numeric-invalid')
        if settings_file.read_text() != numeric_settings_before:
            raise RuntimeError('Invalid numeric setting changed persisted settings')
        # A read-only isolated settings file exercises real write failures.
        # Restore permissions even when the acceptance assertion fails.
        settings_file.chmod(0o444)
        try:
            run('mousemove', '650', '99', 'click', '1')
            run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'auto close quotes')
            time.sleep(1); run('key', 'Tab', 'space')
            time.sleep(1); shot('22-settings-toggle-save-failed')
            if settings_file.read_text() != numeric_settings_before:
                raise RuntimeError('Failed toggle write changed settings')
            run('mousemove', '650', '99', 'click', '1')
            run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'keymap preset')
            time.sleep(1); run('key', 'Tab', 'space', 'Home', 'Return')
            time.sleep(1); shot('22a-settings-dropdown-save-failed')
            if settings_file.read_text() != numeric_settings_before:
                raise RuntimeError('Failed dropdown write changed settings')
        finally:
            settings_file.chmod(0o644)
        # Escape returns to the menu trigger, preserving a predictable path.
        run('mousemove', '650', '14', 'click', '1'); run('key', 'Escape')
        # The palette owns focus after Escape; Tab starts toolbar traversal.
        run('key', 'Tab'); shot('23-toolbar-main-menu-focus')
        run('key', 'space'); shot('23a-toolbar-main-menu-open')
        run('key', 'Escape'); shot('26-main-menu-return-focus')
        run('key', 'Tab'); shot('26a-remote-menu-focus')
        run('key', 'space'); shot('26b-remote-menu-open')
        run('key', 'Escape'); shot('26c-remote-menu-return-focus')
        # Keyboard menu navigation only. Never activate a remote connection.
        run('key', 'space', 'Down'); shot('27-remote-menu-selected')
        run('key', 'Escape', 'shift+Tab', 'space', 'Down', 'Right')
        shot('27a-main-submenu-keyboard')
        run('key', 'Left'); shot('27b-main-submenu-back')
        run('key', 'Right', 'Down'); shot('28-menu-skips-separator')
        run('key', 'Right'); shot('28a-settings-submenu')
        run('key', 'End'); shot('28b-keyboard-shortcuts-selected')
        run('key', 'Return'); time.sleep(2); shot('28c-keyboard-shortcuts-activated')
        run('key', 'ctrl+shift+f'); time.sleep(2)
        run('type', '--clearmodifiers', 'zz_no_search_match_2026')
        time.sleep(2); shot('29-search-no-results')
        run('key', 'ctrl+a', 'BackSpace'); time.sleep(1); shot('29a-search-empty')
        run('type', '--clearmodifiers', 'Synthetic'); time.sleep(2)
        shot('30-search-matches')
        run('mousemove', '650', '499', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', '[')
        run('key', 'Tab', 'Tab', 'Tab'); shot('31-search-regex-keyboard-focus')
        run('key', 'space'); time.sleep(2); shot('31a-search-regex-toggle')
        run('mousemove', '650', '499', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', '(')
        time.sleep(2); shot('30a-search-invalid-regex')
        run('mousemove', '650', '499', 'click', '1')
        run('key', 'ctrl+a', 'BackSpace'); time.sleep(1)
        shot('30b-search-invalid-cleared')
        run('type', '--clearmodifiers', 'Synthetic')
        time.sleep(2); run('key', 'Tab', 'Tab', 'Tab', 'Tab')
        shot('32-search-file-keyboard-focus')
        run('key', 'space'); shot('32a-search-file-keyboard-collapsed')
        run('key', 'space', 'Tab'); shot('32b-search-result-keyboard-focus')
        run('key', 'Return'); time.sleep(2); shot('32c-search-result-keyboard-opened')
        run('key', 'Escape')
        run('mousemove', '120', '93', 'click', '1')
        shot('33-open-editors-header-collapsed')
        run('key', 'space'); shot('33a-open-editors-header-keyboard-expanded')
        run('key', 'space'); shot('33b-open-editors-header-keyboard-collapsed')
        (project / 'search_long.php').write_text('<?php // ' + 'é' * 160 + ' UNIQUE_LONG_MATCH ' + 'z' * 160 + '\n')
        run('mousemove', '650', '499', 'click', '1')
        run('key', 'ctrl+a'); run('type', '--clearmodifiers', 'UNIQUE_LONG_MATCH')
        time.sleep(2); shot('34-search-long-preview')
        run('key', 'Tab', 'Tab', 'Tab', 'Tab', 'Tab')
        shot('34a-search-long-keyboard-focus')
        run('key', 'Return'); time.sleep(2); shot('34b-search-long-column-destination')
        run('key', 'Escape'); shot('34c-search-long-destination-unobscured')
        run('mousemove', '1377', '783', 'click', '1')
        time.sleep(1); shot('35-status-line-ending-palette')
        run('key', 'Escape'); time.sleep(1)
        run('key', 'Tab'); shot('35a-status-language-keyboard-focus')
        run('key', 'Return'); time.sleep(1); shot('35b-status-language-palette')
        run('key', 'Escape')
        time.sleep(1); run('key', 'shift+Tab', 'shift+Tab')
        shot('36-status-cursor-keyboard-focus')
        run('key', 'Return'); time.sleep(1); shot('36a-status-goto-line-palette')
        run('key', 'Escape'); time.sleep(1)
        run('key', 'shift+Tab', 'shift+Tab', 'shift+Tab', 'shift+Tab')
        shot('37-status-diagnostics-keyboard-focus')
        run('key', 'Return'); time.sleep(1); shot('37a-status-problems-panel')
        run('key', 'shift+Tab'); shot('38-status-branch-keyboard-focus')
        run('key', 'Return'); time.sleep(1); shot('38a-status-branch-palette')
        run('key', 'Escape'); time.sleep(1); shot('38b-status-branch-focus-restored')
        run('key', 'Tab', 'Return'); time.sleep(1); shot('39-problems-empty-guidance')
        (project / 'related_target.py').write_text('# first related target\n# middle\n#   second related target\n')
        (project / 'diagnostics.py').write_text('# ERROR synthetic error\n# WARN synthetic warning\n')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'diagnostics.py'); run('key', 'Return')
        time.sleep(3); shot('40-problems-published')
        run('mousemove', '820', '518', 'click', '1'); shot('41-problems-warning-group-collapsed')
        run('key', 'space'); shot('41a-problems-warning-group-reopened')
        run('key', 'Tab'); shot('41b-problems-warning-keyboard-focus')
        run('key', 'Return'); time.sleep(1); shot('41c-problems-warning-destination')
        run('mousemove', '920', '540', 'click', '1')
        run('key', 'Tab'); shot('42-problems-related-first-focus')
        run('key', 'Tab'); shot('42a-problems-related-second-focus')
        run('key', 'Return'); time.sleep(1); shot('42b-problems-related-destination')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'diagnostics.py'); run('key', 'Return'); time.sleep(1)


        run('key', 'ctrl+a'); run('type', '--clearmodifiers', '# cleared synthetic diagnostics')
        time.sleep(3); shot('40a-problems-cleared')

        for relative, contents in {
            'app/Models/Post.php': '<?php\nnamespace App\\Models;\nclass Post {}\n',
            'app/Services/ReceiptService.php': '<?php\nnamespace App\\Services;\nclass ReceiptService {}\n',
            'routes/web.php': "<?php\nRoute::get('/users', fn () => null)->name('users.index');\nRoute::get('/named', fn () => null)->name('native.example');\n",
            'model_usage.php': '<?php\nPost::class;\n',
            'class_usage.php': '<?php\nReceiptService::class;\n',
            'route_usage.php': "<?php\nroute('users.index');\n",
        }.items():
            fixture = project / relative
            fixture.parent.mkdir(parents=True, exist_ok=True)
            fixture.write_text(contents)
        for source_name, x, capture in [('model_usage.php', 355, '44-model'), ('class_usage.php', 380, '45-class'), ('route_usage.php', 420, '46-route')]:
            run('key', 'ctrl+p'); time.sleep(1)
            run('type', '--clearmodifiers', source_name); run('key', 'Return'); time.sleep(2)
            shot(capture + '-source')
            run('mousemove', str(x), '112', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
            time.sleep(2); shot(capture + '-new-tab-target')

        (project / 'model_import_usage.php').write_text('<?php\nuse App\\Models\\Post;\nPost::query();\n')
        (project / 'class_import_usage.php').write_text('<?php\nuse App\\Services\\ReceiptService;\nnew ReceiptService();\n')
        for source_name, x, capture in [('model_import_usage.php', 355, '47-imported-model'), ('class_import_usage.php', 410, '48-imported-class')]:
            run('key', 'ctrl+p'); time.sleep(1)
            run('type', '--clearmodifiers', source_name); run('key', 'Return'); time.sleep(2)
            shot(capture + '-source')
            run('mousemove', str(x), '130', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
            time.sleep(2); shot(capture + '-destination-or-failure')
        # A fresh target outside Laravel's conventional directories proves that
        # composer mapping and import aliases work, not a basename search.
        (project / 'composer.json').write_text(json.dumps({'autoload': {'psr-4': {'App\\': 'app/', 'Domain\\': 'domain/'}}}))
        (project / 'domain').mkdir(exist_ok=True)
        (project / 'domain/Billing.php').write_text('<?php\nnamespace Domain;\nclass Billing {}\n')
        (project / 'alias_usage.php').write_text('<?php\nuse Domain\\Billing as Invoice;\nnew Invoice();\n')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'alias_usage.php'); run('key', 'Return'); time.sleep(2)
        shot('49-composer-alias-source')
        run('mousemove', '395', '130', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(2); shot('49a-composer-alias-new-target')
        # Assert the actual active destination, not merely a plausible tab
        # screenshot. This nonconventional target is unique in the workspace.
        subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input='NAV_COPY_SENTINEL_1', env=env, text=True, check=True, timeout=5)
        run('key', 'ctrl+a'); time.sleep(.15); run('key', 'ctrl+c'); time.sleep(.3)
        actual = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
        if actual == 'NAV_COPY_SENTINEL_1':
            raise RuntimeError('Editor copy did not replace navigation clipboard sentinel')
        if actual != '<?php\nnamespace Domain;\nclass Billing {}\n':
            raise RuntimeError('Composer-alias Ctrl-click did not activate exact Billing target')
        run('key', 'Right')
        # Return to the source via palette, make an unsaved edit, and repeat
        # the same alias gesture. Navigation must retain unsaved source text.
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'alias_usage.php'); run('key', 'Return'); time.sleep(2)
        # Source ends with a newline at column0; comment typing introduces
        # no new newline or indentation. Buffer deliberately stays unsaved.
        run('key', 'ctrl+End'); run('type', '--clearmodifiers', '// unsaved alias navigation sentinel')
        shot('49b-composer-alias-unsaved-source')
        run('mousemove', '395', '130', 'keydown', 'ctrl', 'click', '1', 'keyup', 'ctrl')
        time.sleep(2); shot('49c-composer-alias-unsaved-target')
        subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input='NAV_COPY_SENTINEL_2', env=env, text=True, check=True, timeout=5)
        run('key', 'ctrl+a'); time.sleep(.15); run('key', 'ctrl+c'); time.sleep(.3)
        actual = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
        if actual == 'NAV_COPY_SENTINEL_2':
            raise RuntimeError('Editor copy did not replace navigation clipboard sentinel')
        if actual != '<?php\nnamespace Domain;\nclass Billing {}\n':
            raise RuntimeError('Edited Composer-alias Ctrl-click activated wrong target')
        run('key', 'Right', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'alias_usage.php'); run('key', 'Return'); time.sleep(2)
        shot('49d-composer-alias-unsaved-restored')
        subprocess.run(['xclip', '-selection', 'clipboard', '-i'], input='NAV_COPY_SENTINEL_3', env=env, text=True, check=True, timeout=5)
        run('key', 'ctrl+a'); time.sleep(.15); run('key', 'ctrl+c'); time.sleep(.3)
        actual = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
        alias_source = '<?php\nuse Domain\\Billing as Invoice;\nnew Invoice();\n'
        if actual == 'NAV_COPY_SENTINEL_3':
            raise RuntimeError('Editor copy did not replace navigation clipboard sentinel')
        if actual != alias_source + '// unsaved alias navigation sentinel':
            raise RuntimeError('Composer-alias navigation lost unsaved source buffer')
        if (project / 'alias_usage.php').read_text() != alias_source:
            raise RuntimeError('Composer-alias navigation silently saved source')
        if (project / 'domain/Billing.php').read_text() != '<?php\nnamespace Domain;\nclass Billing {}\n':
            raise RuntimeError('Composer-alias navigation changed destination bytes')
        run('key', 'Right')
        # Laravel static detection requires its composer requirement on disk.
        composer_file = project / 'composer.json'
        composer_data = json.loads(composer_file.read_text())
        composer_data['require'] = {'laravel/framework': '^12.0'}
        composer_file.write_text(json.dumps(composer_data))
        (project / 'snippet_tab.php').write_text('<?php\n')
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'snippet_tab.php'); run('key', 'Return'); time.sleep(2)
        run('key', 'ctrl+End'); run('type', '--clearmodifiers', 'lv-livewire-component'); run('key', 'ctrl+space'); time.sleep(2)
        shot('51-snippet-completion-before-tab')
        run('key', 'Tab'); time.sleep(2); shot('51a-snippet-expanded-after-tab')
        run('key', 'Escape')
        comment_text = '<?php\n/** Documentation\n * Details to collapse\n */\n// First line comment\n// Second line comment\n# First hash comment\n# Second hash comment\n/* Block comment\nMore details\n*/\nfunction visible_after_comments() {}\n'
        (project / 'comment_folds.php').write_text(comment_text)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'comment_folds.php'); run('key', 'Return'); time.sleep(2)
        shot('50-comments-expanded')
        run('key', 'F1'); time.sleep(1); run('type', '--clearmodifiers', 'Fold All'); run('key', 'Return'); time.sleep(2)
        shot('50a-comments-folded')
        run('key', 'F1'); time.sleep(1); run('type', '--clearmodifiers', 'Unfold All'); run('key', 'Return'); time.sleep(2)
        shot('50b-comments-unfolded')
        if (project / 'comment_folds.php').read_text() != comment_text:
            raise RuntimeError('Folding changed comment source bytes')
        run('windowsize', window, '850', '640'); time.sleep(2); shot('43-problems-empty-narrow-dark')
        settings_file.write_text(settings_file.read_text().replace('color-theme = "Lapce Dark"', 'color-theme = "Lapce Light"'))
        time.sleep(3); shot('43a-problems-empty-narrow-light')
        run('windowsize', window, '1443', '796'); time.sleep(2); shot('43b-problems-empty-wide-light')
        settings_file.write_text(settings_file.read_text().replace('color-theme = "Lapce Light"', 'color-theme = "Lapce Dark"'))
        time.sleep(3); shot('43c-problems-empty-wide-dark')














        # Native PHP completion, PHP LSP deliberately absent in this profile.
        native_cases = [
            ('52-native-this', '<?php\nnamespace App; class NativeFixture { public function nativeSave() {} public function run() { $this->'),
            ('52a-native-new', '<?php\nnamespace App; class NativeModel {}\nnew '),
            ('52b-native-use', '<?php\nnamespace App; class NativeModel {}\nuse '),
            ('52c-project-route-string', "<?php\nroute('na"),
            ('52d-html-region', '<html><script>obj->'),
        ]
        for capture, text in native_cases:
            fixture = project / (capture + '.php')
            fixture.write_text(text)
            run('key', 'Escape', 'ctrl+p'); time.sleep(0.6)
            run('type', '--clearmodifiers', fixture.name); run('key', 'Return'); time.sleep(1.5)
            run('key', 'ctrl+End', 'ctrl+space'); time.sleep(2)
            shot(capture)
            run('key', 'Escape')
            if fixture.read_text() != text:
                raise RuntimeError('Native completion capture changed source without acceptance')

        # Apply readable diagnostic text only after existing settings/coordinate
        # fixtures. Their temporary [editor] tables must not become duplicates.
        settings_file.write_text(initial_settings + '\n[editor]\nfont-size = 15\nenable-error-lens = true\nerror-lens-font-size = 15\n')
        time.sleep(3)
        # P4 typed-receiver and conservative local-diagnostic checks, no PHP LSP.
        scope_cases = [
            ('53-typed-parameter', '<?php\nnamespace App; class ScopeUser {public function name(){}} function run(ScopeUser $user) {$user->na;}', 2),
            ('53a-inferred-new', '<?php\nnamespace App; class ScopeUser {public function name(){}} function run() {$user=new ScopeUser(); $user->na;}', 2),
            ('53b-phpdoc-var', '<?php\nnamespace App; class ScopeUser {public function name(){}} function run() {/** @var ScopeUser $user */ $user=find(); $user->na;}', 2),
            ('53c-scope-diagnostics', '<?php\nfunction localCheck() {\n    $unused=1;\n    echo $missing;\n    return;\n    echo 2;\n}\n', 0),
        ]
        for capture, text, back in scope_cases:
            fixture = project / (capture + '.php')
            fixture.write_text(text)
            run('key', 'Escape', 'ctrl+p'); time.sleep(0.6)
            run('type', '--clearmodifiers', fixture.name); run('key', 'Return'); time.sleep(1.5)
            run('key', 'ctrl+End')
            if back:
                run('key', *(['Left'] * back)); run('key', 'ctrl+space')
            time.sleep(2)
            if not back:
                # Explicitly show Problems via its status control. A new Wrap
                # control changes tab order; prior focus sequences aren't proof.
                run('mousemove', '40', '783', 'click', '1')
                time.sleep(1)
            shot(capture)
            # Read rendered pixels, not source labels or successful key dispatch.
            image = out / (capture + '.png')
            from PIL import Image
            ocr_image = out / (capture + '-ocr.png')
            pixels = Image.open(image)
            if back:
                pixels.crop((219, 76, 1000, 412)).resize((1562, 672)).save(ocr_image)
            else:
                # Warnings render in the Problems panel when inline error-lens
                # styling is hidden. Assert the actual visible diagnostic there.
                from PIL import ImageOps
                crop = pixels.crop((850, 510, 1430, 595)).convert('RGB')
                ImageOps.invert(crop).resize((1740, 255)).save(ocr_image)
            rendered = subprocess.run(['tesseract', str(ocr_image), 'stdout', '--psm', '11' if back else '6'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
            expected = 'native php' if back else 'undefined local variable'
            if expected not in rendered:
                raise RuntimeError('P4 rendered UI assertion failed: ' + capture + ': expected ' + expected)
            run('key', 'Escape')
            if fixture.read_text() != text:
                raise RuntimeError('Scope capture changed source without acceptance')

        # P0 regression: rapidly type the first 2-3 characters in a Laravel
        # controller, then verify the UI still handles keys and saves exact text.
        composer_data = json.loads(composer_file.read_text())
        composer_data.setdefault('require', {})['laravel/framework'] = '^12.0'
        composer_file.write_text(json.dumps(composer_data))
        (project / 'routes').mkdir(exist_ok=True)
        controller_dir = project / 'app/Http/Controllers'
        controller_dir.mkdir(parents=True, exist_ok=True)
        stall_fixture = controller_dir / 'TypingStallController.php'
        controller_before = '<?php\nnamespace App\\Http\\Controllers;\nuse Illuminate\\Http\\Request;\nclass TypingStallController { public function index(Request $request) {\n'
        stall_fixture.write_text(controller_before)
        run('key', 'Escape', 'ctrl+p'); time.sleep(0.6)
        run('type', '--clearmodifiers', stall_fixture.name); run('key', 'Return'); time.sleep(1.5)
        run('key', 'ctrl+End')
        stall_checks = []
        for prefix in ['req', '$request->inp', '$this->', 'response', 'Route::ge']:
            run('key', 'Escape', 'Home', 'shift+End')
            started = time.monotonic()
            run('type', '--clearmodifiers', '--delay', '15', prefix)
            run('key', 'Escape', 'ctrl+s')
            deadline = started + 2
            expected = controller_before + prefix
            while stall_fixture.read_text() != expected and time.monotonic() < deadline:
                time.sleep(0.05)
            elapsed = time.monotonic() - started
            if stall_fixture.read_text() != expected:
                shot('61a-controller-stall-failure')
                raise RuntimeError('Controller typing did not save exact text within 2 seconds: ' + prefix)
            stall_checks.append({'prefix': prefix, 'saved_seconds': elapsed})
        shot('61a-controller-typing-responsive')
        (out / 'controller-typing-latency.log').write_text(json.dumps(stall_checks, indent=2))

        # Explicit QA-only env+filename gate permits release-binary acceptance:
        # debug_assertions is false in the binary shipped by this workflow.
        slow_original_settings = settings_file.read_text()
        if '[editor]\n' in slow_original_settings:
            slow_settings = slow_original_settings.replace('[editor]\n', '[editor]\nauto-closing-matching-pairs = false\n', 1)
        else:
            slow_settings = slow_original_settings + '\n[editor]\nauto-closing-matching-pairs = false\n'
        assert slow_settings != slow_original_settings
        settings_file.write_text(slow_settings)
        time.sleep(2)
        slow_fixture = controller_dir / 'SlowScanController.php'
        (project / 'routes').mkdir(exist_ok=True)
        slow_before = "<?php\nnamespace App\\Http\\Controllers;\nroute('native"
        slow_fixture.write_text(slow_before)
        run('key', 'Escape', 'ctrl+p'); time.sleep(0.6)
        run('type', '--clearmodifiers', slow_fixture.name); run('key', 'Return'); time.sleep(1.5)
        def slow_markers():
            return (out / 'editor.log').read_text().count('QA_PROJECT_SCAN sleeping_ms=4000')
        def await_slow_start(before):
            deadline = time.monotonic() + 2
            while slow_markers() <= before and time.monotonic() < deadline:
                time.sleep(0.02)
            if slow_markers() <= before:
                raise RuntimeError('Synthetic slow project worker did not start')
        # No typing: a late result must appear, rather than being dropped.
        before = slow_markers()
        run('key', 'ctrl+End', 'ctrl+space'); await_slow_start(before)
        shot('61b-slow-worker-before-result')
        from PIL import Image
        ocr = out / '61b-slow-result-ocr.png'
        ImageOps.invert(Image.open(out / '61b-slow-worker-before-result.png').convert('RGB').crop((330, 145, 1030, 265))).resize((1400, 240)).save(ocr)
        rendered = subprocess.run(['tesseract', str(ocr), 'stdout', '--psm', '6'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
        if 'native.example' in rendered:
            raise RuntimeError('Slow-worker negative control already showed project result')
        time.sleep(4.5); shot('61b-slow-worker-no-typing')
        ImageOps.invert(Image.open(out / '61b-slow-worker-no-typing.png').convert('RGB').crop((330, 145, 1030, 265))).resize((1400, 240)).save(ocr)
        rendered = subprocess.run(['tesseract', str(ocr), 'stdout', '--psm', '6'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
        if 'native.example' not in rendered:
            raise RuntimeError('No-typing slow project result never appeared')
        # One character while scan runs, save before it can finish, then dismiss.
        run('key', 'Escape'); before = slow_markers()
        run('key', 'ctrl+space'); await_slow_start(before)
        started = time.monotonic()
        run('type', '--clearmodifiers', '.')
        run('key', 'ctrl+s')
        expected = slow_before + '.'
        while slow_fixture.read_text() != expected and time.monotonic() - started < 2:
            time.sleep(0.05)
        if slow_fixture.read_text() != expected:
            raise RuntimeError('Typing stalled behind a sleeping project worker')
        elapsed = time.monotonic() - started
        run('key', 'Escape'); time.sleep(4.5)
        shot('61b-slow-worker-typing-responsive')
        Image.open(out / '61b-slow-worker-typing-responsive.png').crop((219, 76, 1000, 412)).resize((1562, 672)).save(ocr)
        rendered = subprocess.run(['tesseract', str(ocr), 'stdout', '--psm', '11'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
        stale_discard_checked = 'native.example' not in rendered
        if not stale_discard_checked or slow_fixture.read_text() != expected:
            raise RuntimeError('Stale project result reopened dismissed popup or changed source')
        (out / 'slow-worker-typing.log').write_text(json.dumps({'worker_delay_ms': 4000, 'typing_save_seconds': elapsed, 'exact_text': True, 'no_typing_result_visible': True, 'stale_discard_checked': stale_discard_checked}))

        # Keep session open across one typed character: coalesced latest result
        # must appear after the old worker and the replacement worker finish.
        run('key', 'Home', 'shift+End'); run('type', '--clearmodifiers', "route('native")
        run('key', 'Escape'); before = slow_markers()
        run('key', 'ctrl+space'); await_slow_start(before)
        run('type', '--clearmodifiers', '.')
        deadline = time.monotonic() + 6
        while slow_markers() < before + 2 and time.monotonic() < deadline:
            time.sleep(0.05)
        if slow_markers() < before + 2:
            raise RuntimeError('Coalesced second project worker never started')
        deadline = time.monotonic() + 7
        while time.monotonic() < deadline:
            shot('61c-slow-worker-coalesced-result')
            Image.open(out / '61c-slow-worker-coalesced-result.png').crop((219, 76, 1000, 412)).resize((1562, 672)).save(ocr)
            rendered = subprocess.run(['tesseract', str(ocr), 'stdout', '--psm', '11'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
            if 'native.example' in rendered:
                break
        else:
            raise RuntimeError('Coalesced one-character slow result never appeared')
        run('key', 'Escape', 'ctrl+s'); time.sleep(0.3)
        if slow_fixture.read_text() != slow_before + '.':
            raise RuntimeError('Coalesced test changed source or typed outside route argument')

        settings_file.write_text(slow_original_settings)
        time.sleep(2)

        # UI-046: respect completion width preference without silent720px floor.
        completion_settings = settings_file.read_text()
        width_fixture = project / '52-native-this.php'
        # Existing native fixture remains unchanged; reopen via file palette.
        run('key', 'ctrl+p'); time.sleep(0.6)
        run('type', '--clearmodifiers', width_fixture.name); run('key', 'Return'); time.sleep(1)
        for preferred, theme in [(600, 'dark'), (320, 'dark'), (320, 'light'), (1000, 'light')]:
            import re
            preferred_settings = re.sub(r'(?m)^completion-width\s*=.*\n?', '', completion_settings)
            preferred_settings = preferred_settings.replace('[editor]\n', '[editor]\ncompletion-width = ' + str(preferred) + '\n', 1)
            if 'completion-width =' not in preferred_settings:
                preferred_settings += '\n[editor]\ncompletion-width = ' + str(preferred) + '\n'
            preferred_settings = re.sub(r'(?m)^color-theme\s*=.*\n?', '', preferred_settings)
            preferred_settings = preferred_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce ' + theme.title() + '"\n', 1)
            settings_file.write_text(preferred_settings); time.sleep(3)
            if preferred == 1000:
                run('windowsize', window, '850', '640'); time.sleep(2)
            run('key', 'Escape', 'ctrl+End', 'ctrl+space'); time.sleep(2)
            shot('61-completion-width-' + str(preferred) + '-' + theme)
            run('key', 'Escape')
        settings_file.write_text(completion_settings)
        run('windowsize', window, '1443', '796'); time.sleep(3)

        # P5 same-index Laravel scopes/facade members. Non-conventional domain
        # root prevents the old app/Models filename scanner satisfying the test.
        (project / 'domain').mkdir(exist_ok=True)
        composer_data = json.loads(composer_file.read_text())
        composer_data.setdefault('require', {})['laravel/framework'] = '^12.0'
        composer_file.write_text(json.dumps(composer_data))
        model_text = '<?php\nnamespace Domain;\nclass Ledger extends \\Illuminate\\Database\\Eloquent\\Model {\n    public function scopeSettled($query) { return $query; }\n}\n'
        (project / 'domain/Ledger.php').write_text(model_text)
        facade_text = '<?php\nnamespace Domain;\n/** @method static string deliver(string $text) */\nclass Relay extends \\Illuminate\\Support\\Facades\\Facade {}\n'
        (project / 'domain/Relay.php').write_text(facade_text)
        # A real native facade contract overlaps the bundled Cache pack.
        (project / 'domain/Cache.php').write_text('<?php\nnamespace Illuminate\\Support\\Facades;\n/** @method static mixed get(string $key) */\nclass Cache extends Facade {}\n')
        (project / 'domain/User.php').write_text('<?php\nnamespace Domain; class User {}\n')
        time.sleep(3)
        laravel_cases = [
            ('54e-native-qualified-class', '<?php\nnew User', 'user'),
            ('54d-cache-dedupe', '<?php\nuse Illuminate\\Support\\Facades\\Cache;\nCache::ge', 'get'),
            ('54-laravel-scope', '<?php\nuse Domain\\Ledger as Account;\nAccount::sett', 'settled'),
            ('54a-laravel-facade', '<?php\nuse Domain\\Relay as Mailer;\nMailer::deli', 'deliver'),
        ]
        for capture, text, expected in laravel_cases:
            fixture = project / (capture + '.php'); fixture.write_text(text)
            run('key', 'Escape', 'ctrl+p'); time.sleep(0.6)
            run('type', '--clearmodifiers', fixture.name); run('key', 'Return'); time.sleep(1.5)
            run('key', 'ctrl+End', 'ctrl+space'); time.sleep(2); shot(capture)
            pixels = Image.open(out / (capture + '.png'))
            ocr_image = out / (capture + '-ocr.png')
            pixels.crop((219, 76, 1100, 412)).resize((1762, 672)).save(ocr_image)
            rendered = subprocess.run(['tesseract', str(ocr_image), 'stdout', '--psm', '11'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
            if expected not in rendered or (capture != '54d-cache-dedupe' and 'native php' not in rendered):
                raise RuntimeError('P5 rendered native completion missing: ' + capture)
            if capture == '54d-cache-dedupe':
                # Popup only, source text itself is outside this crop.
                rows = [line.strip() for line in rendered.splitlines() if line.strip() == 'get']
                if len(rows) > 1:
                    raise RuntimeError('Duplicate Cache::get rows rendered')
            run('key', 'Escape')
            if fixture.read_text() != text:
                raise RuntimeError('Laravel completion changed source without acceptance')
        # Constructor project-class acceptance. No PHP language server is
        # installed in this profile. Distinct namespace/file proves project
        # index lookup rather than a same-buffer declaration or bundled pack.
        service_dir = project / 'domain/Services'
        service_dir.mkdir(exist_ok=True)
        (service_dir / 'InvoiceDispatchService.php').write_text(
            '<?php\nnamespace Domain\\Services;\nclass InvoiceDispatchService {}\n')
        # Read the actual background index, never assume a fixed sleep means
        # a newly created subtree has been observed by the recursive watcher.
        manifest_ready = False
        manifest_deadline = time.monotonic() + 20
        while time.monotonic() < manifest_deadline:
            for manifest_path in (home / '.local/share').glob('**/indexed-files-v1.json'):
                try:
                    manifest = json.loads(manifest_path.read_text())
                except (OSError, ValueError):
                    continue
                if any(symbol.get('qualified') == 'Domain\\Services\\InvoiceDispatchService'
                       for file in manifest.get('files', []) for symbol in file.get('symbols', [])):
                    (out / 'constructor-index-manifest.log').write_text(json.dumps(manifest, indent=2))
                    manifest_ready = True
                    break
            if manifest_ready:
                break
            time.sleep(0.2)
        if not manifest_ready:
            observed = []
            for manifest_path in (home / '.local/share').glob('**/indexed-files-v1.json'):
                observed.append(str(manifest_path) + '\n' + manifest_path.read_text())
            (out / 'constructor-index-manifest.log').write_text('\n'.join(observed))
            raise RuntimeError('Constructor fixture never reached background indexed-file manifest')
        constructor_cases = [
            ('54f-constructor-empty', '', 'InvoiceDispatchService'),
            ('54g-constructor-partial', 'InvoiceDis', 'InvoiceDispatchService'),
            ('54h-constructor-promoted', 'private InvoiceDis', 'private InvoiceDispatchService'),
            ('54i-constructor-nullable', '?InvoiceDis', '?InvoiceDispatchService'),
            ('54j-constructor-second', 'string $name, InvoiceDis', 'string $name, InvoiceDispatchService'),
            ('54k-constructor-multiline', '\n        string $name,\n        InvoiceDis', '\n        string $name,\n        InvoiceDispatchService'),
        ]
        for capture, slot, replacement in constructor_cases:
            prefix = '<?php\nnamespace App\\Http\\Controllers;\n\nclass ConstructorFixture {\n    public function __construct('
            text = prefix + slot
            fixture = project / (capture + '.php')
            fixture.write_text(text)
            run('key', 'Escape', 'ctrl+p'); time.sleep(0.6)
            run('type', '--clearmodifiers', fixture.name); run('key', 'Return'); time.sleep(1.5)
            run('key', 'ctrl+End', 'ctrl+space'); time.sleep(2)
            shot(capture + '-popup')
            if not slot:
                empty_pixels = Image.open(out / (capture + '-popup.png'))
                empty_ocr = out / (capture + '-empty-ocr.png')
                empty_pixels.crop((219, 76, 1300, 530)).resize((2162, 908)).save(empty_ocr)
                empty_rendered = subprocess.run(['tesseract', str(empty_ocr), 'stdout', '--psm', '11'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
                if 'native php' not in empty_rendered or not any(name in empty_rendered for name in ['billing', 'cache', 'ledger', 'relay', 'scopeuser', 'nativefixture', 'invoicedispatchservice']):
                    raise RuntimeError('Empty constructor Ctrl+Space did not list project class: ' + capture)
            # On an empty slot, narrow the already-open popup rather than
            # relying on global alphabetical ordering of thousands of classes.
            if not slot:
                run('type', '--clearmodifiers', 'InvoiceDis'); time.sleep(2)
                shot(capture + '-filtered')
            pixels = Image.open(out / (capture + ('-filtered.png' if not slot else '-popup.png')))
            ocr_image = out / (capture + '-ocr.png')
            pixels.crop((219, 76, 1300, 530)).resize((2162, 908)).save(ocr_image)
            rendered = subprocess.run(['tesseract', str(ocr_image), 'stdout', '--psm', '11'], env=env, text=True, capture_output=True, check=True, timeout=20).stdout.lower()
            if 'invoicedispatchservice' not in re.sub(r'\s+', '', rendered):
                raise RuntimeError('Constructor project-class row absent: ' + capture)
            run('key', 'Return'); time.sleep(1)
            shot(capture + '-accepted')
            expected = prefix.replace('\n\nclass', '\n\nuse Domain\\Services\\InvoiceDispatchService;\n\nclass') + replacement
            sentinel = 'CONSTRUCTOR_CLIPBOARD_SENTINEL_' + capture
            subprocess.run(['xclip', '-selection', 'clipboard'], input=sentinel, env=env, text=True, check=True, timeout=5)
            copied = sentinel
            for _ in range(12):
                run('key', 'ctrl+a', 'ctrl+c'); time.sleep(0.15)
                copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
                if copied != sentinel:
                    break
            if copied.count('use Domain\\Services\\InvoiceDispatchService;') != 1:
                raise RuntimeError('Constructor import missing or duplicated: ' + capture)
            if copied != expected:
                (out / (capture + '-actual.txt')).write_text(copied)
                (out / (capture + '-expected.txt')).write_text(expected)
                raise RuntimeError('Constructor acceptance did not insert exact short type + use: ' + capture)
            run('key', 'Escape', 'ctrl+s'); time.sleep(0.5)
            if fixture.read_text() != expected:
                raise RuntimeError('Constructor source save mismatch: ' + capture)
            print('CONSTRUCTOR_IMPORT_PASS', capture, flush=True)
            # Keep accepted fixtures on disk until this disposable project is
            # removed. Deleting an open file dispatches a watched-file close
            # and can steal focus from the following case with save dialogs.
        # Already-imported and conflicting short names must not add a second
        # use or silently bind the constructor to the wrong class.
        for capture, existing, expected_type in [
            ('54l-constructor-imported', 'Domain\\Services\\InvoiceDispatchService', 'InvoiceDispatchService'),
            ('54m-constructor-conflict', 'Other\\InvoiceDispatchService', '\\Domain\\Services\\InvoiceDispatchService'),
        ]:
            prefix = '<?php\nnamespace App\\Http\\Controllers;\n\nuse ' + existing + ';\n\nclass ConstructorFixture {\n    public function __construct('
            fixture = project / (capture + '.php')
            fixture.write_text(prefix + 'InvoiceDis')
            run('key', 'Escape', 'ctrl+p'); time.sleep(0.6)
            run('type', '--clearmodifiers', fixture.name); run('key', 'Return'); time.sleep(1.5)
            run('key', 'ctrl+End', 'ctrl+space'); time.sleep(2)
            shot(capture + '-popup')
            run('key', 'Return'); time.sleep(1)
            shot(capture + '-accepted')
            sentinel = 'CONSTRUCTOR_NEGATIVE_SENTINEL_' + capture
            subprocess.run(['xclip', '-selection', 'clipboard'], input=sentinel, env=env, text=True, check=True, timeout=5)
            copied = sentinel
            for _ in range(12):
                run('key', 'ctrl+a', 'ctrl+c'); time.sleep(0.15)
                copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
                if copied != sentinel:
                    break
            if copied != prefix + expected_type or copied.count('use ') != 1:
                (out / (capture + '-actual.txt')).write_text(copied)
                raise RuntimeError('Constructor duplicate/conflicting import: ' + capture)
            run('key', 'Escape', 'ctrl+s'); time.sleep(0.5)
            if fixture.read_text() != prefix + expected_type:
                raise RuntimeError('Constructor negative source save mismatch: ' + capture)
            print('CONSTRUCTOR_IMPORT_PASS', capture, flush=True)
        # Exact indexed method/comment byte targets, never a basename search.
        for capture, text, expected_source in [
            ('54b-laravel-definition-target', '<?php\nuse Domain\\Ledger as Account;\nAccount::settled();\n', model_text),
            ('54c-facade-definition-target', '<?php\nuse Domain\\Relay as Mailer;\nMailer::deliver();\n', facade_text),
        ]:
            fixture = project / (capture + '.php'); fixture.write_text(text)
            run('key', 'ctrl+p'); time.sleep(0.6)
            run('type', '--clearmodifiers', fixture.name); run('key', 'Return'); time.sleep(1.5)
            run('key', 'ctrl+End', 'Up', 'End', 'Left', 'Left', 'Left', 'Left', 'F12'); time.sleep(2)
            shot(capture)
            run('key', 'ctrl+a', 'ctrl+c'); time.sleep(0.3)
            copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
            run('key', 'Escape')
            if copied != expected_source:
                raise RuntimeError('P5 definition did not open exact indexed target: ' + capture)

        # P6 event-path responsiveness during a real background index burst.
        responsive = project / '55-indexing-responsive.php'
        responsive.write_text('<?php\n// ')
        run('key', 'ctrl+p'); time.sleep(0.6)
        run('type', '--clearmodifiers', responsive.name); run('key', 'Return'); time.sleep(1)
        run('key', 'ctrl+End')
        bulk = project / 'domain/Bulk'; bulk.mkdir(exist_ok=True)
        burst_start = time.monotonic()
        for index in range(2000):
            (bulk / ('Item' + str(index) + '.php')).write_text('<?php namespace Domain\\Bulk; class Item' + str(index) + ' {public function save(){}}\n')
        input_start = time.monotonic()
        run('type', '--clearmodifiers', 'responsive-during-index-burst')
        run('key', 'ctrl+a', 'ctrl+c'); time.sleep(0.3)
        copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, text=True, capture_output=True, check=True, timeout=5).stdout
        event_ms = (time.monotonic()-input_start)*1000
        shot('55-indexing-responsive')
        if copied != '<?php\n// responsive-during-index-burst':
            raise RuntimeError('P6 UI input lost during index burst')
        run('key', 'Escape')
        (out / 'php-ui-indexing-benchmark.log').write_text('files=2000 event_type_select_copy_ms=' + str(event_ms) + ' burst_to_capture_ms=' + str((time.monotonic()-burst_start)*1000) + ' includes_xdotool_and_300ms_clipboard_wait=true\n')

        # Disposable Git repository. No remote or destructive UI action.
        def git_fixture(*args):
            return subprocess.run(['git', '-C', str(project), *args], env=env, check=True, capture_output=True, text=True).stdout
        git_fixture('init')
        git_fixture('config', 'user.name', 'Synthetic QA')
        git_fixture('config', 'user.email', 'qa@example.invalid')
        scm_file = project / 'a_scm_keyboard.php'
        scm_file.write_text('<?php // before keyboard diff fixture\n')
        (project / '.gitignore').write_text('*\n!.gitignore\n!a_scm_keyboard.php\n!a_scm_staged.php\n')
        git_fixture('add', 'a_scm_keyboard.php', '.gitignore')
        git_fixture('commit', '-m', 'Synthetic baseline')
        scm_after = '<?php // after keyboard diff fixture\n'
        scm_file.write_text(scm_after)
        staged_file = project / 'a_scm_staged.php'
        staged_after = '<?php // staged keyboard diff fixture\n'
        staged_file.write_text(staged_after)
        git_fixture('add', 'a_scm_staged.php')
        before_status = git_fixture('status', '--porcelain=v1')
        time.sleep(5)
        run('key', 'ctrl+shift+F9'); time.sleep(2)
        shot('56-scm-keyboard-baseline')
        def scm_events():
            log.flush()
            return [line.split('SCM_UI ', 1)[1].strip() for line in (out / 'editor.log').read_text().splitlines() if 'SCM_UI ' in line]
        # Locate the actual named row, never guess a position near Commit.
        import csv, io
        from PIL import Image
        Image.open(out / '56-scm-keyboard-baseline.png').crop((0, 0, 249, 796)).resize((996, 3184)).save(out / '56-scm-ocr.png')
        tsv = subprocess.run(['tesseract', str(out / '56-scm-ocr.png'), 'stdout', '--psm', '6', 'tsv'], check=True, capture_output=True, text=True).stdout
        targets = [r for r in csv.DictReader(io.StringIO(tsv), delimiter='\t')
                   if 'a_scm_keyboard' in r['text'] ]
        if len(targets) != 1:
            raise RuntimeError('Cannot locate unique SCM fixture row in actual baseline pixels')
        target = targets[0]
        row_x = (int(target['left']) + int(target['width']) // 2) // 4
        row_y = (int(target['top']) + int(target['height']) // 2) // 4
        def focus_scm_row():
            # PointerDown seeds focus, releasing outside cancels Click, so
            # it cannot open the diff and transfer focus into its editor.
            seed_start = len(scm_events())
            run('mousemove', str(row_x), str(row_y), 'mousedown', '1')
            run('mousemove', '600', '200', 'mouseup', '1'); time.sleep(1)
            if any('open-diff' in e or 'diff-tab' in e for e in scm_events()[seed_start:]):
                raise RuntimeError('SCM pointer focus seed accidentally activated a diff')
        before_seed = len(scm_events())
        focus_scm_row()
        seeded = scm_events()[before_seed:]
        focused = [e for e in seeded if e.startswith('event=focus:row:')]
        if not focused:
            raise RuntimeError('SCM row focus seed missed; inspect56 baseline before adjusting coordinates')
        row_focus = focused[-1]
        run('key', 'Tab'); shot('56a-scm-next-focus')
        if not scm_events()[-1].startswith('event=focus:checkbox:'):
            raise RuntimeError('SCM Tab did not reach its commit checkbox')
        run('key', 'shift+Tab'); shot('56b-scm-return-focus')
        if scm_events()[-1] != row_focus:
            raise RuntimeError('SCM reverse traversal did not return to same row')
        before_open = len(scm_events())
        run('key', 'Return'); time.sleep(2); shot('56c-scm-open-diff')
        if 'event=diff-tab-opened' not in scm_events()[before_open:]:
            raise RuntimeError('SCM Return did not open an actual diff tab')
        # Return moves editor focus, so reacquire and validate row first.
        focus_scm_row()
        before_space = len(scm_events())
        run('key', 'space'); time.sleep(1); shot('56d-scm-space-open-diff')
        if 'event=diff-tab-opened' not in scm_events()[before_space:]:
            raise RuntimeError('SCM Space did not open an actual diff tab')
        focus_scm_row()
        run('key', 'Tab'); time.sleep(1)
        if not scm_events()[-1].startswith('event=focus:checkbox:'):
            raise RuntimeError('SCM checkbox focus missing before Space')
        checkbox_focus = scm_events()[-1]
        before_check = len(scm_events())
        run('key', 'space'); time.sleep(1); shot('56e-scm-checkbox-toggled')
        check_events = scm_events()[before_check:]
        if not any(e.startswith('event=checkbox ') for e in check_events) or any('diff-tab' in e for e in check_events):
            raise RuntimeError('SCM checkbox Space failed or opened a diff')
        run('key', 'Tab', 'shift+Tab'); time.sleep(1); shot('56f-scm-checkbox-focus-retained')
        if scm_events()[-1] != checkbox_focus:
            raise RuntimeError('SCM checkbox toggle destroyed its focus identity')
        run('key', 'space'); time.sleep(1)
        checks = [e for e in scm_events()[before_check:] if e.startswith('event=checkbox ')]
        if len(checks) != 2 or checks[0] == checks[1]:
            raise RuntimeError('SCM checkbox state did not toggle and restore')
        # Exercise the staged row separately; source reuse is not acceptance.
        staged_targets = [r for r in csv.DictReader(io.StringIO(tsv), delimiter='\t')
                          if 'a_scm_staged' in r['text']]
        if len(staged_targets) != 1:
            raise RuntimeError('Cannot locate unique staged SCM row')
        staged_target = staged_targets[0]
        staged_x = (int(staged_target['left']) + int(staged_target['width']) // 2) // 4
        staged_y = (int(staged_target['top']) + int(staged_target['height']) // 2) // 4
        before_seed = len(scm_events())
        run('mousemove', str(staged_x), str(staged_y), 'mousedown', '1')
        run('mousemove', '600', '200', 'mouseup', '1'); time.sleep(1)
        seeded = scm_events()[before_seed:]
        if any('open-diff' in e or 'diff-tab' in e for e in seeded) or not seeded or not seeded[-1].startswith('event=focus:row:'):
            raise RuntimeError('SCM staged focus seed failed or activated diff')
        staged_focus = seeded[-1]
        run('key', 'Tab', 'shift+Tab'); time.sleep(1); shot('57-scm-staged-return-focus')
        if scm_events()[-1] != staged_focus:
            raise RuntimeError('SCM staged reverse traversal lost row identity')
        before_staged_open = len(scm_events())
        run('key', 'Return'); time.sleep(2); shot('57a-scm-staged-diff')
        if 'event=diff-tab-opened' not in scm_events()[before_staged_open:]:
            raise RuntimeError('SCM staged Enter did not open actual diff')
        # Long nested names are separate from the keyboard target rows.
        long_dir = project / 'z_scm_layout_fixture' / ('nested_directory_' * 5)
        long_dir.mkdir(parents=True, exist_ok=True)
        long_staged = long_dir / ('staged_filename_' * 6 + '.php')
        long_unstaged = long_dir / ('unstaged_filename_' * 6 + '.php')
        long_staged.write_text('<?php // staged layout fixture\n')
        long_unstaged.write_text('<?php // before layout fixture\n')
        git_fixture('add', '-f', str(long_unstaged.relative_to(project)))
        git_fixture('commit', '--only', '-m', 'Synthetic long-name baseline', str(long_unstaged.relative_to(project)))
        long_unstaged.write_text('<?php // after layout fixture\n')
        git_fixture('add', '-f', str(long_staged.relative_to(project)))
        before_status = git_fixture('status', '--porcelain=v1')
        time.sleep(3)
        # Last visual case. Preserve actual geometry and theme settings.
        original_theme_settings = settings_file.read_text()
        geometry = subprocess.run(['xdotool', 'getwindowgeometry', '--shell', window], env=env, check=True, capture_output=True, text=True).stdout
        dimensions = dict(line.split('=', 1) for line in geometry.splitlines() if '=' in line)
        original_width, original_height = dimensions['WIDTH'], dimensions['HEIGHT']
        def staged_visual_focus():
            seed_start = len(scm_events())
            run('mousemove', str(staged_x), str(staged_y), 'mousedown', '1')
            run('mousemove', '600', '200', 'mouseup', '1'); time.sleep(1)
            if any('open-diff' in e or 'diff-tab' in e for e in scm_events()[seed_start:]):
                raise RuntimeError('Theme focus seed activated staged diff')
            run('key', 'Tab', 'shift+Tab'); time.sleep(1)
            if not scm_events()[-1].startswith('event=focus:row:'):
                raise RuntimeError('SCM staged focus lost across resize/theme reload')
        def light_pixels(name):
            # Blank native title strip, away from text and active editor state.
            image = Image.open(out / (name + '.png')).convert('RGB')
            patch = image.crop((300, 2, 350, 14))
            pixels = list(patch.getdata())
            if sum(sum(px) / 3 for px in pixels) / len(pixels) < 170:
                raise RuntimeError('Expected actual light-theme pixels for ' + name)
        staged_visual_focus(); shot('58-scm-focus-outline-dark')
        run('windowsize', window, '850', '640'); time.sleep(2)
        staged_visual_focus(); shot('58a-scm-focus-dark-narrow')
        theme_text = original_theme_settings
        if 'color-theme = "Lapce Dark"' in theme_text:
            theme_text = theme_text.replace('color-theme = "Lapce Dark"', 'color-theme = "Lapce Light"')
        elif 'color-theme = "Lapce Light"' not in theme_text:
            theme_text = theme_text.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1)
        settings_file.write_text(theme_text)
        time.sleep(3); staged_visual_focus(); shot('58b-scm-focus-light-narrow')
        light_pixels('58b-scm-focus-light-narrow')
        run('windowsize', window, original_width, original_height); time.sleep(2)
        staged_visual_focus(); shot('58c-scm-focus-light-wide')
        light_pixels('58c-scm-focus-light-wide')
        # New staged row shifts Changes below its original position.
        Image.open(out / '58c-scm-focus-light-wide.png').crop((0, 0, 249, 796)).resize((996, 3184)).save(out / '58c-scm-ocr.png')
        tsv = subprocess.run(['tesseract', str(out / '58c-scm-ocr.png'), 'stdout', '--psm', '6', 'tsv'], check=True, capture_output=True, text=True).stdout
        targets = [r for r in csv.DictReader(io.StringIO(tsv), delimiter='\t') if 'a_scm_keyboard' in r['text']]
        if len(targets) != 1:
            raise RuntimeError('Cannot locate shifted SCM fixture row in light pixels')
        target = targets[0]
        row_x = (int(target['left']) + int(target['width']) // 2) // 4
        row_y = (int(target['top']) + int(target['height']) // 2) // 4
        focus_scm_row(); run('key', 'Tab'); time.sleep(1)
        if not scm_events()[-1].startswith('event=focus:checkbox:'):
            raise RuntimeError('Light-theme checkbox focus lost')
        shot('58d-scm-checkbox-light-focus')
        run('mousemove', '600', '200', 'click', '1'); time.sleep(1)
        shot('58e-scm-rest-light')
        run('mousemove', str(row_x), str(row_y)); shot('58f-scm-hover-light')
        settings_file.write_text(original_theme_settings)
        time.sleep(3)
        if long_staged.read_text() != '<?php // staged layout fixture\n' or long_unstaged.read_text() != '<?php // after layout fixture\n':
            raise RuntimeError('SCM long-name layout changed source')
        if scm_file.read_text() != scm_after or staged_file.read_text() != staged_after:
            raise RuntimeError('SCM keyboard workflow changed fixture source')
        if git_fixture('status', '--porcelain=v1') != before_status:
            raise RuntimeError('SCM keyboard workflow changed Git index or worktree')
        (out / 'scm-keyboard-assertions.log').write_text('staged_row_keyboard_diff=true\nsame_row_focus=true\ncheckbox_focus_retained=true\ncheckbox_toggled_restored=true\nreturn_and_space_actual_diff=true\nindex_worktree_unchanged=true\n' + '\n'.join(scm_events()))

        # UI-040 deliberate actions are confined to this synthetic local repo.
        def focus_scm_button(token, capture):
            shot(capture + '-locate')
            image = Image.open(out / (capture + '-locate.png'))
            image.crop((0, 0, 249, 320)).resize((996, 1280)).save(out / (capture + '-ocr.png'))
            targets = []
            for psm in ['11', '3']:
                tsv = subprocess.run(['tesseract', str(out / (capture + '-ocr.png')), 'stdout', '--psm', psm, 'tsv'], check=True, capture_output=True, text=True).stdout
                targets = [r for r in csv.DictReader(io.StringIO(tsv), delimiter='\t') if r['text'] == token and int(r['top']) > 800]
                if len(targets) == 1:
                    break
            if len(targets) != 1:
                raise RuntimeError('Cannot locate unique SCM action: ' + token)
            item = targets[0]
            x = (int(item['left']) + int(item['width']) // 2) // 4
            y = (int(item['top']) + int(item['height']) // 2) // 4
            start = len(scm_events())
            run('mousemove', str(x), str(y), 'mousedown', '1')
            run('mousemove', '600', '200', 'mouseup', '1'); time.sleep(0.5)
            run('key', 'Tab', 'shift+Tab'); time.sleep(0.5)
            kind = 'commit' if token == 'Commit' else 'suggest'
            if not scm_events()[-1].startswith('event=focus:' + kind + ':'):
                raise RuntimeError('SCM button reverse traversal missed: ' + token)
            if any(e.startswith(('event=commit ', 'event=suggest ')) for e in scm_events()[start:]):
                raise RuntimeError('SCM focus seed activated button')
            shot(capture)
        before_commit = git_fixture('rev-parse', 'HEAD')
        focus_scm_button('Commit', '59-commit-focus-dark-wide')
        start = len(scm_events())
        run('key', 'ctrl+space'); time.sleep(0.5)
        if any(e.startswith(('event=commit ', 'event=suggest ')) for e in scm_events()[start:]):
            raise RuntimeError('Modified Space activated SCM action')
        run('key', 'Escape')
        focus_scm_button('Commit', '59-commit-focus-dark-wide')
        commit_identity = scm_events()[-1]
        traversal_start = len(scm_events())
        for steps in range(1, 13):
            run('key', 'Tab'); time.sleep(0.2)
            events = scm_events()[traversal_start:]
            if any(e.startswith(('event=focus:suggest:', 'event=suggest ')) for e in events):
                raise RuntimeError('Hidden AI action reached during Tab traversal')
            if any(e.startswith('event=focus:row:') for e in events):
                break
        else:
            raise RuntimeError('Commit traversal did not reach a visible SCM row')
        forward_events = scm_events()[traversal_start:]
        if len(forward_events) != 2 or not forward_events[0].startswith('event=focus:header:') or not forward_events[1].startswith('event=focus:row:'):
            raise RuntimeError('Expected Commit to header to first row sequence')
        shot('59f-header-forward-row')
        run('key', 'shift+Tab'); time.sleep(0.2)
        if scm_events()[-1] != forward_events[0]:
            raise RuntimeError('First row did not reverse to same header')
        shot('59g-header-reverse')
        run('key', 'shift+Tab'); time.sleep(0.2)
        if scm_events()[-1] != commit_identity or any(e.startswith(('event=focus:suggest:', 'event=suggest ')) for e in scm_events()[traversal_start:]):
            raise RuntimeError('Hidden AI reverse traversal failed')
        start = len(scm_events()); run('key', 'Return', 'space'); time.sleep(1)
        if sum(e.startswith('event=commit ') for e in scm_events()[start:]) != 2:
            raise RuntimeError('Empty Commit Enter/Space did not each activate once')
        if git_fixture('rev-parse', 'HEAD') != before_commit or git_fixture('status', '--porcelain=v1') != before_status:
            raise RuntimeError('Empty Commit changed Git state')
        # Empty-message guard is tested before typing the deliberate message.
        run('mousemove', '70', '100', 'click', '1')
        run('type', '--clearmodifiers', 'Synthetic UI-040 keyboard commit')
        focus_scm_button('Commit', '59a-commit-ready')
        run('key', 'Return')
        for _ in range(30):
            time.sleep(0.2)
            if git_fixture('rev-parse', 'HEAD') != before_commit:
                break
        if git_fixture('log', '-1', '--format=%s').strip() != 'Synthetic UI-040 keyboard commit':
            raise RuntimeError('Deliberate keyboard commit did not land')
        if git_fixture('status', '--porcelain=v1'):
            raise RuntimeError('Deliberate commit left unexpected tracked changes')
        for item, expected in [(scm_file, scm_after), (staged_file, staged_after), (long_staged, '<?php // staged layout fixture\n'), (long_unstaged, '<?php // after layout fixture\n')]:
            if git_fixture('show', 'HEAD:' + item.relative_to(project).as_posix()) != expected or item.read_text() != expected:
                raise RuntimeError('Deliberate commit tree/source mismatch')
        shot('59b-commit-complete')
        # With no checked diff, Suggest must return before a backend request.
        clean_head = git_fixture('rev-parse', 'HEAD')
        clean_settings = settings_file.read_text()
        settings_file.write_text(clean_settings.replace('backend = "local"', 'backend = "ollama"'))
        time.sleep(3)
        focus_scm_button('Suggest', '59c-suggest-focus-dark-wide')
        start = len(scm_events()); run('key', 'Return', 'space'); time.sleep(1)
        if sum(e.startswith('event=suggest ') for e in scm_events()[start:]) != 2:
            raise RuntimeError('Suggest Enter/Space did not each activate once')
        light_settings = settings_file.read_text().replace('color-theme = "Lapce Dark"', 'color-theme = "Lapce Light"')
        if 'color-theme = "Lapce Light"' not in light_settings:
            light_settings = light_settings.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1)
        settings_file.write_text(light_settings); time.sleep(3)
        run('windowsize', window, '850', '640'); time.sleep(2)
        focus_scm_button('Suggest', '59d-suggest-focus-light-narrow')
        light_pixels('59d-suggest-focus-light-narrow')
        focus_scm_button('Commit', '59e-commit-focus-light-narrow')
        light_pixels('59e-commit-focus-light-narrow')
        if git_fixture('rev-parse', 'HEAD') != clean_head or git_fixture('status', '--porcelain=v1'):
            raise RuntimeError('Post-commit traversal/suggestion changed Git state')
        settings_file.write_text(clean_settings)
        run('windowsize', window, original_width, original_height); time.sleep(3)
        (out / 'scm-button-assertions.log').write_text('empty_commit_no_mutation=true\ndeliberate_local_commit_exact_tree=true\nbutton_reverse_traversal=true\nsuggest_empty_diff_two_activations=true\npost_commit_git_unchanged=true\nreal_suggestion_provider_unverified=true\n' + '\n'.join(scm_events()))

        # UI-045: bundled category icons, no external theme installation.
        icon_files = {
            'icons-php.php': '<?php // Synthetic icon fixture.\n',
            'icons-json.json': '{}\n', 'icons-readme.md': '# Synthetic icons\n',
            'icons-shell.sh': '#!/bin/sh\n', '.env': 'SYNTHETIC=true\n',
            'composer.json': '{}\n', 'artisan': '<?php // Synthetic artisan fixture.\n',
            'icons-unknown.zzz': 'Synthetic unknown icon fixture.\n',
        }
        icon_project = project / '000-icons'
        icon_project.mkdir(exist_ok=True)
        for name, body in icon_files.items():
            (icon_project / name).write_text(body)
        # Use existing workbench command through the command palette.
        run('key', 'ctrl+shift+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'Toggle File Explorer Focus'); time.sleep(1)
        shot('60-icons-explorer-command')
        run('key', 'Return'); time.sleep(3)
        shot('60-icons-folder-closed')
        Image.open(out / '60-icons-folder-closed.png').crop((0, 300, 249, 650)).resize((747, 1050)).save(out / 'default-icons-folder-ocr.png')
        icon_tsv = subprocess.run(['tesseract', str(out / 'default-icons-folder-ocr.png'), 'stdout', '--psm', '6', 'tsv'], text=True, capture_output=True, check=True).stdout
        icon_words = list(csv.DictReader(io.StringIO(icon_tsv), delimiter='\t'))
        icon_folder = next((w for w in icon_words if '000-icons' in w.get('text', '').lower()), None)
        if icon_folder is None:
            raise RuntimeError('Dedicated default icon fixture folder not visible')
        icon_folder_y = int((int(icon_folder['top']) + int(icon_folder['height']) / 2) / 3) + 300
        run('mousemove', '28', str(icon_folder_y), 'click', '1'); time.sleep(2)
        shot('60a-default-icons-tree-dark')
        # Presence is automated; actual glyph/tint acceptance is manual pixels.
        Image.open(out / '60a-default-icons-tree-dark.png').crop((65, 380, 245, 575)).resize((720, 780)).save(out / 'default-icons-tree-ocr.png')
        tree_text = subprocess.run(['tesseract', str(out / 'default-icons-tree-ocr.png'), 'stdout', '--psm', '6'], text=True, capture_output=True, check=True).stdout.lower()
        if not all(name in tree_text for name in ['composer', 'icons-']):
            raise RuntimeError('File Explorer not visible or icon fixture tree not loaded')
        icons_settings = settings_file.read_text()
        icons_light = icons_settings.replace('color-theme = "Lapce Dark"', 'color-theme = "Lapce Light"')
        if 'color-theme = "Lapce Light"' not in icons_light:
            icons_light = icons_light.replace('[core]\n', '[core]\ncolor-theme = "Lapce Light"\n', 1)
        settings_file.write_text(icons_light); time.sleep(3)
        shot('60b-default-icons-tree-light')
        settings_file.write_text(icons_settings); time.sleep(3)
        run('key', 'ctrl+p'); time.sleep(1)
        run('type', '--clearmodifiers', 'icons-'); time.sleep(2)
        shot('60c-default-icons-palette-dark')
        run('key', 'Escape'); time.sleep(0.5)
        for name, body in icon_files.items():
            if (icon_project / name).read_text() != body:
                raise RuntimeError('Default icon fixture source changed')
        (out / 'default-icons-manual-gate.txt').write_text('Presence/source checks only. Inspect tree and palette category glyphs and dark/light tint before visual acceptance. Synthetic files preserved for diagnostics.\n')

        if bracket_file.read_text() != bracket_text:
            raise RuntimeError('Bracket highlight navigation changed source bytes')
        if app.poll() is not None:
            raise RuntimeError('Editor exited during capture')
        (out / 'result.txt').write_text('Capture completed; source unchanged; no Send activation. Inspect PNGs before visual acceptance.\n')
    finally:
        if app is not None:
            # Capture the original crashed process, not a second launch with
            # different timing. Workflow routes cores here; do not upload them.
            if app.poll() is not None and app.returncode < 0:
                with (out / 'startup-native-backtrace.log').open('w') as crash_log:
                    crash_log.write(f'pid={app.pid} returncode={app.returncode} core_limit={core_limit}\n')
                    crash_log.flush()
                    core = out / f'core.{app.pid}'
                    if core.is_file() and shutil.which('gdb'):
                        try:
                            subprocess.run(['gdb', '--batch', '-ex', 'set pagination off',
                                '-ex', 'info sharedlibrary', '-ex', 'thread apply all bt',
                                binary, str(core)], stdout=crash_log,
                                stderr=subprocess.STDOUT, timeout=60, check=False)
                        except subprocess.TimeoutExpired:
                            crash_log.write('gdb timed out after60seconds\n')
                    else:
                        crash_log.write(f'core_exists={core.is_file()} gdb_available={bool(shutil.which("gdb"))}\n')
            app.terminate()
            try:
                app.wait(timeout=5)
            except subprocess.TimeoutExpired:
                app.kill()
        xvfb.terminate()
        xvfb.wait(timeout=5)
        # Keep diagnostics from inside the isolated profile as well as
        # the launcher's stdout, especially if graphics startup exits.
        for item in home.rglob('*.log'):
            if item.is_file():
                relative = item.relative_to(home)
                shutil.copyfile(item, out / ('profile-' + '-'.join(relative.parts)))
