#!/usr/bin/env python3
"""Starts or stops the loopback protocol fixtures used by functional.py.

  python3 tools/parity/fixtures.py up     # build the Dockerfile targets and run them
  python3 tools/parity/fixtures.py down   # remove the containers

The fixtures are the repository's own Dockerfile targets (rdp-fixture, ssh-fixture,
vnc-fixture). They are bound to 127.0.0.1 only, on ports that don't clash with
other fixture runs. The synthetic password is created once in
build/parity/fixture-secret, and the SSH key in build/parity/ssh/id_ed25519.
Docker receives both as `-e NAME` from this process's environment, so neither
value appears on a command line or in output.
"""
import os
import secrets
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SECRET = ROOT / 'build/parity/fixture-secret'
KEY = ROOT / 'build/parity/ssh/id_ed25519'
FIXTURES = {
    # container: (Dockerfile target, host port, container port, secret variable)
    'cmremote-gpui-rdp': ('rdp-fixture', 33389, 3389, 'RM_RDP_TEST_PASSWORD'),
    'cmremote-gpui-vnc': ('vnc-fixture', 35900, 5900, 'RM_VNC_TEST_PASSWORD'),
    'cmremote-gpui-ssh': ('ssh-fixture', 32222, 22, 'RM_SSH_TEST_PASSWORD'),
}


def run(*args, env=None):
    subprocess.run(args, check=True, cwd=ROOT, env=env, stdout=subprocess.DEVNULL)


def credentials():
    SECRET.parent.mkdir(parents=True, exist_ok=True)
    if not SECRET.exists():
        SECRET.write_text(secrets.token_urlsafe(18))
        SECRET.chmod(0o600)
    if not KEY.exists():
        KEY.parent.mkdir(parents=True, exist_ok=True)
        run('ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-C', 'cmremote-parity', '-f', str(KEY))
    return SECRET.read_text().strip(), (KEY.parent / 'id_ed25519.pub').read_text().strip()


def environment():
    password, public_key = credentials()
    return dict(os.environ, RM_RDP_TEST_PASSWORD=password, RM_VNC_TEST_PASSWORD=password,
                RM_SSH_TEST_PASSWORD=password, RM_SSH_AUTHORIZED_KEY=public_key)


def recreate(name, env=None):
    """Replaces one fixture container with a fresh one from its built image."""
    target, host_port, port, variable = FIXTURES[name]
    subprocess.run(['docker', 'rm', '-f', name], cwd=ROOT, capture_output=True)
    extra = ['-e', 'RM_SSH_AUTHORIZED_KEY'] if target == 'ssh-fixture' else []
    run('docker', 'run', '-d', '--name', name, '-e', variable, *extra,
        '-p', f'127.0.0.1:{host_port}:{port}', f'{name}-fixture', env=env or environment())


def up():
    env = environment()
    for name, (target, host_port, _, _) in FIXTURES.items():
        print(f'building {target}')
        run('docker', 'build', '-q', '--target', target, '-t', f'{name}-fixture', '.')
        recreate(name, env)
        print(f'{name} on 127.0.0.1:{host_port}')


def down():
    for name in FIXTURES:
        subprocess.run(['docker', 'rm', '-f', name], cwd=ROOT, capture_output=True)
        print(f'removed {name}')


if __name__ == '__main__':
    command = sys.argv[1] if len(sys.argv) > 1 else ''
    if command not in ('up', 'down'):
        sys.exit(__doc__)
    up() if command == 'up' else down()
