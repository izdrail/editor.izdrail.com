#!/usr/bin/env python3
"""GUI check: hover on `member` in `$this->prop->member` (project index, no LSP).

Real binary under Xvfb. Fixture (all one project, Laravel composer.json):
  - Plain::ping()                         property `private Plain $plain`
  - Pay (interface) bound to Stripe in a provider, Stripe::charge(),
                                          property `private Pay $pay`
  - `$this->none->x()`                    property with no known type
Checks (OCR of the popup, then read the PNGs, a pass is not acceptance):
  1 hover `ping` shows Plain::ping and NO "via binding"
  2 hover `charge` shows Stripe::charge AND "via binding: ... -> ...Stripe"
  3 hover `x` on an unresolved property shows no member popup
  4 popup text is on screen next to the pointer (position recorded, see PNGs)
result.txt gets one PASS/FAIL line per check plus the pointer and popup boxes.
"""
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).parent))
from qa_gui import Gui

FILES = {
    'composer.json': '{"name": "qa/hover", "require": {"laravel/framework": "^11.0"}}\n',
    'Plain.php': '<?php\nnamespace App;\nclass Plain { public function ping(): string { return "p"; } }\n',
    'Pay.php': '<?php\nnamespace App\\Contracts;\ninterface Pay { public function charge(): bool; }\n',
    'Stripe.php': '<?php\nnamespace App;\nuse App\\Contracts\\Pay;\nclass Stripe implements Pay { public function charge(): bool { return true; } }\n',
    'AppServiceProvider.php': '''<?php
namespace App\\Providers;
use App\\Contracts\\Pay;
use App\\Stripe;
use Illuminate\\Support\\ServiceProvider;
class AppServiceProvider extends ServiceProvider
{
    public function register(): void
    {
        $this->app->bind(Pay::class, Stripe::class);
    }
}
''',
    'Service.php': '''<?php
namespace App;
use App\\Contracts\\Pay;
class Service
{
    private Plain $plain;
    public function __construct(private Pay $pay) {}
    public function a() { return $this->plain->ping(); }
    public function b() { return $this->pay->charge(); }
    public function c() { return $this->none->xray(); }
}
''',
}
gui = Gui(sys.argv[1], sys.argv[2], ':99', 18768, FILES, fixture_args=None)
results = []
ALL = (0, 0, 1500, 1000)


def check(name, ok, detail=''):
    results.append(f"{'PASS' if ok else 'FAIL'} {name}{(': ' + detail) if detail else ''}")
    print(results[-1], flush=True)


def hover(needle, member):
    """Move the pointer onto `member` inside the OCR word that contains needle."""
    path = gui.shot('before-' + member)
    for w in gui.words(path, ALL):
        text = w['text']
        if needle in text:
            frac = (text.index(needle) + len(needle) - len(member) / 2) / max(len(text), 1)
            x = int(w['left']) + int(int(w['width']) * frac)
            y = int(w['top']) + int(w['height']) // 2
            gui.run('mousemove', str(x - 40), str(y + 30))
            time.sleep(.3)
            gui.run('mousemove', str(x), str(y))
            time.sleep(3.5)
            return gui.shot('hover-' + member), (x, y)
    return None, None


try:
    gui.start()
    gui.open_file('Service.php')
    time.sleep(10)  # index must see Service, Pay and the binding
    for needle, member, expect, forbid in [
        ('->ping', 'ping', ['plain', 'ping'], ['via binding']),
        ('->charge', 'charge', ['stripe', 'charge', 'via binding'], []),
        ('->xray', 'xray', [], ['public method', 'via binding']),
    ]:
        shot, at = hover(needle, member)
        if shot is None:
            check(f'{member} target found by OCR', False, 'see before-*.png')
            continue
        popup = gui.text(shot, ALL)
        results.append(f'INFO {member} pointer {at}')
        for want in expect:
            check(f'{member} shows {want}', want in popup, popup[:300])
        for bad in forbid:
            check(f'{member} does not show {bad}', bad not in popup, popup[:300])
    # Position: the popup words must sit within 400 px of the pointer.
    shot, at = hover('->charge', 'charge')
    if shot is not None:
        near = [w for w in gui.words(shot, ALL) if w['text'].lower().startswith('stripe') or w['text'].lower() == 'via']
        ok = any(abs(int(w['left']) - at[0]) < 400 and abs(int(w['top']) - at[1]) < 300 for w in near)
        check('4 popup is near the pointer', ok, f'pointer {at} words {[(w["text"], w["left"], w["top"]) for w in near][:4]}')
finally:
    gui.stop()
    out = gui.out / 'result.txt'
    out.write_text('\n'.join(results) + '\n')
    print(out.read_text())
if any(r.startswith('FAIL') for r in results) or not results:
    sys.exit(1)
