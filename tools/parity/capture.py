#!/usr/bin/env python3
"""Launches the Qt reference driver or the GPUI app in the background, drives it
into each scenario's state over the shared control protocol, and screenshots its
windows from outside (ScreenCaptureKit, tools/parity/wincap.swift), so both implementations are captured the
same way, including native chrome.

Non-disruptive by design: apps start with `open -g` (never frontmost), captures
read each window's own content (works while covered), and no synthetic
input is sent. Scenarios that need focus or a real pointer are marked
"foreground": true and are skipped unless --foreground is given.

  .dev/parity-venv/bin/python tools/parity/capture.py qt   [--only NAME] [--foreground]
  .dev/parity-venv/bin/python tools/parity/capture.py gpui [--only NAME]

GPUI main-window and popup captures come from the app itself (`capture PATH`: GPUI's Metal
renderer drawing the window offscreen), because GPUI stops drawing occluded
windows. That image has no native chrome (traffic lights, corner rounding);
compare.py masks those regions in both apps (see CHROME_MASKS there).

Output: build/parity/captures/<app>/<scenario>.png plus <scenario>.json (platform,
scale, window bounds, state) and an index.json.
"""
import argparse
import json
import os
import platform
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BUILD = ROOT / 'build/parity'
FIXTURE = ROOT / 'tools/parity/fixtures/confCons.xml'
SCENARIOS = ROOT / 'tools/parity/scenarios.json'
# One data directory for both apps, so paths shown in the UI are identical. Kept
# outside the home directory so committed captures show no personal path.
DATA = Path(os.environ.get('CMR_PARITY_DATA', '/Users/Shared/cmremote-parity/data'))
APPS = {
    'qt': {'bundle': ROOT / 'build/macos/app/qt_parity_driver.app', 'process': 'qt_parity_driver'},
    'gpui': {'bundle': ROOT / 'build/gpui/CMRemote GPUI.app', 'process': 'cmremote-gpui'},
}


def tool(name):
    """Compiles a helper Swift tool on first use."""
    binary = BUILD / name
    source = ROOT / f'tools/parity/{name}.swift'
    if not binary.exists() or binary.stat().st_mtime < source.stat().st_mtime:
        BUILD.mkdir(parents=True, exist_ok=True)
        subprocess.run(['swiftc', '-O', str(source), '-o', str(binary)], check=True, stderr=subprocess.DEVNULL)
    return str(binary)


def windows(pid):
    listing = json.loads(subprocess.check_output([tool('windows')]))
    return [w for w in listing if w['pid'] == pid and w['w'] > 1 and w['h'] > 1]


class Control:
    def __init__(self, path):
        self.path = path
        self.sock = None

    def connect(self, timeout=20):
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                s.connect(self.path)
                self.sock = s
                self.file = s.makefile('rwb')
                return
            except OSError:
                time.sleep(0.2)
        raise SystemExit('control socket did not appear: ' + self.path)

    def send(self, line):
        self.file.write(line.encode() + b'\n')
        self.file.flush()
        reply = self.file.readline().decode().strip()
        if not reply.startswith('ok'):
            raise RuntimeError(f'{line!r}: {reply}')
        return reply[3:]


def reset_data(theme, fixture=None):
    if DATA.exists():
        shutil.rmtree(DATA)
    DATA.mkdir(parents=True)
    DATA.chmod(0o700)
    target = DATA / 'confCons.xml'
    # Scenarios may name another fixture file (tools/parity/fixtures/NAME.xml).
    shutil.copyfile(FIXTURE.with_name(f'{fixture}.xml') if fixture else FIXTURE, target)
    target.chmod(0o600)
    # openh264=false keeps parity runs offline (no first-launch codec download).
    preferences = {'version': 1, 'categorized': True, 'property_help': True, 'quick_connect': True,
                   'lock_toolbars': False, 'openh264': False, 'theme': theme}
    (DATA / 'preferences.json').write_text(json.dumps(preferences))
    (DATA / 'preferences.json').chmod(0o600)


def launch(app, theme, fixture=None):
    spec = APPS[app]
    if not spec['bundle'].exists():
        raise SystemExit(f'{spec["bundle"]} is missing; build it first (see docs/gpui-migration/02-reference.md)')
    subprocess.run(['pkill', '-f', spec['process']], check=False)
    time.sleep(0.5)
    reset_data(theme, fixture)
    control = f'/tmp/cmremote-parity-{app}.sock'
    if os.path.exists(control):
        os.unlink(control)
    args = ['--data', str(DATA), '--control', control, '--theme', theme]
    if app == 'gpui':
        args = ['--parity'] + args
    # -g keeps the app in the background: no focus change, no stolen keystrokes.
    # QWidget::raise() activates a Qt app on macOS unless QT_MAC_SET_RAISE_PROCESS=0
    # (QCocoaWindow::raise). The VNC password prompt raises itself.
    subprocess.run(['open', '-g', '-n', '--env', 'QT_MAC_SET_RAISE_PROCESS=0', '-a', str(spec['bundle']), '--args', *args], check=True)
    connection = Control(control)
    connection.connect()
    for _ in range(150):
        try:
            connection.send('wait-ready')
            break
        except RuntimeError:
            time.sleep(0.1)
    else:
        raise SystemExit(f'{app} never became ready')
    time.sleep(0.5)  # let the first layout and icon loads settle
    pid = int(subprocess.check_output(['pgrep', '-n', '-f', spec['process']]).split()[0])
    return pid, connection


def capture_windows(pid, path, mode):
    """Captures the main window, or composes it with its popups at their screen positions."""
    from PIL import Image
    shots = []
    found = windows(pid)
    if not found:
        raise RuntimeError('no windows')
    found.sort(key=lambda w: (w['layer'], -w['w'] * w['h']))
    main = found[0]
    if mode == 'main':
        found = [main]
    elif mode == 'dialog':
        # The newest non-main top-level window (the dialog itself), alone.
        others = [w for w in found if w['id'] != main['id']]
        if not others:
            raise RuntimeError('no dialog window')
        found = [max(others, key=lambda w: w['id'])]
        main = found[0]
    tmp = BUILD / 'tmp'
    tmp.mkdir(exist_ok=True)
    for w in found:
        out = tmp / f'{w["id"]}.png'
        # ScreenCaptureKit, one window only: screencapture -l would include child windows.
        subprocess.run([tool('wincap'), str(w['id']), str(out)], check=True, stdout=subprocess.DEVNULL)
        shots.append((w, Image.open(out).convert('RGBA')))
    scale = shots[0][1].width / main['w']
    left = min(w['x'] for w, _ in shots); top = min(w['y'] for w, _ in shots)
    right = max(w['x'] + w['w'] for w, _ in shots); bottom = max(w['y'] + w['h'] for w, _ in shots)
    canvas = Image.new('RGBA', (round((right - left) * scale), round((bottom - top) * scale)), (0, 0, 0, 0))
    for w, image in sorted(shots, key=lambda s: s[0]['layer']):
        canvas.alpha_composite(image, (round((w['x'] - left) * scale), round((w['y'] - top) * scale)))
    canvas.save(path)
    return {'scale': scale, 'windows': [{k: w[k] for k in ('x', 'y', 'w', 'h', 'layer')} for w, _ in shots]}


def capture_offscreen(control, pid, path):
    """GPUI: the app renders its own window to PNG (see module docstring)."""
    from PIL import Image
    control.send(f'capture {path}')
    found = windows(pid)
    found.sort(key=lambda w: (w['layer'], -w['w'] * w['h']))
    main = found[0] if found else {'x': 0, 'y': 0, 'w': 0, 'h': 0, 'layer': 0}
    image = Image.open(path)
    scale = image.width / main['w'] if main['w'] else 2.0
    return {'scale': scale, 'offscreen': True, 'windows': [{k: main[k] for k in ('x', 'y', 'w', 'h', 'layer')}]}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('app', choices=sorted(APPS))
    parser.add_argument('--only', action='append', default=[])
    parser.add_argument('--foreground', action='store_true', help='also run scenarios that need focus (brief disruption)')
    args = parser.parse_args()
    scenarios = json.loads(SCENARIOS.read_text())['scenarios']
    out = BUILD / 'captures' / args.app
    out.mkdir(parents=True, exist_ok=True)
    index = json.loads((out / 'index.json').read_text()) if (out / 'index.json').exists() else {}
    session = None
    for scenario in scenarios:
        name = scenario['name']
        if args.only and name not in args.only:
            continue
        if scenario.get('foreground') and not args.foreground:
            print(f'skip {name} (needs --foreground)')
            continue
        if scenario.get('apps') and args.app not in scenario['apps']:
            continue
        theme = scenario.get('theme', 'light')
        # Every scenario starts from a fresh launch so no state leaks between them.
        if True:
            if session:
                try: session['control'].send('quit')
                except Exception: pass
            if scenario.get('recreate'):
                # A fresh protocol fixture (fixtures.py), so earlier logins can't affect the server.
                import fixtures
                fixtures.fresh(scenario['recreate'])
            pid, control = launch(args.app, theme, scenario.get('fixture'))
            session = {'pid': pid, 'control': control, 'theme': theme}
        control = session['control']
        size = scenario.get('size', [1129, 603])
        try:
            control.send('close-popups')
            control.send(f'size {size[0]} {size[1]}')
            for step in scenario.get('steps', []):
                # "sleep SECONDS" waits in the harness, e.g. for a server's handshake.
                if step.startswith('sleep '):
                    time.sleep(float(step.split()[1]))
                else:
                    # "{root}" is the checkout, for files the apps read (absolute paths).
                    control.send(step.replace('{root}', str(ROOT)))
            time.sleep(scenario.get('settle', 0.6))
            mode = scenario.get('capture', 'popups' if scenario.get('popups') else 'main')
            if mode == 'grab':
                # The window's own pixels from the app (QWidget::grab / GPUI's offscreen
                # render): ScreenCaptureKit returns macOS sheets scaled and composited
                # with their parent, so dialogs are compared this way.
                path = out / f'{name}.png'
                # "widget": a named widget in any window (e.g. an off-screen fullscreen window).
                target = scenario.get('widget') or scenario['grab']
                control.send(f'grab-widget {target} {path}' if scenario.get('widget') else f'grab {target} {path}')
                from PIL import Image
                image = Image.open(path)
                meta = {'scale': 2.0, 'grab': target, 'windows': [{'x': 0, 'y': 0, 'w': image.width / 2, 'h': image.height / 2, 'layer': 0}]}
            # GPUI draws popups (menus) inside its window, so its window alone is the composite.
            elif args.app == 'gpui' and mode in ('main', 'popups'):
                meta = capture_offscreen(control, session['pid'], out / f'{name}.png')
            else:
                meta = capture_windows(session['pid'], out / f'{name}.png', mode)
            meta['masks'] = scenario.get('masks', [])
            # Inactive chrome is the baseline; flag captures where something activated the app.
            front = subprocess.run(['osascript', '-e', 'tell application "System Events" to get unix id of first process whose frontmost is true'],
                                   capture_output=True, text=True).stdout.strip()
            meta['active'] = front == str(session['pid'])
        except Exception as error:  # keep going; record the failure
            print(f'FAIL {name}: {error}')
            index[name] = {'error': str(error)}
            session = None
            continue
        meta.update({'scenario': name, 'theme': theme, 'size': size, 'steps': scenario.get('steps', []),
                     'platform': f'macOS {platform.mac_ver()[0]} {platform.machine()}', 'app': args.app,
                     'description': scenario.get('description', ''), 'time': time.strftime('%Y-%m-%dT%H:%M:%S')})
        (out / f'{name}.json').write_text(json.dumps(meta, indent=1))
        index[name] = meta
        print(f'ok   {name}  {meta["scale"]:.0f}x  {len(meta["windows"])} window(s)')
    if session:
        try: session['control'].send('quit')
        except Exception: pass
    (out / 'index.json').write_text(json.dumps(index, indent=1, sort_keys=True))


if __name__ == '__main__':
    main()
