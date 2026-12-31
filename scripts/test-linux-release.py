#!/usr/bin/env python3
"""Launch the finished AppImage and Flatpak in clean containers, on X11 and on Wayland.

The containers hold only what a stock desktop provides, never the development image's libraries.
The Flatpak runs in its real sandbox, so its container is privileged and uses this machine's CPU type
(an emulated bubblewrap cannot load its seccomp filter). Containers are removed when done.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import re
import subprocess
import sys
import uuid
sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
from docker import configuration

DISPLAYS = 'xvfb weston fonts-dejavu-core libgl1-mesa-dri'
# From package.py's LINUX_HOST: the libraries a stock Ubuntu desktop has.
DESKTOP = ('libgl1 libegl1 libdrm2 libx11-6 libx11-xcb1 libice6 libsm6 libxcb-glx0 libxcb-randr0 libxcb-render0 libxcb-shape0 libxcb-shm0 '
           'libxcb-sync1 libxcb-xfixes0 libwayland-client0 libwayland-cursor0 libwayland-egl1 libdbus-1-3 libfontconfig1 '
           'libfreetype6 libglib2.0-0t64 libbrotli1 libzstd1')
INSTALL = ('export DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8; apt-get -qq update; '
           'apt-get -qq install -y --no-install-recommends %s >/tmp/apt.log 2>&1 || { cat /tmp/apt.log; exit 1; }\n')
# $RUN is the command under test. "ready" waits for the display server's socket.
CHECK = '''
export XDG_RUNTIME_DIR=$HOME/runtime LIBGL_ALWAYS_SOFTWARE=1 LANG=C.UTF-8
mkdir -p -m 700 "$XDG_RUNTIME_DIR"
ready() { for i in $(seq 100); do [ -S "$1" ] && return; sleep 0.1; done; echo "No display server at $1"; exit 1; }
Xvfb :7 -screen 0 1280x800x24 >/dev/null 2>&1 & ready /tmp/.X11-unix/X7
weston --backend=headless-backend.so --socket=wayland-7 >/dev/null 2>&1 & ready "$XDG_RUNTIME_DIR/wayland-7"
failed=0
check() { name=$1; shift; if timeout 90 env "$@" $RUN --smoke; then echo "$name: passed"; else echo "$name: FAILED ($?)"; failed=1; fi; }
check X11 -u WAYLAND_DISPLAY DISPLAY=:7 XDG_SESSION_TYPE=x11
check Wayland -u DISPLAY WAYLAND_DISPLAY=wayland-7 XDG_SESSION_TYPE=wayland
exit $failed
'''
APPIMAGE = 'set -eu\n' + INSTALL % (DISPLAYS + ' ' + DESKTOP) + '''
export HOME=/root; cd /tmp
cp /release/app.appimage app && chmod +x app && ./app --appimage-extract >/dev/null
RUN=/tmp/squashfs-root/AppRun
''' + CHECK
FLATPAK = 'set -eu\n' + INSTALL % (DISPLAYS + ' flatpak dbus dbus-daemon ca-certificates') + '''
useradd -m tester; mkdir -p /run/dbus -m 755; mkdir -p -m 1777 /tmp/.X11-unix
dbus-daemon --system --fork; flatpak remotes --system >/dev/null
cat > /tmp/check.sh <<'END'
set -eu; cd
flatpak install --user -y --noninteractive /release/app.flatpak
RUN="flatpak run org.remotemanager.RemoteManager"
''' + CHECK + '''
END
exec su tester -s /bin/sh -c 'export HOME=/home/tester; exec dbus-run-session -- sh /tmp/check.sh'
'''


def base_images():
    """The pinned Ubuntu images the Dockerfile already uses."""
    found = dict(re.findall(r'^FROM (?:ubuntu:(\d+\.\d+)@(sha256:[0-9a-f]{64}))', (ROOT / 'Dockerfile').read_text(), re.M))
    return {version: 'ubuntu:' + version + '@' + found[version] for version in ('24.04', '26.04')}


def cases(appimage, flatpak, native):
    images = base_images()
    result = [('AppImage on Ubuntu ' + version, 'amd64', image, appimage, 'app.appimage', APPIMAGE, [])
              for version, image in images.items()] if appimage else []
    if flatpak: result.append(('Flatpak', native, images['26.04'], flatpak, 'app.flatpak', FLATPAK, ['--privileged']))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--appimage', type=Path)
    parser.add_argument('--flatpak', type=Path)
    args = parser.parse_args()
    if not args.appimage and not args.flatpak: parser.error('Give --appimage, --flatpak or both')
    for path in (args.appimage, args.flatpak):
        if path and not path.is_file(): parser.error('No such file: ' + str(path))
    docker, env, _, native = configuration()

    def launch(case):
        name, arch, image, package, inside, script, options = case
        container = 'cmremote-release-check-' + uuid.uuid4().hex[:12]
        command = docker + ['run', '--rm', '--init', '--name', container, '--platform', 'linux/' + arch, *options,
                            '-v', str(package.resolve()) + ':/release/' + inside + ':ro', image, 'sh', '-c', script]
        try:
            result = subprocess.run(command, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=900)
            return name, result.returncode, result.stdout
        except subprocess.TimeoutExpired as error:
            return name, 'timed out', str(error.stdout or '')
        finally:
            subprocess.run(docker + ['rm', '-f', container], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    failures = []
    selected = cases(args.appimage, args.flatpak, native)
    with ThreadPoolExecutor(len(selected)) as pool:
        for name, code, output in pool.map(launch, selected):
            print('== ' + name + '\n' + output, flush=True)
            if code: failures.append(name + ' (' + str(code) + ')')
    if failures: raise SystemExit('Release launch checks failed: ' + ', '.join(failures))
    print('Release launch checks: passed')


if __name__ == '__main__':
    main()
