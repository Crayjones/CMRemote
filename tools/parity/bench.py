#!/usr/bin/env python3
"""Release-build performance comparison of the Qt app and the GPUI port (Phase 7).

  .dev/parity-venv/bin/python tools/parity/bench.py [--runs N] [--only startup|idle|sessions ...] [--visible]

Builds (made first, see docs/gpui-migration/07-performance.md):
  build/macos/app-release/RemoteManager.app       Qt, production, -O3
  build/macos/app-release/qt_parity_driver.app    Qt production MainWindow + the control socket
  build/bench/gpui/cmremote-gpui-production       GPUI, cargo --release
  build/bench/gpui/cmremote-gpui-parity           GPUI, cargo --release --features parity

Every app starts in the background with its window on screen but never activated
(NSWorkspace activates=false, as `open -g`), on its own data under
/Users/Shared/cmremote-parity/bench. The sessions use the loopback fixtures from
tools/parity/fixtures.py. Qt and GPUI runs alternate so drift affects both alike.

Output: build/bench/report.json.
"""
import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import capture  # noqa: E402
import fixtures  # noqa: E402
import functional  # noqa: E402

ROOT = capture.ROOT
OUT = ROOT / 'build/bench'
BENCH = Path('/Users/Shared/cmremote-parity/bench')
SECRET = functional.SECRET
QT_RELEASE = ROOT / 'build/macos/app-release'
APPS = {
    'qt': {'production': QT_RELEASE / 'RemoteManager.app', 'driver': QT_RELEASE / 'qt_parity_driver.app'},
    'gpui': {'production': OUT / 'CMRemote GPUI.app', 'driver': OUT / 'CMRemote GPUI Parity.app'},
}
PREFERENCES = {'version': 1, 'categorized': True, 'property_help': True, 'quick_connect': True, 'lock_toolbars': False,
               'openh264': False, 'auto_update': False, 'theme': 'light'}
SYSTEM = ('/System/', '/usr/lib/', '/Library/Apple/', '/private/var/db/', '/usr/share/', '/Library/Preferences/', '/dev/')


def bundle_gpui():
    for kind, binary in (('production', 'cmremote-gpui-production'), ('driver', 'cmremote-gpui-parity')):
        env = dict(os.environ, CMR_BUNDLE_BIN=str(OUT / 'gpui' / binary), CMR_BUNDLE_APP=str(APPS['gpui'][kind]))
        subprocess.run([str(ROOT / 'gpui/bundle.sh'), 'release'], env=env, check=True, stdout=subprocess.DEVNULL)


def data_dir(name):
    """A fresh data directory with the fixture connections and offline preferences."""
    path = BENCH / name
    if path.exists():
        shutil.rmtree(path)
    path.mkdir(parents=True)
    path.chmod(0o700)
    (path / 'confCons.xml').write_text(functional.connection_file())
    (path / 'preferences.json').write_text(json.dumps(PREFERENCES))
    return path


def production_args(app):
    if app == 'qt':
        # --dev-root PROJECT keeps Qt's data in PROJECT/.dev/macos/data; PROJECT needs a Cargo.toml.
        root = BENCH / 'qt-root'
        if root.exists():
            shutil.rmtree(root)
        root.mkdir(parents=True)
        (root / 'Cargo.toml').write_text('')
        data = root / '.dev/macos'
        data.mkdir(parents=True)
        data_dir('qt-root/.dev/macos/data')
        return ['--dev-root', str(root)]
    return ['--data', str(data_dir('gpui-data'))]


def kill_all():
    for pattern in ('RemoteManager.app/Contents/MacOS', 'qt_parity_driver.app/Contents/MacOS', 'Contents/MacOS/cmremote-gpui'):
        subprocess.run(['pkill', '-f', pattern], check=False)
    time.sleep(0.8)


def frontmost():
    out = subprocess.run(['osascript', '-e', 'tell application "System Events" to get unix id of first process whose frontmost is true'],
                         capture_output=True, text=True).stdout.strip()
    return int(out) if out.isdigit() else 0


def start(bundle, args):
    """Launches in the background; returns (pid, ms until the main window is on screen)."""
    out = subprocess.run([capture.tool('startwatch'), str(bundle), '600', *args], capture_output=True, text=True, timeout=60)
    result = json.loads(out.stdout)
    if result['window_ms'] is None:
        raise RuntimeError(f'{bundle.name}: no window')
    return result['pid'], result['window_ms']


def stop(pid):
    try:
        os.kill(pid, 15)
    except ProcessLookupError:
        return
    for _ in range(50):
        if subprocess.run(['kill', '-0', str(pid)], capture_output=True).returncode:
            return
        time.sleep(0.1)
    os.kill(pid, 9)


def cpu_seconds(pid):
    """User + system CPU time of the process (ps reports [hh:]mm:ss.cc)."""
    text = subprocess.run(['ps', '-o', 'time=', '-p', str(pid)], capture_output=True, text=True).stdout.strip()
    seconds = 0.0
    for part in text.split(':'):
        seconds = seconds * 60 + float(part)
    return seconds


def memory(pid):
    """(resident MB, physical footprint MB): footprint is what Activity Monitor shows as Memory."""
    rss = int(subprocess.run(['ps', '-o', 'rss=', '-p', str(pid)], capture_output=True, text=True).stdout.strip()) / 1024
    path = OUT / 'footprint.json'
    subprocess.run(['footprint', '-j', str(path), '-p', str(pid)], capture_output=True)
    footprint = json.loads(path.read_text())['processes'][0]['footprint'] / (1024 * 1024)
    return round(rss, 1), round(footprint, 1)


def loaded_code(pid):
    """Non-OS executable images mapped by the process: what a self-contained bundle must ship."""
    out = subprocess.run(['lsof', '-p', str(pid), '-Fn'], capture_output=True, text=True).stdout
    images = set()
    for line in out.splitlines():
        if not line.startswith('n/'):
            continue
        path = line[1:]
        if path.startswith(SYSTEM) or not os.path.isfile(path):
            continue
        if path.endswith(('.dylib', '.so')) or '.framework/' in path or '/Contents/MacOS/' in path:
            images.add(path)
    sizes = {p: os.path.getsize(p) for p in images}
    return {'images': len(images), 'mb': round(sum(sizes.values()) / (1024 * 1024), 1),
            'largest': sorted(((round(s / 1048576, 1), Path(p).name) for p, s in sizes.items()), reverse=True)[:6]}


def summary(values):
    return {'median': round(statistics.median(values), 1), 'min': round(min(values), 1), 'max': round(max(values), 1), 'runs': values}


# ---- Startup and idle (production builds) ----------------------------------------------------

def startup(runs):
    results = {'qt': [], 'gpui': []}
    first = {}
    for run in range(runs + 1):
        for app in ('qt', 'gpui'):
            kill_all()
            args = production_args(app)
            pid, ms = start(APPS[app]['production'], args)
            time.sleep(1.5)
            stop(pid)
            if run == 0:
                first[app] = ms  # the first launch after a build fills the file cache
            else:
                results[app].append(ms)
    return {app: {'first_launch_ms': first[app], 'window_ms': summary(results[app])} for app in results}


def idle(seconds=30):
    report = {}
    for app in ('qt', 'gpui'):
        kill_all()
        before = frontmost()
        pid, _ = start(APPS[app]['production'], production_args(app))
        time.sleep(10)  # document loaded, first layout and icon loads done
        rss, footprint = memory(pid)
        cpu0, t0 = cpu_seconds(pid), time.time()
        time.sleep(seconds)
        cpu = (cpu_seconds(pid) - cpu0) / (time.time() - t0) * 100
        code = loaded_code(pid)
        executable = next(Path(APPS[app]['production'], 'Contents/MacOS').iterdir())
        report[app] = {'rss_mb': rss, 'footprint_mb': footprint, 'idle_cpu_percent': round(cpu, 2), 'loaded_code': code,
                       'executable_mb': round(executable.stat().st_size / 1048576, 1),
                       'bundle_mb': round(sum(f.stat().st_size for f in Path(APPS[app]['production']).rglob('*') if f.is_file()) / 1048576, 1),
                       'activated': frontmost() == pid and before != pid}
        stop(pid)
    return report


# ---- Sessions (driven builds) ------------------------------------------------------------------

class Driven:
    def __init__(self, app):
        kill_all()
        self.app = app
        data = data_dir(f'driven-{app}')
        self.socket = f'/tmp/cmremote-bench-{app}.sock'
        if os.path.exists(self.socket):
            os.unlink(self.socket)
        args = ['--data', str(data), '--control', self.socket, '--theme', 'light']
        if app == 'gpui':
            args = ['--parity', '--show', '--rdp'] + args
        self.before = frontmost()
        self.pid, _ = start(APPS[app]['driver'], args)
        self.c = capture.Control(self.socket)
        self.c.connect()
        self.until(lambda: self.ask('wait-ready') is not None, 'ready')

    def ask(self, line):
        try:
            return self.c.send(line)
        except RuntimeError:
            return None

    def until(self, predicate, what, timeout=40):
        deadline = time.time() + timeout
        while time.time() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.05)
        raise RuntimeError(f'{self.app}: timed out waiting for {what}')

    def connect(self, name):
        """Opens the profile and answers the prompts the way a user would."""
        if self.app == 'gpui' and name.startswith('vnc'):
            # Qt asks for a VNC password during the handshake; GPUI's prompt for it isn't ported yet.
            self.c.send(f'credentials {name} {SECRET}')
        self.c.send(f'connect {name}')

        def step():
            # Both apps prompt for RDP and SSH credentials before connecting.
            if self.app == 'qt':
                # Any open dialog: the RDP prompt is a plain QDialog; the driver fills
                # only a dialog with a password field.
                dialogs = [w for w in (self.ask('windows') or '').split(';') if w and not w.startswith('MainWindow|')]
                if dialogs:
                    self.ask(f'dialog-password {SECRET}')
            else:
                self.ask(f'dialog-password {SECRET}')
            stats = (self.ask('session-stats') or '').split()
            if stats[:1] == ['terminal']:
                text = self.ask('session-text') or ''
                return stats if 'owned-ssh>' in text else None
            if stats[:1] == ['desktop'] and stats[1] != '0x0' and int(stats[2]) > 0:
                return stats
            return None
        return self.until(step, f'{name} connected')

    def disconnect(self, name):
        self.c.send(f'disconnect {name}' if self.app == 'qt' else 'disconnect')
        self.until(lambda: self.ask('session-stats') is None, f'{name} closed')

    def stats(self):
        return (self.ask('session-stats') or '').split()

    def close(self):
        activated = frontmost() == self.pid and self.before != self.pid
        try:
            self.c.send('quit')
        except Exception:
            pass
        stop(self.pid)
        return activated


VNC_LOAD = ("su vncfixture -c \"DISPLAY=:1 xterm -title cmr-bench -geometry 160x60+0+0 "
            "-e sh -c 'while :; do seq 1 100000; done'\" >/dev/null 2>&1 &")


def reset_vnc():
    """A fresh VNC fixture, so every run starts from its default 1280x800 desktop
    (Xvnc keeps the last client-requested size across connections, and a restarted
    container keeps stale X locks)."""
    fixtures.recreate('cmremote-gpui-vnc')
    deadline = time.time() + 60
    while time.time() < deadline:
        probe = subprocess.run(['docker', 'exec', 'cmremote-gpui-vnc', 'sh', '-c', 'pgrep -f xfdesktop >/dev/null'], capture_output=True)
        if probe.returncode == 0:
            time.sleep(4)  # the desktop's first paint
            return
        time.sleep(0.5)
    raise RuntimeError('the VNC fixture did not come back')


def flood(d, runs, lines):
    """Floods the terminal (`seq`, about 1.3 MB) and times it until the end marker is on screen."""
    d.connect('ssh-fixture')
    wall, cpu = [], []
    for _ in range(runs):
        d.ask('type clear\\n')
        time.sleep(0.5)
        cpu0, t0 = cpu_seconds(d.pid), time.time()
        d.c.send(f'type seq 1 {lines}; echo FLOOD-$((40+2))\\n')
        d.until(lambda: any(row.strip() == 'FLOOD-42' for row in (d.ask('session-text') or '').split('\x1f')), 'flood end', timeout=120)
        wall.append(round(time.time() - t0, 3))
        cpu.append(round(cpu_seconds(d.pid) - cpu0, 2))
    rss, footprint = memory(d.pid)
    d.disconnect('ssh-fixture')
    return {'lines': lines, 'wall_s': summary(wall), 'client_cpu_s': summary(cpu), 'rss_mb': rss, 'footprint_mb': footprint}


def desktop(d, name, load, seconds):
    d.connect(name)
    time.sleep(3)
    report = {}
    for phase in ('static', 'load') if load else ('static',):
        if phase == 'load':
            subprocess.run(['docker', 'exec', 'cmremote-gpui-vnc', 'sh', '-c', load], check=True)
            time.sleep(2)
        s0, cpu0, t0 = d.stats(), cpu_seconds(d.pid), time.time()
        time.sleep(seconds)
        s1, cpu1, t1 = d.stats(), cpu_seconds(d.pid), time.time()
        elapsed = t1 - t0
        presented = int(s1[3]) - int(s0[3])
        if s0[1] != s1[1]:
            raise RuntimeError(f'{d.app} {name}: the desktop size changed during the measurement ({s0[1]} -> {s1[1]})')
        report[phase] = {'desktop': s1[1], 'updates_per_s': round((int(s1[2]) - int(s0[2])) / elapsed, 1),
                         'presented_fps': round(presented / elapsed, 1), 'cpu_percent': round((cpu1 - cpu0) / elapsed * 100, 1),
                         'cpu_ms_per_presented_frame': round((cpu1 - cpu0) * 1000 / presented, 2) if presented else None}
        if phase == 'load':
            subprocess.run(['docker', 'exec', 'cmremote-gpui-vnc', 'pkill', '-f', 'cmr-bench'], check=False)
    report['rss_mb'], report['footprint_mb'] = memory(d.pid)
    d.disconnect(name)
    return report


def sessions(floods, visible, seconds=10, lines=200000):
    """All session workloads in one launch per app.

    By default the window stays wherever it opened, behind the user's windows, and is
    never raised or activated. Neither app draws a fully covered window (GPUI stops
    its display link on occlusion, Qt stops exposing it), so presented frame rates
    are only meaningful with --visible. That floats the window above everything for
    about a minute per app: run it only when the user has agreed to it.
    """
    report = {'visible': visible}
    for app in ('qt', 'gpui'):
        reset_vnc()
        d = Driven(app)
        result = {}
        try:
            if visible:
                d.ask('raise')
                time.sleep(1.5)  # the level change can re-lay out the window once
            result['ssh'] = flood(d, floods, lines)
            result['vnc'] = desktop(d, 'vnc-fixture', VNC_LOAD, seconds)
            result['rdp'] = desktop(d, 'rdp-fixture', None, seconds)
        finally:
            result['activated'] = d.close()
        report[app] = result
        print(app, json.dumps(result), flush=True)
    return report


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--runs', type=int, default=10)
    parser.add_argument('--only', action='append', default=[])
    parser.add_argument('--visible', action='store_true',
                        help='float session windows above all others to measure frame rates (covers the screen; ask first)')
    args = parser.parse_args()
    for app in APPS.values():
        if not app['production'].parent.exists():
            raise SystemExit(f'{app["production"]} is missing; build it first')
    OUT.mkdir(parents=True, exist_ok=True)
    bundle_gpui()
    path = OUT / 'report.json'
    report = json.loads(path.read_text()) if args.only and path.exists() else {}
    report['machine'] = {
        'os': subprocess.run(['sw_vers', '-productVersion'], capture_output=True, text=True).stdout.strip(),
        'cpu': subprocess.run(['sysctl', '-n', 'machdep.cpu.brand_string'], capture_output=True, text=True).stdout.strip(),
        'memory_gb': int(subprocess.run(['sysctl', '-n', 'hw.memsize'], capture_output=True, text=True).stdout) // 2**30,
    }
    steps = {
        'startup': lambda: startup(args.runs),
        'idle': idle,
        'sessions': lambda: sessions(max(3, args.runs // 3), args.visible),
    }
    try:
        for name, step in steps.items():
            if args.only and name not in args.only:
                continue
            print(f'{name} …', flush=True)
            report[name] = step()
            print(json.dumps(report[name], indent=1), flush=True)
            path.write_text(json.dumps(report, indent=1))
    finally:
        kill_all()
    return 0


if __name__ == '__main__':
    sys.exit(main())
