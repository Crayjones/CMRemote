#!/usr/bin/env python3
"""Functional parity tests of the GPUI app against the repository's protocol
fixtures (Phase 6). The real app is driven through the parity control socket,
exactly as a user would use it: connections open from the tree, RDP and SSH
credentials are entered in the credentials prompt and confirmed with OK, the VNC
password in the prompt the server's handshake opens, saved passwords (written by
the Qt app) connect without asking, input goes through the session, and every
check observes the remote side.

  .dev/parity-venv/bin/python tools/parity/functional.py [--only NAME]

Fixtures (Dockerfile targets, loopback only):
  rdp-fixture  127.0.0.1:33389  xrdp; its Tk app logs key and button events to /tmp/rm-input
  vnc-fixture  127.0.0.1:35900  TigerVNC VncAuth with an XFCE desktop
  ssh-fixture  127.0.0.1:32222  OpenSSH, password and ed25519 key login, prompt 'owned-ssh> '

Secrets: build/parity/fixture-secret (synthetic test password shared by the
fixtures) and build/parity/ssh/id_ed25519. Neither is printed or passed on a
command line. Data lives in /Users/Shared/cmremote-parity/functional, never the
user's application data.

Output: build/parity/functional/report.json and a screenshot per session test.
"""
import argparse
import json
import os
import shutil
import socket
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import capture  # noqa: E402  (Control, APPS)
import fixtures  # noqa: E402  (recreate)

ROOT = Path(__file__).resolve().parents[2]
DATA = Path('/Users/Shared/cmremote-parity/functional')
OUT = ROOT / 'build/parity/functional'
SECRET = ROOT / 'build/parity/fixture-secret'
KEY = ROOT / 'build/parity/ssh/id_ed25519'
WRONG = OUT / 'wrong-secret'
SOCKET = '/tmp/cmremote-functional-gpui.sock'
GATEWAY_PORT = 34443


def connection_file():
    """The parity fixture's file header (same default-key protection) with fixture connections."""
    header = (ROOT / 'tools/parity/fixtures/confCons.xml').read_text().split('<Node', 1)[0]
    nodes = [
        ('11', 'rdp-fixture', 'RDP', '33389', 'rdpfixture', ' Resolution="FitToWindow" Colors="Colors32Bit"'),
        ('12', 'vnc-fixture', 'VNC', '35900', '', ''),
        ('13', 'ssh-fixture', 'SSH2', '32222', 'sshfixture', ''),
        ('14', 'ssh-key-fixture', 'SSH2', '32222', 'sshfixture', f' RmSshAuth="private_key" RmSshKeyPath="{KEY}"'),
        ('15', 'ssh-closed-port', 'SSH2', '1', 'sshfixture', ''),
        # Saved, reviewed passwords (written by the Qt app in reset()).
        ('16', 'ssh-saved', 'SSH2', '32222', 'sshfixture', ''),
        ('17', 'vnc-saved', 'VNC', '35900', '', ' RedirectClipboard="true"'),
        # vnc-saved and rdp-saved share the clipboard (vnc_clipboard, rdp_clipboard).
        ('18', 'rdp-saved', 'RDP', '33389', 'rdpfixture', ' Resolution="FitToWindow" Colors="Colors32Bit" RedirectClipboard="true"'),
        # Minutes to Idle (rdp_idle runs it on a test interval).
        ('19', 'rdp-idle', 'RDP', '33389', 'rdpfixture', ' Resolution="FitToWindow" Colors="Colors32Bit" RDPMinutesToIdleTimeout="1"'),
        # VeNCrypt X509Vnc: a certificate from the fixture's private CA (vnc_certificate).
        ('23', 'vnc-x509', 'VNC', '35905', '', ''),
        # An RD Gateway with separate credentials and no saved gateway password (rdp_gateway).
        ('24', 'rdp-gateway', 'RDP', '33389', 'rdpfixture', ' Resolution="FitToWindow" Colors="Colors32Bit" RDGatewayUsageMethod="Always" '
         f'RDGatewayHostname="127.0.0.1" RmGatewayPort="{GATEWAY_PORT}" RDGatewayUsername="gateway-user" RDGatewayDomain="" '
         'RDGatewayUseConnectionCredentials="No"'),
    ]
    folder = ('<Node xmlns="" Id="00000000-0000-4000-8000-000000000020" Type="Container" Name="folder-fixture" Expanded="true" '
              'Protocol="SSH2" Port="32222" Hostname="127.0.0.1" Username="sshfixture" Domain="" Descr="" Icon="" Password="" InheritPassword="false">'
              + ''.join(f'<Node xmlns="" Id="00000000-0000-4000-8000-0000000000{i}" Type="Connection" Name="{name}" Protocol="SSH2" '
                        f'Hostname="127.0.0.1" Port="32222" Username="sshfixture" Domain="" Descr="" Icon="" Password="" InheritPassword="false" '
                        f'RmSshAuth="private_key" RmSshKeyPath="{KEY}"/>' for i, name in (('21', 'folder-key-a'), ('22', 'folder-key-b')))
              + '</Node>')
    body = ''.join(
        f'<Node xmlns="" Id="00000000-0000-4000-8000-0000000000{i}" Type="Connection" Name="{name}" Protocol="{protocol}" '
        f'Hostname="127.0.0.1" Port="{port}" Username="{user}" Domain="" Descr="" Icon="" Password="" InheritPassword="false"{extra}/>'
        for i, name, protocol, port, user, extra in nodes)
    return header + body + folder + '</Connections>'


def reset():
    if DATA.exists():
        shutil.rmtree(DATA)
    DATA.mkdir(parents=True)
    DATA.chmod(0o700)
    (DATA / 'confCons.xml').write_text(connection_file())
    # The fixture secret saved as the *-saved connections' password and reviewed, by the Qt
    # app's own ConnectionXml (qt_parity_driver --save-passwords; the secret stays in its file).
    driver = ROOT / 'build/macos/app/qt_parity_driver.app/Contents/MacOS/qt_parity_driver'
    subprocess.run([str(driver), '--save-passwords', str(DATA / 'confCons.xml'), str(DATA / 'confCons.xml'), str(SECRET)]
                   + [f'00000000-0000-4000-8000-0000000000{i}' for i in ('16', '17', '18')], check=True)
    (DATA / 'preferences.json').write_text(json.dumps({'version': 1, 'categorized': True, 'property_help': True, 'quick_connect': True,
                                                      'lock_toolbars': False, 'openh264': False, 'theme': 'light'}))
    OUT.mkdir(parents=True, exist_ok=True)
    WRONG.write_text('not-the-password\n')
    WRONG.chmod(0o600)


def launch():
    spec = capture.APPS['gpui']
    subprocess.run(['pkill', '-f', spec['process']], check=False)
    time.sleep(0.5)
    if os.path.exists(SOCKET):
        os.unlink(SOCKET)
    subprocess.run(['open', '-g', '-n', '-a', str(spec['bundle']), '--args', '--parity', '--data', str(DATA), '--control', SOCKET,
                    '--theme', 'light'], check=True)
    control = capture.Control(SOCKET)
    control.connect()
    for _ in range(150):
        try:
            control.send('wait-ready')
            return control
        except RuntimeError:
            time.sleep(0.1)
    raise SystemExit('the GPUI app never became ready')


class Check:
    def __init__(self, control):
        self.c = control

    def ask(self, line):
        try:
            return self.c.send(line)
        except RuntimeError as error:
            return 'ERR ' + str(error)

    def until(self, what, predicate, line, timeout=25):
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            last = self.ask(line)
            if predicate(last):
                return last
            time.sleep(0.2)
        raise AssertionError(f'{what}: timed out, last reply {last!r}')

    def connect(self, name, secret=None):
        """Connect from the tree and answer the credentials prompt: type the secret
        (read by the app from a file, never sent) or keep the prompt's fields, then OK."""
        self.c.send(f'connect {name}')
        self.accept(secret)

    def accept(self, secret=None):
        line = f'dialog-password {secret}' if secret else 'dialog-accept'
        self.until('credentials prompt', lambda r: not r.startswith('ERR'), line, timeout=5)

    def screen(self):
        return self.ask('session-text').split('\x1f')

    def grab(self, name):
        self.c.send(f'grab MainWindow {OUT / (name + ".png")}')


def rdp_input():
    result = subprocess.run(['docker', 'exec', 'cmremote-gpui-rdp', 'sh', '-c', 'cat /tmp/rm-input 2>/dev/null; rm -f /tmp/rm-input'],
                            capture_output=True, text=True)
    return result.stdout


# ---- Tests -----------------------------------------------------------------------

def ssh_password(t):
    t.connect('ssh-fixture', SECRET)
    # SessionPane accepts the server key without prompting or saving trust.
    t.until('shell prompt', lambda r: 'owned-ssh>' in r, 'session-text')
    t.c.send('type echo parity-$((6*7))\\n')
    t.until('command output', lambda r: any(line.strip() == 'parity-42' for line in r.split('\x1f')), 'session-text')
    t.grab('ssh-session')
    assert not (DATA / 'ssh-host-keys.json').exists(), 'a host key was saved; Qt saves none'
    return 'password login with no host-key prompt and nothing saved, as Qt; command output read back'


def ssh_key(t):
    t.connect('ssh-key-fixture')
    t.until('shell prompt', lambda r: 'owned-ssh>' in r, 'session-text')
    t.c.send('type whoami\\n')
    t.until('whoami', lambda r: any(line.strip() == 'sshfixture' for line in r.split('\x1f')), 'session-text')
    return 'ed25519 key login'


def ssh_resize(t):
    t.connect('ssh-key-fixture')
    t.until('shell prompt', lambda r: 'owned-ssh>' in r, 'session-text')
    before = t.ask('session-state').split()[2]
    t.c.send('size 1600 1000')
    after = t.until('grid resize', lambda r: r.split()[2] != before, 'session-state').split()[2]
    columns, rows = after.split('x')
    t.c.send('type stty size\\n')
    t.until('remote pty size', lambda r: any(line.strip() == f'{rows} {columns}' for line in r.split('\x1f')), 'session-text')
    t.c.send('size 1129 603')
    return f'window resize {before} -> {after}; the remote pty reports {rows} {columns}'


def ssh_wrong_password(t):
    t.connect('ssh-fixture', WRONG)
    state = t.until('rejection', lambda r: 'failed' in r, 'session-state')
    return 'wrong password ends the session as failed: ' + state


def ssh_unreachable(t):
    t.connect('ssh-closed-port', SECRET)
    state = t.until('failure', lambda r: 'failed' in r, 'session-state')
    return 'closed port fails cleanly: ' + state


def fresh_vnc():
    """Each VNC test starts on a fresh server (TigerVNC's blacklist, fixtures.fresh)."""
    fixtures.fresh('cmremote-gpui-vnc')


def vnc(t):
    fresh_vnc()
    # Qt connects first and asks only when the server's VncAuth challenge arrives.
    t.c.send('connect vnc-fixture')
    t.until('password prompt from the handshake', lambda r: r.startswith('vnc credentials'), 'session-state')
    t.accept(SECRET)
    state = t.until('desktop frames', lambda r: r.startswith('vnc connected') and int(r.split()[3]) > 0, 'session-state')
    size = state.split()[2]
    time.sleep(2)  # let the XFCE desktop settle
    base = t.ask('frame-hash')
    w, h = (int(v) for v in size.split('x'))
    # A right-click on the desktop opens XFCE's desktop menu; Escape closes it.
    t.c.send(f'click {w // 2} {h // 2} 3')
    t.until('remote reacts to the pointer', lambda r: r != base and not r.startswith('ERR'), 'frame-hash')
    t.grab('vnc-session')
    menu = t.ask('frame-hash')
    t.c.send('key escape')
    # The panel clock can change too, so "closed" is checked as a change from the menu frame.
    t.until('remote reacts to the keyboard', lambda r: r != menu and not r.startswith('ERR'), 'frame-hash', timeout=10)
    return f'VncAuth login, {size} desktop; right-click opened the desktop menu and Escape closed it'


def vnc_wrong_password(t):
    fresh_vnc()
    t.c.send('connect vnc-fixture')
    t.accept(WRONG)
    state = t.until('rejection', lambda r: 'failed' in r or 'disconnected' in r, 'session-state')
    assert 'rejected_the_password' in state, f'expected the VncWorker rejection text, got {state}'
    return 'wrong password: ' + state


def vnc_cancel(t):
    # Cancel ends this connection attempt; the tab stays for Reconnect (SessionPane).
    fresh_vnc()
    t.c.send('connect vnc-fixture')
    t.until('password prompt', lambda r: r.startswith('vnc credentials'), 'session-state')
    t.c.send('dialog-cancel')
    assert t.ask('dialog-accept').startswith('ERR'), 'the prompt stayed open'
    assert t.ask('sessions').split()[0] == '1', 'Cancel closed the tab'
    return 'Cancel in the VNC prompt ends the attempt and keeps the tab'


def notifications(t):
    # MainWindow's notifications for a session, compared with what the Qt app posts for
    # the same VNC login (recorded with the Qt driver's `notices`).
    fresh_vnc()
    before = len(t.ask('notices').split('\x1f'))
    t.c.send('connect vnc-fixture')
    t.until('password prompt', lambda r: r.startswith('vnc credentials'), 'session-state')
    t.accept(SECRET)
    t.until('connected', lambda r: r.startswith('vnc connected'), 'session-state')
    t.c.send('disconnect')
    notices = t.ask('notices').split('\x1f')[before:]
    prefix = 'Information|VNC 127.0.0.1:35900 (vnc-fixture): '
    # Both apps read the worker's phase when the UI thread drains it, so phases that pass
    # while the UI is busy are skipped (Qt showed "authenticating" before and after the
    # prompt on loopback). Which "connecting — VNC — …" details appear is timing; the order,
    # levels and texts are not.
    assert notices[0] == 'Information|Opening VNC 127.0.0.1:35900 (vnc-fixture)', notices
    assert notices[-2:] == [prefix + 'connected', 'Information|Disconnecting VNC 127.0.0.1:35900 (vnc-fixture)'], notices
    middle = notices[1:-2]
    assert prefix + 'connecting — VNC — password required' in middle, notices
    allowed = {'resolving host', 'connecting', 'authenticating', 'password required'}
    assert all(n.startswith(prefix + 'connecting — VNC — ') and n.split(' — ')[-1] in allowed for n in middle), notices
    return 'Opening, state and Disconnecting notifications match the Qt app for a VNC login'


def rdp(t):
    rdp_input()
    t.connect('rdp-fixture', SECRET)
    state = t.until('desktop frames', lambda r: r.startswith('rdp connected') and int(r.split()[3]) > 0, 'session-state', timeout=40)
    time.sleep(2)
    t.c.send('type parity')
    t.c.send('click 200 150 1')
    deadline = time.time() + 10
    log = ''
    while time.time() < deadline:
        log += rdp_input()
        # Tk writes event.type numerically: 2 KeyPress, 4 ButtonPress (with root coordinates).
        events = [line.split() for line in log.splitlines()]
        keys = ''.join(e[1] for e in events if e[0] in ('2', 'KeyPress') and len(e[1]) == 1)
        clicks = [e for e in events if e[0] in ('4', 'ButtonPress')]
        if keys.endswith('parity') and clicks:
            break
        time.sleep(0.5)
    t.grab('rdp-session')
    assert keys.endswith('parity'), f'keys not received: {log!r}'
    assert clicks and clicks[-1][2:4] == ['200', '150'], f'click not received at 200,150: {log!r}'
    return f'NLA login, {state.split()[2]} desktop; typed keys and a click arrived in the remote app'


def rdp_wrong_password(t):
    # xrdp accepts the connection and shows its own login screen when NLA is not
    # used, so a wrong password must not reach the user's session: no input arrives.
    rdp_input()
    t.connect('rdp-fixture', WRONG)
    state = t.until('a result', lambda r: 'failed' in r or 'disconnected' in r or (r.startswith('rdp connected') and int(r.split()[3]) > 0),
                    'session-state', timeout=40)
    if 'connected' in state:
        time.sleep(2)
        t.c.send('type x')
        time.sleep(2)
        assert not rdp_input(), 'input reached the user session with a wrong password'
        return 'wrong password: xrdp shows its login screen; the user session receives nothing'
    return 'wrong password: ' + state


def tabs(t):
    t.connect('ssh-key-fixture')
    t.connect('ssh-fixture', SECRET)
    # An open profile shows its tab again, without a prompt.
    t.c.send('connect ssh-key-fixture')
    assert t.ask('dialog-accept').startswith('ERR'), 'connecting an open profile prompted again'
    count = t.ask('sessions').split('|')[0].split()
    assert count[0] == '2' and count[1] == '0', f'expected 2 tabs with the first open again, got {count}'
    t.c.send('disconnect')
    t.c.send('disconnect')
    assert t.ask('sessions').split()[0] == '0'
    return 'connecting an open profile shows its tab; disconnect closes tabs'


def tree_menu(t):
    def disconnect_enabled():
        t.c.send('menu tree ssh-key-fixture')
        items = t.ask('menu-dump').split(';')
        t.c.send('close-popups')
        row = next(i for i in items if i.startswith('actionTreeDisconnect|'))
        return 'e' in row.split('|')[3]
    assert not disconnect_enabled(), 'Disconnect is enabled with no session'
    t.c.send('menu tree ssh-key-fixture')
    t.c.send('menu-pick actionTreeConnect')
    t.accept()
    t.until('connected from the menu', lambda r: r.startswith('ssh connected'), 'session-state')
    assert disconnect_enabled(), 'Disconnect is disabled with an open session'
    t.c.send('menu tree ssh-key-fixture')
    t.c.send('menu-pick actionTreeDisconnect')
    assert t.ask('sessions').split()[0] == '0', 'Disconnect left the tab open'
    return 'context menu Connect opens the session; Disconnect enables with it and closes the tab'


def folder_connect(t):
    # MainWindow::continueFolderConnect: one prompt at a time; the next opens after the last is answered.
    t.c.send('menu tree folder-fixture')
    t.c.send('menu-pick actionTreeConnect')
    dialogs = lambda: [w for w in t.ask('windows').split(';') if not w.startswith('MainWindow|')]
    assert len(dialogs()) == 1 and t.ask('sessions').split()[0] == '0', 'the first prompt did not open alone'
    t.accept()
    t.until('the second prompt after the first session', lambda r: r.split()[0] == '1' and len(dialogs()) == 1, 'sessions', timeout=5)
    t.accept()
    t.until('both sessions', lambda r: r.split()[0] == '2' and not dialogs(), 'sessions', timeout=5)
    for _ in range(2):
        t.until('shell prompt', lambda r: 'owned-ssh>' in r, 'session-text')
        t.c.send('disconnect')
    return 'folder Connect prompts for each connection in turn and opens both sessions'


def no_prompt(t, seconds=1.0):
    """No credentials prompt or message box opens within `seconds`."""
    deadline = time.time() + seconds
    while time.time() < deadline:
        windows = [w for w in t.ask('windows').split(';') if w and not w.startswith('MainWindow|')]
        assert not windows, f'a prompt opened: {windows}'
        time.sleep(0.1)


def ssh_saved(t):
    # MainWindow::lookupFileCredentials: a reviewed saved password connects without asking.
    t.c.send('connect ssh-saved')
    no_prompt(t)
    t.until('shell prompt', lambda r: 'owned-ssh>' in r, 'session-text')
    return 'the saved SSH password signs in with no prompt'


def vnc_saved(t):
    # The saved VNC password answers the server's VncAuth challenge (vncPasswordAuthentication).
    fresh_vnc()
    t.c.send('connect vnc-saved')
    state = t.until('desktop frames', lambda r: r.startswith('vnc connected') and int(r.split()[3]) > 0, 'session-state')
    no_prompt(t, 0.2)
    return 'the saved VNC password answers the handshake with no prompt: ' + state


def server_cursors(t):
    # DesktopView shows the server's cursor over the presented desktop and the local arrow
    # elsewhere (refreshRemoteCursor), for both protocols.
    details = []
    for name, protocol, timeout in (('vnc-saved', 'vnc', 20), ('rdp-saved', 'rdp', 40)):
        if protocol == 'vnc':
            fresh_vnc()
        t.c.send(f'connect {name}')
        t.until('desktop frames', lambda r: r.startswith(f'{protocol} connected') and int(r.split()[3]) > 0, 'session-state', timeout=timeout)
        # TigerVNC sends an empty cursor until the pointer moves, then the desktop's own.
        over = t.until('the server cursor shown over the desktop', lambda r: r.startswith('bitmap') and ' shown ' in r, 'hover desktop', timeout=20)
        out = t.ask('hover outside')
        assert out.endswith(' local'), f'{protocol}: the local cursor is not restored outside the desktop: {out}'
        details.append(f'{protocol} {over}')
        t.ask('disconnect')
    return '; '.join(details)


def vnc_clipboard_tool(*args, text=None):
    """xclip on the fixture's first display (port 5900), as the desktop's user."""
    return subprocess.run(['docker', 'exec', '-i', '-u', 'vncfixture', '-e', 'DISPLAY=:1', 'cmremote-gpui-vnc', 'xclip', '-selection', 'clipboard', *args],
                          input=text, capture_output=True, text=True, timeout=10).stdout


def vnc_clipboard(t):
    # SessionClipboard over RFB cut text (ISO 8859-1), on the app's private clipboard.
    fresh_vnc()
    t.c.send('clipboard-focus on')
    try:
        t.c.send('connect vnc-saved')
        t.until('desktop frames', lambda r: r.startswith('vnc connected') and int(r.split()[3]) > 0, 'session-state')
        t.until('sharing, owning the route', lambda r: r == 'true true', 'clipboard-state', timeout=10)
        # Host copy → the server's clipboard; Latin-1 survives, other characters become '?'.
        t.c.send('clipboard-set host-vnc-clipboard é\\nline two 😀')
        deadline = time.time() + 10
        remote = ''
        while time.time() < deadline and not remote.startswith('host-vnc-clipboard'):
            remote = vnc_clipboard_tool('-o')
            time.sleep(0.3)
        assert remote == 'host-vnc-clipboard é\nline two ??', f'server clipboard: {remote!r}'
        # Server copy → host clipboard. xclip -i keeps serving the selection in the background.
        subprocess.Popen(['docker', 'exec', '-i', '-u', 'vncfixture', '-e', 'DISPLAY=:1', 'cmremote-gpui-vnc', 'sh', '-c',
                          'printf "server-vnc-clipboard ü" | xclip -selection clipboard -i >/dev/null 2>&1'],
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).wait(timeout=10)
        t.until('the server copy on the host clipboard', lambda r: r == 'server-vnc-clipboard ü', 'clipboard-get', timeout=10)
        return 'host text reaches the server as ISO 8859-1 cut text; a server copy reaches the host clipboard'
    finally:
        t.ask('disconnect')
        t.ask('clipboard-focus off')


def session_menu(t):
    # MainWindow::sessionMenu on a connected VNC session: its items, then Share clipboard,
    # Disconnect (the tab stays), Reconnect (same tab, saved password) and Close tab.
    fresh_vnc()
    t.c.send('connect vnc-saved')
    connected = lambda r: r.startswith('vnc connected') and int(r.split()[3]) > 0
    t.until('desktop frames', connected, 'session-state')
    t.until('sharing from the connection\'s Clipboard', lambda r: r.startswith('true'), 'clipboard-state', timeout=10)

    def menu():
        t.c.send('menu session')
        return {item.split('|')[0]: item.split('|')[3] for item in t.ask('menu-dump').split(';')[1:] if item.split('|')[0]}

    def pick(name):
        t.c.send(f'menu-pick {name}')

    items = menu()
    assert items['actionTabDisconnect'] == 'ei' and items['actionSessionClipboard'] == 'ecx' and items['actionTabSmartSize'] == 'ecx', items
    pick('actionSessionClipboard')
    t.until('sharing off', lambda r: r.startswith('false'), 'clipboard-state', timeout=5)
    menu()
    pick('actionTabDisconnect')
    t.until('the session ended', lambda r: not r.startswith('vnc connected'), 'session-state', timeout=10)
    assert t.ask('sessions').startswith('1'), 'Disconnect must keep the tab'
    assert menu()['actionTabDisconnect'] == 'i', 'Disconnect stays disabled for an ended session'
    t.c.send('close-popups')
    fresh_vnc()
    menu()
    pick('actionTabReconnect')
    t.until('reconnected in the same tab', connected, 'session-state', timeout=20)
    assert t.ask('sessions').startswith('1'), 'Reconnect must reuse the tab'
    # Rename tab: a trimmed, non-empty name becomes the tab's title; an empty one is ignored.
    menu()
    pick('actionTabRename')
    t.until('the Rename tab input', lambda r: 'QInputDialog|Rename tab' in r, 'windows', timeout=5)
    t.c.send('rename-text   renamed tab  ')
    t.c.send('dialog-accept')
    t.until('the new title', lambda r: r.endswith('|renamed tab'), 'sessions', timeout=5)
    menu()
    pick('actionTabRename')
    t.c.send('rename-text   ')
    t.c.send('dialog-accept')
    time.sleep(0.3)
    assert t.ask('sessions').endswith('|renamed tab'), 'an empty name must keep the title'
    menu()
    pick('actionTabClose')
    t.until('the tab closed', lambda r: r.startswith('0'), 'sessions', timeout=5)
    return 'items and enablement as Qt; Share clipboard toggles; Disconnect keeps the tab; Reconnect reuses it; Rename tab renames it; Close tab closes it'


def session_fullscreen(t):
    # MainWindow::fullscreenPane: the session leaves its panel for its own window (kept off
    # screen here) and keeps drawing there; the connection bar retracts once the pointer has
    # been away (1.5 s after entering), returns at the top edge, stays while pinned; Exit
    # fullscreen returns the tab, and the window's close button closes the session.
    fresh_vnc()
    t.c.send('connect vnc-saved')
    frames = lambda r: int(r.split()[3]) if r.startswith('vnc connected') else 0
    t.until('desktop frames', lambda r: frames(r) > 0, 'session-state')

    def state():
        reply = t.ask('fullscreen-state').split(';')
        if reply[0] == '0':
            return None
        caption, shown, pinned, y, focused, minimizing = reply[1].split('|')
        return {'caption': caption, 'shown': shown == 'true', 'pinned': pinned == 'true', 'y': float(y)}

    def enter():
        t.c.send('menu session')
        t.c.send('menu-pick actionTabFullscreen')
        t.until('the fullscreen window', lambda r: r.startswith('1;'), 'fullscreen-state', timeout=5)

    enter()
    assert state()['caption'] == 'VNC · vnc-saved', state()
    assert t.ask('sessions').startswith('0 -'), 'the tab must leave its panel'
    before = frames(t.ask('session-state'))
    t.until('frames drawn in the fullscreen window', lambda r: frames(r) > before, 'session-state', timeout=10)
    # Unpinned: away from the bar, it slides above the top edge (1.5 s after entering).
    t.c.send('fullscreen-pointer 560 300')
    t.until('the bar retracted', lambda r: '|false|false|-34|' in r, 'fullscreen-state', timeout=4)
    t.c.send('fullscreen-pointer 10 2')
    t.until('the bar revealed at the top edge', lambda r: '|true|false|0|' in r, 'fullscreen-state', timeout=2)
    t.c.send('fullscreen-pointer 560 40')
    time.sleep(1.5)
    assert state()['shown'], 'the bar stays while the pointer is within its reach'
    t.c.send('fullscreen-click pinFullscreenBar')
    t.c.send('fullscreen-pointer 560 300')
    time.sleep(1.5)
    assert state()['shown'] and state()['pinned'], 'a pinned bar stays'
    t.c.send('fullscreen-click pinFullscreenBar')
    t.c.send('fullscreen-click exitSessionFullscreen')
    t.until('the tab returned', lambda r: r == '1 0|VNC · vnc-saved', 'sessions', timeout=5)
    assert t.ask('fullscreen-state') == '0'
    assert frames(t.ask('session-state')) > 0, 'the session stays connected'
    # The window's close button closes the session (FullscreenWindow::closeEvent).
    enter()
    t.c.send('fullscreen-close-window')
    t.until('the session closed', lambda r: r.startswith('0 -'), 'sessions', timeout=5)
    assert t.ask('fullscreen-state') == '0'
    # Connect (with options) › Fullscreen opens the session straight into its window;
    # Close connection there ends it.
    fresh_vnc()
    t.c.send('select vnc-saved')
    t.c.send('action actionConnectFullscreen')
    t.until('opened fullscreen', lambda r: r.startswith('1;VNC · vnc-saved'), 'fullscreen-state', timeout=10)
    t.until('desktop frames there', lambda r: frames(r) > 0, 'session-state')
    t.c.send('fullscreen-click closeFullscreenConnection')
    t.until('the connection closed', lambda r: r.startswith('0 -'), 'sessions', timeout=5)
    assert t.ask('fullscreen-state') == '0'
    return ('the tab moves to its own window and back; the session draws there; the bar retracts, reveals, stays in reach '
            'and when pinned; closing the window closes the session; Connect in fullscreen opens there and Close connection ends it')


def vnc_smart_size(t):
    # SessionPane::setVncSmartSize: SmartSize (the profile default "aspect") resizes the
    # server desktop to the panel; turning it off restores the size the server started
    # with; on again follows the panel. Measured the same in the Qt app (896x546 / 1280x800).
    fresh_vnc()
    t.c.send('connect vnc-saved')
    size = lambda r: r.split()[2] if r.startswith('vnc connected') else ''
    t.until('the desktop resized to the panel', lambda r: size(r) not in ('', '1280x800'), 'session-state', timeout=20)
    fitted = size(t.ask('session-state'))

    def toggle():
        t.c.send('menu session')
        t.c.send('menu-pick actionTabSmartSize')

    toggle()
    t.until('the native size back', lambda r: size(r) == '1280x800', 'session-state', timeout=10)
    toggle()
    t.until('the panel size again', lambda r: size(r) == fitted, 'session-state', timeout=10)
    t.c.send('menu session')
    t.c.send('menu-pick actionTabClose')
    return f'SmartSize on: {fitted} (the panel); off: 1280x800 (the server\'s own); on again: {fitted}'


def rdp_capture(t):
    # Mouse capture (DesktopView::setPointerCaptured): the tab menu's Capture mouse locks the
    # pointer to the desktop; raw motion moves the remote pointer (relative input when the
    # server takes it, else a virtual absolute pointer); clicks land at the remote pointer;
    # Control+Option toggles it; the session ending releases it. Parity runs simulate the
    # capture (the user's pointer is never detached or hidden) and feed the motion.
    rdp_input()
    t.c.send('connect rdp-saved')
    t.until('desktop frames', lambda r: r.startswith('rdp connected') and int(r.split()[3]) > 0, 'session-state', timeout=40)
    time.sleep(2)
    rdp_input()
    t.c.send('menu session')
    items = {item.split('|')[0]: item.split('|')[3] for item in t.ask('menu-dump').split(';')[1:] if item.split('|')[0]}
    assert items.get('actionSessionCaptureMouse') == 'e', items
    t.c.send('menu-pick actionSessionCaptureMouse')
    t.until('captured', lambda r: r.startswith('captured'), 'capture-state', timeout=5)
    t.c.send('capture-motion 120 80')
    state = t.ask('capture-state').split()
    x, y = (int(v) for v in state[2].split(','))
    assert abs(x - 120) <= 2 and abs(y - 80) <= 2, f'remote pointer after 120,80 points of motion: {state}'
    t.c.send('capture-click')
    deadline = time.time() + 10
    log = ''
    while time.time() < deadline:
        log += rdp_input()
        clicks = [line.split() for line in log.splitlines() if line.split()[:1] in (['4'], ['ButtonPress'])]
        if clicks:
            break
        time.sleep(0.5)
    assert clicks and clicks[-1][2:4] == [str(x), str(y)], f'click at the captured pointer {x},{y}: {log!r}'
    t.c.send('capture-chord')
    t.until('Control+Option released it', lambda r: r.startswith('released'), 'capture-state', timeout=3)
    t.c.send('capture-chord')
    t.until('Control+Option captured again', lambda r: r.startswith('captured'), 'capture-state', timeout=3)
    t.ask('disconnect')
    t.until('the session end released it', lambda r: r.startswith('released') or r.startswith('ERR'), 'capture-state', timeout=10)
    return f'Capture mouse locks the pointer; {state[1]} motion moved the remote pointer to {x},{y} and the click landed there; Control+Option toggles; disconnect releases'


def rdp_idle(t):
    # IdleTimeout (Minutes to Idle): armed once connected, restarted by local input; on
    # expiry the session ends as "disconnected" with Qt's status text and notification.
    # The driver shortens the profile's minute to 3 s (IdleTimeout::configure's test interval).
    t.c.send('idle-interval 3000')
    try:
        t.connect('rdp-idle', SECRET)
        t.until('desktop frames', lambda r: r.startswith('rdp connected') and int(r.split()[3]) > 0, 'session-state', timeout=40)
        for _ in range(5):
            t.c.send('key-event k k')
            time.sleep(1)
        assert t.ask('session-state').startswith('rdp connected'), 'local input must keep the session'
        status = t.until('the idle disconnect', lambda r: 'Minutes to Idle' in r, 'session-status', timeout=10)
        assert status == 'Disconnected after 1 minute without input (Minutes to Idle). Use Reconnect or close this tab.', status
        notices = t.ask('notices').split('\x1f')
        wanted = 'Warning|RDP rdpfixture@127.0.0.1:33389 (rdp-idle): disconnected — Embedded RDP connected'
        assert wanted in notices, notices[-3:]
        assert t.ask('sessions').startswith('1'), 'the tab stays for Reconnect'
        return 'input kept it connected past the interval; idle, it disconnected with: ' + status
    finally:
        t.ask('idle-interval 0')
        t.ask('disconnect')


def rdp_keyboard(t):
    # GPUI key events through the window's dispatch to the desktop view's Qt key handling:
    # letters by Qt key code, Shift as its own key, a symbol with no key code as Unicode.
    rdp_input()
    t.c.send('connect rdp-saved')
    t.until('desktop frames', lambda r: r.startswith('rdp connected') and int(r.split()[3]) > 0, 'session-state', timeout=40)
    time.sleep(2)
    rdp_input()
    for step in ('key-event k k', 'key-event shift+k K', 'key-event @ @', 'key-event enter'):
        t.c.send(step)
    wanted = ['k', 'Shift_L', 'K', 'at', 'Return']
    # xrdp types Unicode '@' itself as Shift+2, so its own Shift press may come in between.
    def in_order(keys):
        it = iter(keys)
        return all(any(k == w for k in it) for w in wanted)
    deadline = time.time() + 10
    log = ''
    while time.time() < deadline:
        log += rdp_input()
        keys = [e[1] for e in (line.split() for line in log.splitlines()) if e and e[0] in ('2', 'KeyPress')]
        if in_order(keys):
            break
        time.sleep(0.5)
    assert in_order(keys), f'remote key presses: {keys!r}'
    return 'k, Shift+K, @ (Unicode) and Return arrive as the Qt app sends them: ' + ' '.join(wanted)


def fresh_rdp(features=False):
    """A new RDP fixture container (xrdp keeps the desktop session between logins). With
    `features`, its Tk app runs the clipboard fixture: F6 copies remote text, F8 pastes."""
    fixtures.recreate('cmremote-gpui-rdp')
    deadline = time.time() + 20
    while time.time() < deadline:
        try:
            socket.create_connection(('127.0.0.1', 33389), timeout=1).close()
            break
        except OSError:
            time.sleep(0.3)
    if features:
        subprocess.run(['docker', 'exec', 'cmremote-gpui-rdp', 'touch', '/tmp/rm-session-features'], check=True)


def rdp_file(path):
    return subprocess.run(['docker', 'exec', 'cmremote-gpui-rdp', 'sh', '-c', f'cat {path} 2>/dev/null'],
                          capture_output=True, text=True).stdout


def rdp_clipboard(t):
    # SessionClipboard over cliprdr, on the app's private clipboard, through the fixture's
    # clipboard mode (tests/rdp-fixture/session_features.py).
    fresh_rdp(features=True)
    try:
        # Focused from the start, as a desktop the user is looking at.
        t.c.send('clipboard-focus on')
        t.c.send('connect rdp-saved')
        t.until('desktop frames', lambda r: r.startswith('rdp connected') and int(r.split()[3]) > 0, 'session-state', timeout=40)
        t.until('sharing, owning the route', lambda r: r == 'true true', 'clipboard-state', timeout=10)
        deadline = time.time() + 20
        while time.time() < deadline and subprocess.run(['docker', 'exec', 'cmremote-gpui-rdp', 'test', '-f', '/tmp/rm-session-ready']).returncode:
            time.sleep(0.3)
        # Remote copy (F6) → host clipboard, newline and emoji intact. A copy made before the
        # clipboard channel is up is not offered again, so F6 is pressed until one arrives.
        wanted = 'server-session-clipboard\\nemoji: 😀'
        for _ in range(5):
            t.c.send('key f6')
            try:
                t.until('the remote copy on the host clipboard', lambda r: r == wanted, 'clipboard-get', timeout=4)
                break
            except AssertionError:
                continue
        assert t.ask('clipboard-get') == wanted, 'the remote copy never reached the host clipboard'
        # Host copy → remote paste (F8); the fixture answers by copying 'paste-verified'.
        t.c.send('clipboard-set host-session-clipboard\\nemoji: 😀')
        time.sleep(0.5)
        t.c.send('key f8')
        t.until('the host text pasted remotely', lambda r: r == 'paste-verified', 'clipboard-get', timeout=15)
        pasted = rdp_file('/tmp/rm-session-paste')
        assert pasted == 'host-session-clipboard\nemoji: 😀', f'remote paste: {pasted!r}'
        # Blurred, the session keeps the route (SessionClipboard::setFocused) but its worker
        # stops fetching: a remote copy no longer reaches the host clipboard.
        t.c.send('clipboard-focus off')
        time.sleep(0.3)
        t.c.send('key f7')
        time.sleep(1.5)
        held = t.ask('clipboard-get')
        assert held == 'paste-verified', f'a blurred session changed the host clipboard: {held!r}'
        return 'remote copy (newline, emoji) reaches the host clipboard; host text pastes remotely; a blurred session fetches nothing'
    finally:
        t.ask('disconnect')
        t.ask('clipboard-focus off')
        fresh_rdp()


def rdp_saved(t):
    t.c.send('connect rdp-saved')
    no_prompt(t)
    state = t.until('desktop frames', lambda r: r.startswith('rdp connected') and int(r.split()[3]) > 0, 'session-state', timeout=40)
    return 'the saved RDP password signs in with no prompt: ' + state


def vnc_certificate(t):
    # VeNCrypt X509 (VncWorker's certificate review): a certificate neither the system nor an
    # imported authority verifies waits on VncCertificateDialog. Cancel ends the attempt with
    # Qt's text; Connect once continues to the password prompt without saving anything;
    # Always trust pins the certificate in vnc-certificates.json, so the next connection
    # goes straight to the password prompt.
    fresh_vnc()
    pins = DATA / 'vnc-certificates.json'
    if pins.exists():
        pins.unlink()
    box = lambda r: any(w.startswith('QMessageBox|Unverified VNC server certificate|') for w in r.split(';'))

    def review():
        t.c.send('connect vnc-x509')
        t.until('the certificate review', box, 'windows', timeout=20)
        status = t.ask('session-status')
        assert status == 'VNC — review the server certificate', status

    def sign_in():
        t.until('password prompt after the TLS handshake', lambda r: r.startswith('vnc credentials'), 'session-state')
        t.accept(SECRET)
        t.until('desktop frames', lambda r: r.startswith('vnc connected') and int(r.split()[3]) > 0, 'session-state')
        t.c.send('disconnect')
        t.until('closed', lambda r: r.startswith('0'), 'sessions', timeout=10)

    review()
    t.c.send('click vncTrustCancel')
    status = t.until('the rejection', lambda r: 'not trusted' in r, 'session-status', timeout=10)
    assert status == 'The VNC server certificate was not trusted, so the connection was canceled.', status
    assert t.ask('sessions').startswith('1'), 'the tab stays for Reconnect'
    t.c.send('disconnect')
    t.until('closed', lambda r: r.startswith('0'), 'sessions', timeout=10)
    review()
    t.c.send('click vncTrustOnce')
    sign_in()
    assert not pins.exists(), 'Connect once saved the certificate'
    review()
    t.c.send('click vncTrustAlways')
    sign_in()
    saved = json.loads(pins.read_text())
    servers = [(s['host'], s['port']) for s in saved['servers']]
    assert saved['version'] == 1 and servers == [('127.0.0.1', 35905)], servers
    assert pins.stat().st_mode & 0o777 == 0o600, oct(pins.stat().st_mode)
    t.c.send('connect vnc-x509')
    sign_in()
    assert not box(t.ask('windows')), 'the pinned certificate was reviewed again'
    return 'X509Vnc: review on an unverified certificate; Cancel fails with Qt\'s text; Connect once signs in unsaved; ' \
           'Always trust pins it (vnc-certificates.json, 0600) and the next connection skips the review'


def rdp_gateway(t):
    # RdpWorker::credentialsRequired: FreeRDP asks for the gateway's missing credentials after
    # the TLS handshake with it (a local TLS server stands in for the RD Gateway). The prompt
    # is the credentials dialog without the clipboard option ("RDP gateway 127.0.0.1:PORT",
    # 200 x 212). Cancel fails the connection, then the worker reports "disconnected" as Qt's
    # does; an answer lets FreeRDP continue to the gateway's HTTP exchange.
    gateway = OUT / 'gateway'
    gateway.mkdir(parents=True, exist_ok=True)
    key, certificate = gateway / 'key.pem', gateway / 'cert.pem'
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=localhost', '-days', '1',
                    '-keyout', str(key), '-out', str(certificate)], check=True, capture_output=True)
    server = subprocess.Popen(['openssl', 's_server', '-quiet', '-www', '-accept', f'127.0.0.1:{GATEWAY_PORT}', '-cert', str(certificate), '-key', str(key)],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    prompt = lambda r: any(w.startswith('QDialog|RDP session credentials|') and w.endswith(',200,212') for w in r.split(';'))
    try:
        time.sleep(0.5)
        t.connect('rdp-gateway', SECRET)
        t.until('the gateway prompt', prompt, 'windows', timeout=20)
        assert t.ask('session-status') == 'RDP — connecting', t.ask('session-status')
        t.c.send('dialog-cancel')
        t.until('disconnected after the failure', lambda r: r == 'RDP disconnected', 'session-status', timeout=10)
        notices = [n for n in t.ask('notices').split('\x1f') if '(rdp-gateway)' in n][-2:]
        wanted = ['Error|RDP rdpfixture@127.0.0.1:33389 (rdp-gateway): failed — RDP connection failed: The connection was canceled. (ERRCONNECT_CONNECT_CANCELLED)',
                  'Warning|RDP rdpfixture@127.0.0.1:33389 (rdp-gateway): disconnected — RDP disconnected']
        assert notices == wanted, notices
        t.c.send('disconnect')
        t.until('closed', lambda r: r.startswith('0'), 'sessions', timeout=10)
        t.connect('rdp-gateway', SECRET)
        t.until('the gateway prompt again', prompt, 'windows', timeout=20)
        t.c.send(f'dialog-password {SECRET}')
        t.until('the prompt closed', lambda r: not prompt(r), 'windows', timeout=5)
        time.sleep(2)
        state = t.ask('session-state')
        assert state.startswith('rdp connecting'), f'the answer must let FreeRDP continue: {state}'
        return 'the gateway prompt (no clipboard option) appears after the gateway\'s TLS handshake; Cancel fails then disconnects with Qt\'s texts; an answer continues'
    finally:
        t.ask('disconnect')
        server.terminate()
        server.wait(timeout=5)


def relaunch(t, xml):
    """Restarts the app on another connection file."""
    try:
        t.c.send('quit')
    except Exception:
        pass
    time.sleep(1.0)
    (DATA / 'confCons.xml').write_text(xml)
    t.c = launch()


def file_unlock(t):
    # A connection file with its own master (the fixture secret, set by the Qt app's
    # ConnectionXml::changeMaster): opening it asks for the password; Cancel leaves it locked.
    # Connecting a saved-password connection asks again; a wrong password counts an attempt,
    # the right one unlocks and the saved password signs in. Lock passwords locks it again.
    bound = (DATA / 'confCons.xml').read_text()
    protected = OUT / 'protected.xml'
    driver = ROOT / 'build/macos/app/qt_parity_driver.app/Contents/MacOS/qt_parity_driver'
    subprocess.run([str(driver), '--change-master', str(DATA / 'confCons.xml'), str(protected), str(SECRET)], check=True)
    unlock = lambda r: any(w.startswith('QDialog|Unlock connection file — confCons.xml|') for w in r.split(';'))
    relaunch(t, protected.read_text())
    try:
        t.until('the unlock prompt when opened', unlock, 'windows', timeout=5)
        assert any('(locked; enter the file password to use saved passwords)' in n for n in t.ask('notices').split('\x1f'))
        t.c.send('dialog-cancel')
        t.until('the prompt closed', lambda r: not unlock(r), 'windows', timeout=5)
        t.c.send('connect ssh-saved')
        t.until('the unlock prompt on connect', unlock, 'windows', timeout=5)
        assert t.ask('sessions').startswith('0'), 'a session opened while locked'
        t.c.send(f'dialog-password {WRONG}')
        time.sleep(0.5)
        assert unlock(t.ask('windows')), 'a wrong password must ask again'
        t.c.send(f'dialog-password {SECRET}')
        t.until('shell prompt with the saved password', lambda r: 'owned-ssh>' in r, 'session-text')
        notices = t.ask('notices').split('\x1f')
        assert any(n.startswith('Information|Unlocked ') and n.endswith('; it stays unlocked until you lock or close it.') for n in notices), notices[-3:]
        t.c.send('disconnect')
        t.until('closed', lambda r: r.startswith('0'), 'sessions', timeout=10)
        t.c.send('action actionLockPasswords')
        assert any(n.endswith('; saved passwords need the file password again.') for n in t.ask('notices').split('\x1f'))
        t.c.send('connect ssh-saved')
        t.until('the unlock prompt after locking', unlock, 'windows', timeout=5)
        t.c.send('dialog-cancel')
        no_prompt(t)
        assert t.ask('sessions').startswith('0'), 'Cancel still connected'
    finally:
        relaunch(t, bound)
    return 'a protected file asks when opened; connect asks again; a wrong password retries, the right one unlocks and signs in; Lock asks again'


def review_passwords(t):
    # A native file (mRemoteNG's, no CMRemote bindings): its saved passwords are used only
    # after "Review imported passwords"; Cancel ends the attempt, Yes connects with them.
    import re
    bound = (DATA / 'confCons.xml').read_text()
    native = re.sub(r' Rm(FileId|FormatVersion|CredentialBindings)="[^"]*"', '', bound)
    relaunch(t, native)
    try:
        box = lambda r: any(w.startswith('QMessageBox|Review imported passwords|') for w in r.split(';'))
        t.c.send('connect ssh-saved')
        t.until('the review box', box, 'windows', timeout=5)
        assert t.ask('sessions').split()[0] == '0', 'a session opened before the review'
        t.c.send('message-button Cancel')
        t.until('the box closed', lambda r: not box(r), 'windows', timeout=5)
        no_prompt(t)
        assert t.ask('sessions').split()[0] == '0', 'Cancel still connected'
        t.c.send('connect ssh-saved')
        t.until('the review box again', box, 'windows', timeout=5)
        t.c.send('message-button Yes')
        no_prompt(t)
        t.until('shell prompt', lambda r: 'owned-ssh>' in r, 'session-text')
        t.c.send('disconnect')
    finally:
        relaunch(t, bound)
    return 'a native file asks to review its passwords: Cancel connects nothing, Yes signs in with the saved password'


TESTS = [ssh_password, ssh_key, ssh_resize, ssh_wrong_password, ssh_unreachable, vnc, vnc_wrong_password, vnc_cancel, notifications,
         rdp, rdp_wrong_password, tabs, tree_menu, folder_connect, ssh_saved, vnc_saved, rdp_saved, review_passwords,
         server_cursors, rdp_clipboard, vnc_clipboard, session_menu, rdp_keyboard,
         session_fullscreen, vnc_smart_size, rdp_capture, rdp_idle, vnc_certificate, rdp_gateway, file_unlock]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--only', action='append', default=[])
    args = parser.parse_args()
    reset()
    control = launch()
    t = Check(control)
    results = {}
    try:
        for test in TESTS:
            if args.only and test.__name__ not in args.only:
                continue
            started = time.time()
            try:
                detail = test(t)
                results[test.__name__] = {'pass': True, 'detail': detail}
            except Exception as error:  # record and continue
                results[test.__name__] = {'pass': False, 'detail': str(error)}
            results[test.__name__]['seconds'] = round(time.time() - started, 2)
            # Each test leaves no session behind.
            while not t.ask('sessions').startswith('0'):
                t.ask('disconnect')
            mark = 'pass' if results[test.__name__]['pass'] else 'FAIL'
            print(f'{mark}  {test.__name__:20} {results[test.__name__]["seconds"]:6.2f}s  {results[test.__name__]["detail"]}', flush=True)
    finally:
        try:
            control.send('quit')
        except Exception:
            pass
    (OUT / 'report.json').write_text(json.dumps(results, indent=1))
    failed = [n for n, r in results.items() if not r['pass']]
    print('PASS' if not failed else 'FAIL ' + ', '.join(failed))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
