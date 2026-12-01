#!/usr/bin/env python3
"""Synthetic /goal flow against the scripted Act fixture. PNG inspection stays mandatory.

Round 1 proposes a wrong edit, so verify fails; round 2 gets the quoted failure
and proposes the right one. The owner clicks (Apply, save, Run verify) stand in
for the human, exactly as the product requires.
"""
import os
import sys
import time
from pathlib import Path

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
                    if 'pending proposal' in card_text(refusal) or 'reject the pending' in gui.text(refusal):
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
                    gui.run('mousemove', str(int(g['X']) + int(g['WIDTH']) - 190), str(int(g['Y']) + 300))
                    gui.run('click', '--repeat', '10', '5')
                    time.sleep(1)
                    scrolled = gui.shot('verify-while-pending-scrolled')
                    if 'pending proposal' in card_text(scrolled) or 'pending proposal' in gui.text(scrolled):
                        saw_pending_refusal = True
                        note('PENDING_REFUSAL seen only AFTER scrolling the panel down (frame verify-while-pending-scrolled.png): the refusal renders below the fold')
                    else:
                        note('PENDING_REFUSAL not seen even after scrolling down (frame verify-while-pending-scrolled.png): early click appears to have no effect')
                    gui.run('click', '--repeat', '14', '4')
                    time.sleep(1)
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
