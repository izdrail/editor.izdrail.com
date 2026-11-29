#!/usr/bin/env python3
"""Bounded native startup/input probe. Never hide a failed launch with retries."""
import ctypes
import os
from pathlib import Path
import resource
import shutil
import subprocess
import sys
import tempfile
import time

binary = str(Path(sys.argv[1]).resolve())
out = Path(sys.argv[2]).resolve()
out.mkdir(parents=True, exist_ok=True)
env_base = os.environ | {'DISPLAY': ':98', 'RUST_BACKTRACE': 'full'}
soft, hard = resource.getrlimit(resource.RLIMIT_CORE)
resource.setrlimit(resource.RLIMIT_CORE, (min(512 * 1024**2, hard) if hard != resource.RLIM_INFINITY else 512 * 1024**2, hard))


def allow_diagnostic_attach():
    # Linux PR_SET_PTRACER_ANY permits this child's sibling gdb to sample it.
    ctypes.CDLL(None).prctl(0x59616d61, ctypes.c_ulong(-1).value, 0, 0, 0)


def sample(app, label):
    with (out / (label + '-backtrace.log')).open('w') as log:
        core = out / ('core.' + str(app.pid))
        log.write(f'pid={app.pid} status={app.poll()} core={core.is_file()}\n')
        log.flush()
        if not shutil.which('gdb'):
            log.write('gdb unavailable\n')
            return
        args = ['gdb', '--batch', '-ex', 'set pagination off', '-ex', 'info sharedlibrary', '-ex', 'thread apply all bt']
        args += [binary, str(core)] if core.is_file() else ['-p', str(app.pid)]
        try:
            subprocess.run(args, stdout=log, stderr=subprocess.STDOUT, timeout=45, check=False)
        except subprocess.TimeoutExpired:
            log.write('sampling timeout45seconds\n')


with (out / 'startup-soak-xvfb.log').open('w') as xlog, (out / 'startup-soak.log').open('w', buffering=1) as results:
    xvfb = subprocess.Popen(['Xvfb', ':98', '-screen', '0', '1500x1000x24'], stdout=xlog, stderr=subprocess.STDOUT)
    try:
        time.sleep(2)
        for cycle in range(12):
            with tempfile.TemporaryDirectory(prefix='gravity-startup-probe-') as root:
                home = Path(root) / 'home'
                project = Path(root) / 'project'
                project.mkdir()
                config = home / '.config/lapce-nightly'
                config.mkdir(parents=True)
                (config / 'settings.toml').write_text('[core]\nmodal = false\n[ai-chat]\nenabled = false\n[ai-autocomplete]\nenabled = false\nauto-trigger = false\n')
                expected = '<?php\nnamespace Probe;\nclass StartupProbe {}\n'
                (project / 'startup-probe.php').write_text(expected)
                env = env_base | {'HOME': str(home), 'XDG_CONFIG_HOME': str(home / '.config'), 'XDG_DATA_HOME': str(home / '.local/share')}
                if cycle == 0:
                    env |= {'LAPCE_DEBUG_UI_TRACE': '1', 'LAPCE_QA_UI_WATCHDOG_BLOCK': '1'}
                label = 'startup-soak-' + str(cycle)
                with (out / (label + '.log')).open('w') as log:
                    app = subprocess.Popen([binary, str(project), '--wait', '--new'], env=env, stdout=log, stderr=subprocess.STDOUT, preexec_fn=allow_diagnostic_attach)
                    try:
                        start = time.monotonic()
                        window = None
                        while time.monotonic() - start < 30:
                            if app.poll() is not None:
                                sample(app, label)
                                raise RuntimeError(f'{label}: native exit {app.returncode}')
                            found = subprocess.run(['xdotool', 'search', '--onlyvisible', '--pid', str(app.pid)], env=env, capture_output=True, text=True, timeout=3)
                            if found.returncode == 0 and found.stdout.strip():
                                window = found.stdout.splitlines()[0]
                                break
                            time.sleep(0.2)
                        if window is None:
                            sample(app, label)
                            raise RuntimeError(label + ': no visible window30seconds')
                        def key(*args):
                            subprocess.run(['xdotool', *args], env=env, check=True, timeout=5)
                        time.sleep(2)
                        key('windowfocus', '--sync', window)
                        key('key', 'ctrl+p')
                        time.sleep(0.5)
                        key('type', '--clearmodifiers', 'startup-probe.php')
                        key('key', 'Return')
                        deadline = time.monotonic() + 8
                        matched = False
                        while time.monotonic() < deadline:
                            subprocess.run(['xclip', '-selection', 'clipboard'], input='SENTINEL', env=env, text=True, check=True, timeout=3)
                            key('key', 'Escape', 'ctrl+a', 'ctrl+c')
                            time.sleep(0.2)
                            copied = subprocess.run(['xclip', '-selection', 'clipboard', '-o'], env=env, capture_output=True, text=True, timeout=3).stdout
                            if copied == expected:
                                matched = True
                                break
                        if not matched:
                            sample(app, label)
                            raise RuntimeError(label + ': UI clipboard response missing within8seconds')
                        if cycle == 0:
                            deadline = time.monotonic() + 10
                            while time.monotonic() < deadline:
                                stall = list(home.rglob('ui-stall-*-latest.log'))
                                recovery = list(home.rglob('ui-stall-*-recovered.log'))
                                if stall and recovery:
                                    break
                                time.sleep(0.2)
                            if not stall or not recovery:
                                raise RuntimeError('Injected 3s UI block did not produce both watchdog reports')
                            stall_text, recovery_text = stall[0].read_text(), recovery[0].read_text()
                            if 'UI heartbeat delayed' not in stall_text or 'Recovery callback only' not in recovery_text:
                                raise RuntimeError('Watchdog files lacked required content')
                            (out / 'watchdog-injected-stall.log').write_text(stall_text)
                            (out / 'watchdog-injected-recovery.log').write_text(recovery_text)
                        results.write(f'{label} PASS pid={app.pid} startup_and_input_ms={(time.monotonic()-start)*1000:.1f}\n')
                    except subprocess.TimeoutExpired:
                        sample(app, label)
                        raise
                    finally:
                        if app.poll() is None:
                            app.terminate()
                            try:
                                app.wait(timeout=5)
                            except subprocess.TimeoutExpired:
                                sample(app, label + '-shutdown')
                                app.kill()
                                app.wait(timeout=5)
        results.write('12/12 native launches and exact UI readbacks PASS; not proof all freezes fixed\n')
    finally:
        xvfb.terminate()
        xvfb.wait(timeout=5)
