#!/usr/bin/env python3
"""Synthetic /goal flow against the scripted Act fixture. PNG inspection stays mandatory.

Round 1 proposes a wrong edit, so verify fails; round 2 gets the quoted failure
and proposes the right one. The owner clicks (Apply, save, Run verify) stand in
for the human, exactly as the product requires.
"""
import os
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

from PIL import Image, ImageChops  # fails at import, by name, if Pillow is missing (qa_gui OCR needs it too)

sys.path.insert(0, str(Path(__file__).parent))
from qa_gui import Gui

# GOAL_CONTROL=1: no deliberate early verify clicks. Only Apply, save, then Run
# verify once the save is done, in both rounds. If this passes while the normal
# run fails, the early refusals leave a sticky red card that does not block.
CONTROL = os.environ.get('GOAL_CONTROL') == '1'
BROKEN = 'state: broken\n'
CHECK = "grep -q 'state: fixed' example.txt\n"
gui = Gui(sys.argv[1], sys.argv[2], ':97', 18763,
          {'example.txt': BROKEN, 'check.sh': CHECK},
          fixture_args=['--act', '--delay', '1'])
target = gui.project / 'example.txt'
log = []
applies = 0

def note(message):
    log.append(message)
    print(message, flush=True)

try:
    gui.start()
    gui.open_file('example.txt')
    gui.shot('file-open')
    gui.palette('toggle ai chat')
    initial = gui.shot('panel')
    # The reads approval row exists only in Ask, Plan and Act. The panel
    # starts in Chat, so open the mode menu (the "Chat" button next to the
    # model picker, near the bottom) and pick Act first.
    # The Chat pill is at image (1047,703) of a 1313x875 capture of the 1443x900
    # window, i.e. 247px from the right edge and 96px from the bottom. Clicking
    # by geometry avoids OCR on the small pill; the menu is then read by OCR.
    gui.click_window(247, 96)
    time.sleep(1)
    menu = gui.shot('mode-menu')
    from_geo = gui.geometry()
    menu_box = (int(from_geo['X']) + int(from_geo['WIDTH']) - 480, int(from_geo['Y']) + int(from_geo['HEIGHT']) - 520, int(from_geo['X']) + int(from_geo['WIDTH']), int(from_geo['Y']) + int(from_geo['HEIGHT']) - 60)
    acts = [w for w in gui.words(menu, menu_box) if w['text'].lower().strip('.,:;') == 'act']
    if not acts:
        raise RuntimeError('Act entry not found in the mode menu, see 05-mode-menu.png')
    a = acts[0]
    gui.run('mousemove', str(int(a['left']) + int(a['width']) // 2), str(int(a['top']) + int(a['height']) // 2), 'click', '1')
    time.sleep(1)
    initial = gui.shot('act-mode')
    # The 'Approve' link sits at image (1029,598) of the 1313x875 capture, 267px
    # from the window's right edge and 217px from its bottom. A single
    # geometry click did not register in run 46476906867 (the row still read
    # "not approved"), so hover first, click, and retry with a screenshot each
    # time; the attempts are logged so the next artifact shows which one worked.
    # Run 46487406163: the click works but the first one can be dropped, the
    # whole-panel OCR cannot read the small row, and a second click on the same
    # spot hits "Revoke" and undoes the approval. So OCR only the row (it holds
    # "Revoke" once approved), and never click again after "Revoke" shows.
    def row_text():
        g = gui.geometry()
        box = (int(g['X']) + int(g['WIDTH']) - 300, int(g['Y']) + int(g['HEIGHT']) - 260, int(g['X']) + int(g['WIDTH']), int(g['Y']) + int(g['HEIGHT']) - 180)
        path = gui.shot('reads-approved')
        return path, ' '.join(w['text'] for w in gui.words(path, box)).lower()

    approved = False
    for attempt in range(1, 5):
        g = gui.geometry()
        px = int(g['X']) + int(g['WIDTH']) - 267
        py = int(g['Y']) + int(g['HEIGHT']) - 217
        gui.run('mousemove', str(px - 15), str(py - 6))
        time.sleep(0.4)
        gui.run('mousemove', str(px), str(py))
        time.sleep(0.4)
        gui.run('click', '1')
        time.sleep(1.5)
        path, seen = row_text()
        approved = 'revoke' in seen or 'approved for this window' in seen
        note(f'approve attempt {attempt} at ({px},{py}): approved={approved} row={seen!r}')
        if approved:
            break
    if not approved:
        raise RuntimeError('Project reads were not approved after 4 clicks, see reads-approved PNGs')
    # Composer placeholder: 197px from the right edge, 170px from the bottom.
    gui.click_window(197, 170)
    gui.type('/goal set the state to fixed --verify "sh check.sh"')
    gui.key('Return')

    def region_changed(a, b, box):
        # Fraction of pixels in box (left, top, right, bottom) whose brightness differs by >40.
        diff = ImageChops.difference(Image.open(a).convert('L').crop(box), Image.open(b).convert('L').crop(box))
        pixels = list(diff.getdata())
        return sum(1 for v in pixels if v > 40) / max(1, len(pixels))

    def panel_box():
        g = gui.geometry()
        return (int(g['X']) + int(g['WIDTH']) - 380, 50, int(g['X']) + int(g['WIDTH']), int(g['Y']) + int(g['HEIGHT']))

    def panel_changed(a, b):
        # Right panel strip: x from window right edge - 380, y from 50 (not the window origin).
        return region_changed(a, b, panel_box())

    def button_box(pos):
        # 240x44 crop centred on the Apply button position found in scroll-before.png.
        return (max(0, pos[0] - 120), max(0, pos[1] - 22), pos[0] + 120, pos[1] + 22)

    def refusal_seen(path):
        needle = 'reject the pending proposal before running verify'
        # The full refusal sentence ("Apply or Reject the pending proposal before
        # running verify."), not "pending proposal" alone, which the proposal
        # card's own wording could match. OCR can garble the tail, so the match
        # is lowercase and starts at "reject" in case OCR garbles "Apply or".
        return needle in card_text(path).lower() or needle in gui.text(path).lower()

    def card_text(path):
        # The red "Apply or Reject the pending proposal before running verify."
        # error card sits just above the approval row. Whole-panel OCR drops it
        # (run 0b8c3ca, 22-applied-unsaved.png); a tight crop reads it.
        g = gui.geometry()
        box = (int(g['X']) + int(g['WIDTH']) - 300, int(g['Y']) + int(g['HEIGHT']) - 340, int(g['X']) + int(g['WIDTH']), int(g['Y']) + int(g['HEIGHT']) - 180)
        return gui.text(path, box)

    saved_round1 = False
    last_applied_disk = None
    ready_to_verify = False
    ready_since = 0.0
    saw_unsaved_refusal = False
    saw_pending_refusal = False
    deadline = time.monotonic() + 420
    done = False
    while time.monotonic() < deadline and not done:
        time.sleep(3)
        path = gui.shot('poll')
        text = gui.text(path)
        if 'goal done' in text or 'exited 0' in text:
            done = True
            break
        # Round 2 (run 46521373159): OCR dropped the green "Apply all hunks"
        # button but still read "Apply accepted hunks" under the card, which
        # applies the same accepted hunk. Detect either, click either.
        disk = target.read_text()
        # One Apply click per disk state: if the card label outlives the apply
        # (or the save never lands), the same disk content must not be applied
        # again. A finished file never counts as pending.
        if ('apply all hunks' in text or 'apply accepted hunks' in text) and disk != 'state: fixed\n' and disk != last_applied_disk:
            # Proposal pending. Nothing may be on disk before Apply.
            if disk not in (BROKEN, 'state: half-fixed\n'):
                raise RuntimeError('Disk changed before Apply: ' + repr(disk))
            if not CONTROL and not saw_pending_refusal and 'verify:' in text:
                gui.click_phrase(path, 'run verify')
                # The red refusal card is sticky once rendered (46544248465
                # frames 22-68), but under CI load it renders well after the
                # click: a single shot 1s later missed it in 46554808313
                # (frames 09/10) and failed an otherwise-green run. Poll.
                refusal_deadline = time.monotonic() + 10
                refusal_polls = 0
                while time.monotonic() < refusal_deadline:
                    refusal_polls += 1
                    refusal = gui.shot('verify-while-pending-%d' % refusal_polls)
                    if refusal_seen(refusal):
                        saw_pending_refusal = True
                        note('PENDING_REFUSAL seen (frame verify-while-pending-%d.png)' % refusal_polls)
                        break
                    time.sleep(1.5)
                if not saw_pending_refusal:
                    note('PENDING_REFUSAL not seen in 10s, last frame '
                         'verify-while-pending-%d.png' % refusal_polls)
                    # The chat error card is the last child of the transcript scroll
                    # (chat_view.rs, after the review panel), so a tall proposal
                    # card pushes it below the visible strip. Scroll the panel down,
                    # look again, then scroll back so the Apply click below still
                    # lands where the poll frame saw it.
                    g = gui.geometry()
                    wx, wy = int(g['X']) + int(g['WIDTH']) - 190, int(g['Y']) + 300
                    before_scroll = gui.shot('scroll-before')
                    # Required ABSENT before scrolling.
                    if refusal_seen(before_scroll):
                        note('PENDING_REFUSAL already visible in scroll-before.png (late render); no scroll needed')
                        saw_pending_refusal = True
                    else:
                        apply_before = (gui.find_phrase(before_scroll, 'apply all hunks')
                                        or gui.find_phrase(before_scroll, 'apply accepted hunks'))
                        early_verify_clicks = 1  # the single Run verify click made just before the poll
                        stamp = datetime.now(timezone.utc).isoformat(timespec='seconds')
                        note(f'OBSERVE {stamp} pre-Apply pending refusal, round {applies + 1}: '
                             f'0 Apply clicks since this proposal appeared (applies_total={applies}), '
                             f'early Run verify clicks this round={early_verify_clicks}, refusal sentence absent before scroll; '
                             f'Apply button at {apply_before}; scrolling panel down')
                        note(f'INPUT mousemove ({wx},{wy}); wheel-down x10 (xdotool button 5)')
                        gui.run('mousemove', str(wx), str(wy))
                        gui.run('click', '--repeat', '10', '5')
                        time.sleep(1)
                        scrolled = gui.shot('verify-while-pending-scrolled')
                        moved = panel_changed(before_scroll, scrolled)
                        note(f'SCROLL check: {moved:.4f} of panel pixels changed after wheel-down '
                             f'(scroll-before.png vs verify-while-pending-scrolled.png)')
                        if moved < 0.01:
                            raise RuntimeError(
                                'SCROLL HAD NO EFFECT: panel unchanged after wheel-down at '
                                f'({wx},{wy}); pointer probably not over the scroll region. '
                                'This says nothing about the refusal card. Frames: '
                                'scroll-before.png, verify-while-pending-scrolled.png')
                        # Required PRESENT after scrolling.
                        if refusal_seen(scrolled):
                            saw_pending_refusal = True
                            note('PENDING_REFUSAL seen only AFTER scrolling the panel down (frame verify-while-pending-scrolled.png): the refusal renders below the fold')
                        scrolled_ok = saw_pending_refusal
                        # Scroll back and prove the panel is where the Apply click expects it.
                        for attempt in (1, 2):
                            note(f'INPUT wheel-up x14 (xdotool button 4) at ({wx},{wy}), restore attempt {attempt}')
                            gui.run('mousemove', str(wx), str(wy))
                            gui.run('click', '--repeat', '14', '4')
                            time.sleep(1)
                            restored = gui.shot('scroll-restored')
                            changed = panel_changed(before_scroll, restored)
                            apply_after = (gui.find_phrase(restored, 'apply all hunks')
                                           or gui.find_phrase(restored, 'apply accepted hunks'))
                            btn_changed = (region_changed(before_scroll, restored, button_box(apply_before))
                                           if apply_before else 1.0)
                            same_spot = (apply_before is not None and apply_after is not None
                                         and abs(apply_before[0] - apply_after[0]) <= 4
                                         and abs(apply_before[1] - apply_after[1]) <= 4)
                            note(f'RESTORE check attempt {attempt}: {changed:.4f} of panel crop {panel_box()} (x from right edge-380, y from 50) differ from scroll-before.png; '
                                 f'Apply button before={apply_before} after={apply_after} same_spot={same_spot}; button crop {button_box(apply_before) if apply_before else None} differs {btn_changed:.4f} '
                                 '(frames scroll-before.png vs scroll-restored.png, same panel crop)')
                            if changed < 0.01 and same_spot and btn_changed < 0.02:
                                break
                        else:
                            raise RuntimeError('Panel not restored after scrolling back; refusing to click Apply at stale coordinates')
                        if not scrolled_ok:
                            raise RuntimeError(
                                'PENDING REFUSAL NOT SEEN even after scrolling the panel down (the scroll did '
                                'move the panel): the early Run verify click produced no visible refusal. '
                                'Frame: verify-while-pending-scrolled.png. Product silent drop or script; '
                                'do not count this run green.')
                path = gui.shot('after-refusal')
            applies += 1
            gui.shot(f'round-{applies}-before-apply')
            try:
                gui.click_phrase(path, 'apply all hunks')
            except RuntimeError:
                gui.click_phrase(path, 'apply accepted hunks')
            last_applied_disk = disk
            note(f'APPLY clicked round {applies}, disk={disk!r}')
            time.sleep(2)
            gui.shot('applied-unsaved')
            if not CONTROL and not saw_unsaved_refusal:
                text = gui.text(gui.shot('applied-card'))
                if 'verify:' in text:
                    gui.click_phrase(gui.shot('click-verify-unsaved'), 'run verify')
                    # Same render-latency class as the pending card: poll
                    # instead of trusting one shot 1s after the click.
                    unsaved_deadline = time.monotonic() + 10
                    unsaved_polls = 0
                    while time.monotonic() < unsaved_deadline:
                        unsaved_polls += 1
                        if 'save these files first' in gui.text(gui.shot('verify-while-unsaved-%d' % unsaved_polls)):
                            saw_unsaved_refusal = True
                            note('UNSAVED_REFUSAL seen (frame verify-while-unsaved-%d.png)' % unsaved_polls)
                            break
                        time.sleep(1.5)
                    if not saw_unsaved_refusal:
                        note('UNSAVED_REFUSAL not seen in 10s, last frame '
                             'verify-while-unsaved-%d.png' % unsaved_polls)
            after = target.read_text()
            note(f'DISK after Apply round {applies}: {after!r} (before: {disk!r})')
            if after != disk:
                raise RuntimeError(f'Apply wrote the file before the owner saved it: before={disk!r} after={after!r}')
            # Focus the editor area and save.
            g = gui.geometry()
            gui.run('mousemove', str(int(g['X']) + 400), str(int(g['Y']) + 300), 'click', '1')
            gui.key('ctrl+s')
            time.sleep(2)
            gui.shot('saved')
            ready_to_verify = True
            ready_since = time.monotonic()
            note(f'SAVED round {applies}, disk={target.read_text()!r}')
            continue
        # Post-save Run verify click, three ways, in order. Whole-panel OCR can
        # miss the pill, so after 10s waiting fall back to a crop of the goal
        # card region, then to a position from the window geometry (the card
        # scrolls, so this one is a last resort). The method used is logged.
        method = None
        if 'verify:' in text and (ready_to_verify or not CONTROL):
            try:
                gui.click_phrase(path, 'run verify')
                method = 'panel-ocr'
            except RuntimeError:
                method = None
        if method is None and ready_to_verify and time.monotonic() - ready_since > 10:
            g = gui.geometry()
            right = int(g['X']) + int(g['WIDTH'])
            bottom = int(g['Y']) + int(g['HEIGHT'])
            try:
                gui.click_phrase(path, 'run verify', region=(right - 300, bottom - 560, right, bottom - 300))
                method = 'card-crop'
            except RuntimeError:
                gui.click_window(190, 344)
                method = 'geometry'
        if method:
            ready_to_verify = False
            note(f'Run verify clicked via {method}, round {applies}, disk=' + repr(target.read_text()))
            time.sleep(4)
            reply = gui.shot(f'verify-reply-round{applies}')
            g = gui.geometry()
            right = int(g['X']) + int(g['WIDTH'])
            bottom = int(g['Y']) + int(g['HEIGHT'])
            note(f'VERIFY REPLY round {applies}: ' + gui.text(reply, (right - 380, bottom - 700, right, bottom - 180))[:400])
    final = gui.shot('final')
    if not done and 'goal done' not in gui.text(final):
        raise RuntimeError('Goal did not finish within the deadline')
    if target.read_text() != 'state: fixed\n':
        raise RuntimeError('Final file content wrong: ' + repr(target.read_text()))
    if not CONTROL and not (saw_pending_refusal and saw_unsaved_refusal):
        missing = []
        if not saw_pending_refusal:
            missing.append('pending (see goal-log for the last '
                           'verify-while-pending-N.png poll frame)')
        if not saw_unsaved_refusal:
            missing.append('unsaved (see goal-log for the last '
                           'verify-while-unsaved-N.png poll frame)')
        raise RuntimeError('Refusals not observed in 10s polls: '
                           + ', '.join(missing))
    (gui.out / 'result.txt').write_text(('CONTROL (no early verify clicks): ' if CONTROL else '') + 'Scripted two-round /goal: pending and unsaved verify refusals, owner Apply and save, failed verify then passing verify, final file state checked on disk. Apply clicks: ' + str(applies) + '. Pixels need inspection.\n')
finally:
    log.append(f'SUMMARY apply_clicks={applies} (expected 2; more means a stale card re-triggered)')
    (gui.out / 'goal-log.txt').write_text('\n'.join(log) + '\n')
    gui.stop()
