#!/usr/bin/env python3
"""Verify pinned artifacts and header contracts without installing dependencies."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import tarfile
import ssl
import subprocess
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
API = {
    'include/freerdp/freerdp.h': ['freerdp_context_new', 'freerdp_context_free', 'freerdp_connect',
        'freerdp_get_event_handles', 'freerdp_check_event_handles', 'freerdp_abort_connect_context',
        'freerdp_disconnect', 'freerdp_reconnect', 'VerifyCertificateEx', 'VerifyChangedCertificateEx'],
    'include/freerdp/input.h': ['freerdp_input_send_keyboard_event_ex', 'freerdp_input_send_unicode_keyboard_event',
        'freerdp_input_send_mouse_event'],
    'include/freerdp/client/cliprdr.h': ['CliprdrClientContext', 'MonitorReady', 'ClientCapabilities',
        'ServerFormatList', 'ClientFormatList', 'ClientFormatDataRequest', 'ServerFormatDataResponse',
        'ServerFormatDataRequest', 'ClientFormatDataResponse'],
    'include/freerdp/client/disp.h': ['DispClientContext', 'DisplayControlCaps', 'SendMonitorLayout'],
    'include/freerdp/gdi/gdi.h': ['gdi_init', 'gdi_resize', 'gdi_free', 'primary_buffer', 'stride'],
    'include/freerdp/update.h': ['BeginPaint', 'EndPaint', 'DesktopResize'],
    'include/freerdp/client.h': ['freerdp_client_load_channels'],
}

PERFORMANCE_API = {
    'sdl3': {
        'include/SDL3/SDL_render.h': ['SDL_UpdateTexture', 'SDL_RenderPresent', 'SDL_RenderReadPixels'],
        'LICENSE.txt': ['This notice may not be removed or altered from any source distribution.'],
    },
    'sdl3_ttf': {
        'CMakeLists.txt': ['set(SDL_REQUIRED_VERSION 3.2.6)', 'find_package(Freetype REQUIRED)',
                          'SDLTTF_HARFBUZZ', 'SDLTTF_PLUTOSVG', 'SDLTTF_VENDORED'],
        'LICENSE.txt': ['This notice may not be removed or altered from any source distribution.'],
    },
    'freetype_comparator': {
        'CMakeLists.txt': ['FT_DISABLE_ZLIB', 'FT_DISABLE_PNG', 'FT_DISABLE_BZIP2',
                          'FT_DISABLE_HARFBUZZ', 'FT_DISABLE_BROTLI'],
        'docs/FTL.TXT': ['The FreeType Project LICENSE', 'Redistribution'],
    },
    'openh264': {
        'codec/api/wels/codec_api.h': ['WelsCreateDecoder', 'WelsCreateSVCEncoder', 'WelsDestroyDecoder'],
        'codec/api/wels/codec_ver.h': ['OPENH264_MAJOR', 'OPENH264_MINOR'],
        'LICENSE': ['Redistribution and use in source and binary forms', 'Copyright (c) 2013, Cisco Systems'],
    },
}


def verify_performance_api(sources):
    for key, files in PERFORMANCE_API.items():
        for path, symbols in files.items():
            text = sources.get(key, {}).get(path)
            if text is None or any(symbol not in text for symbol in symbols):
                raise ValueError(key + ': missing source API or license contract in ' + path)


SSH_API = {
    'libghostty-vt': {
        'LICENSE': ['MIT License', 'Mitchell Hashimoto, Ghostty contributors'],
        'LIB_VERSION': ['1.1.0'],
        'include/ghostty/vt/terminal.h': ['ghostty_terminal_vt_write(', 'ghostty_terminal_resize(',
            'ghostty_terminal_grid_ref_track(', 'GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES',
            'GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT', 'GHOSTTY_TERMINAL_OPT_WRITE_PTY',
            # Remote clipboard reads stay off because the callback is never registered.
            'Set to NULL (the default) to ignore OSC 52 read requests'],
        'include/ghostty/vt/key/encoder.h': ['ghostty_key_encoder_encode(', 'ghostty_key_encoder_set_from_terminal('],
        'include/ghostty/vt/mouse/encoder.h': ['ghostty_mouse_encoder_encode(', 'GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL'],
    },
    'russh': {
        'Cargo.toml': ['version = "0.65.4"', 'license = "Apache-2.0"', 'rust-version = "1.89"'],
        'src/client/mod.rs': ['fn check_server_key', 'async { Ok(false) }',
            'pub async fn connect_stream', 'pub async fn authenticate_password',
            'pub async fn authenticate_publickey', 'pub async fn disconnect'],
        'src/client/encrypted.rs': ['self.common.auth_method = None;'],
        'src/channels/mod.rs': ['pub async fn request_pty', 'pub async fn request_shell',
            'pub async fn window_change', 'pub async fn data'],
        'src/keys/mod.rs': ['pub use ssh_key', 'pub fn load_secret_key'],
    },
}


# Crates built from vendor/ instead of the registry, and the only files patched in each.
VENDORED_CRATES = {
    'psrp-rs': {'src/clixml/encode.rs', 'src/host.rs', 'src/runspace/pool.rs', 'src/transport.rs'},
    'winrm-rs': {'src/soap/envelope.rs'},
}


def verify_vendored(name, archived, directory):
    """The copy is the published archive, apart from marked patches and SOURCE-PROVENANCE."""
    if any(path.is_symlink() for path in directory.rglob('*')):
        raise ValueError(name + ': vendored copy contains a link')
    present = {str(path.relative_to(directory)): path for path in directory.rglob('*') if path.is_file() and path.name != '.DS_Store'}
    if set(present) != set(archived) | {'SOURCE-PROVENANCE'}:
        raise ValueError(name + ': vendored files differ from the archive')
    provenance = present['SOURCE-PROVENANCE'].read_text()
    for path, data in archived.items():
        copy = present[path].read_bytes()
        if path not in VENDORED_CRATES[name]:
            if copy != data:
                raise ValueError(name + ': unlisted change in ' + path)
        elif copy == data or b'CMRemote patch' not in copy or path not in provenance:
            raise ValueError(name + ': missing or unmarked patch in ' + path)


VNC_API = {
    'COPYING': ['GNU GENERAL PUBLIC LICENSE', 'Version 2, June 1991'],
    'include/rfb/rfbclient.h': ['GetCredentialProc', 'rfbCredentialTypeX509', 'rfbCredentialTypeUser',
        'MallocFrameBufferProc', 'GotFrameBufferUpdateProc', 'FinishedFrameBufferUpdateProc', 'GotCursorShapeProc',
        'GotXCutTextProc', 'InitialiseRFBConnection', 'SetFormatAndEncodings', 'HandleRFBServerMessage',
        'SendKeyEvent', 'SendPointerEvent', 'SendClientCutText', 'SendExtDesktopSize', 'rfbClientCleanup',
        'ReadFromRFBServer', 'WriteToRFBServer'],
    'src/libvncclient/rfbclient.c': ['HandleARDAuth', 'rfbHandleAuthResult'],
    'src/libvncclient/tls_openssl.c': ['HandleVeNCryptAuth', 'X509_VERIFY_PARAM_set1_host', 'SSL_CTX_load_verify_locations'],
}


def verify_vnc_api(files):
    for path, symbols in VNC_API.items():
        text = files.get(path)
        if text is None or any(symbol not in text for symbol in symbols):
            raise ValueError('libvncclient: missing VNC API or license contract in ' + path)


def verify_ssh_api(sources):
    for key, files in SSH_API.items():
        for path, symbols in files.items():
            text = sources.get(key, {}).get(path)
            if text is None or any(symbol not in text for symbol in symbols):
                raise ValueError(key + ': missing SSH API or license contract in ' + path)


def cache_dir(platform):
    if platform not in ('macos', 'linux'):
        raise ValueError('platform must be macos or linux')
    return ROOT / '.dev' / platform / 'downloads'


def verify_bytes(data, expected):
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError('SHA-256 mismatch')


def download(url):
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme != 'https' or not parsed.hostname or parsed.username or parsed.password:
        raise ValueError('artifact URL must use HTTPS without credentials')
    request = urllib.request.Request(url, headers={'User-Agent': 'RemoteManager/0.1'})
    try:
        with urllib.request.urlopen(request, timeout=180) as response:
            if urllib.parse.urlsplit(response.geturl()).scheme != 'https':
                raise ValueError('artifact redirected outside HTTPS')
            return response.read()
    except urllib.error.URLError as error:
        # Apple's older Python TLS cannot negotiate with some hosts.
        if (not isinstance(error.reason, ssl.SSLError)
                or isinstance(error.reason, ssl.SSLCertVerificationError)
                or 'TLSV1_ALERT_PROTOCOL_VERSION' not in str(error.reason)):
            raise
        result = subprocess.run(['curl', '--fail', '--silent', '--show-error',
                                 '--proto', '=https', '--max-time', '180',
                                 '--user-agent', 'RemoteManager/0.1', url],
                                capture_output=True, check=True, timeout=190)
        return result.stdout


def fetch(artifact, cache):
    path = cache / artifact['file']
    if Path(artifact['file']).name != artifact['file'] or path.is_symlink():
        raise ValueError('artifact path must be a non-symlink basename')
    if not path.exists():
        data = download(artifact['url'])
        verify_bytes(data, artifact['sha256'])
        path.write_bytes(data)
    verify_bytes(path.read_bytes(), artifact['sha256'])
    return path


def verify_api(sources):
    for file, symbols in API.items():
        text = sources[file]
        for symbol in symbols:
            if symbol not in text:
                raise ValueError(file + ': missing ' + symbol)


def audit(cache, lock):
    with tarfile.open(cache / lock['artifacts']['freerdp']['file']) as archive:
        prefix = 'freerdp-' + lock['versions']['freerdp'] + '/'
        verify_api({file: archive.extractfile(prefix + file).read().decode() for file in API})
    for platform, arch in [('macos', 'clang_64'), ('linux-arm64', 'linux_gcc_arm64'), ('linux-amd64', 'linux_gcc_64')]:
        host = {'macos': 'mac_x64', 'linux-arm64': 'linux_arm64', 'linux-amd64': 'linux_x64'}[platform]
        tree = ET.parse(cache / lock['artifacts']['qt-metadata-' + platform]['file'])
        package = next(p for p in tree.findall('PackageUpdate') if p.findtext('Name') == 'qt.qt6.6120.' + arch)
        assert 'qtbase-' in package.findtext('DownloadableArchives')
        assert package.findtext('Version').startswith(lock['versions']['qt'] + '-')
        if platform == 'macos':
            assert 'Universal' in package.findtext('Description')
        assert host in lock['artifacts']['qt-metadata-' + platform]['url']
    assert lock['versions']['cxx'] == '1.0.202'
    with tarfile.open(cache / lock['artifacts']['cxx']['file']) as archive:
        manifest = archive.extractfile('cxx-1.0.202/Cargo.toml').read().decode()
        assert 'rust-version = "1.88"' in manifest
    assert tuple(map(int, lock['versions']['rust'].split('.'))) >= (1, 88, 0)
    roots = {'sdl3': 'SDL3-', 'sdl3_ttf': 'SDL3_ttf-', 'freetype_comparator': 'freetype-', 'openh264': 'openh264-'}
    sources = {}
    for key, files in PERFORMANCE_API.items():
        with tarfile.open(cache / lock['artifacts'][key]['file']) as archive:
            prefix = roots[key] + lock['versions'][key] + '/'
            sources[key] = {path: archive.extractfile(prefix + path).read().decode() for path in files}
    verify_performance_api(sources)
    sources = {}
    for key, files in SSH_API.items():
        with tarfile.open(cache / lock['artifacts'][key]['file']) as archive:
            prefix = key + '-' + lock['versions'][key] + '/'
            sources[key] = {path: archive.extractfile(prefix + path).read().decode() for path in files}
    verify_ssh_api(sources)
    for name in VENDORED_CRATES:
        with tarfile.open(cache / lock['artifacts'][name]['file']) as archive:
            prefix = name + '-' + lock['versions'][name] + '/'
            verify_vendored(name, {member.name[len(prefix):]: archive.extractfile(member).read() for member in archive.getmembers() if member.isfile()},
                            ROOT / 'vendor' / name)
    with tarfile.open(cache / lock['artifacts']['libvncclient']['file']) as archive:
        prefix = 'libvncserver-LibVNCServer-' + lock['versions']['libvncclient'] + '/'
        verify_vnc_api({path: archive.extractfile(prefix + path).read().decode() for path in VNC_API})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--platform', choices=['macos', 'linux'], required=True)
    parser.add_argument('--fetch', action='store_true')
    parser.add_argument('--offline', action='store_true')
    args = parser.parse_args()
    before = dict(os.environ)
    cache = cache_dir(args.platform)
    cache.mkdir(parents=True, exist_ok=True)
    lock = json.loads((ROOT / 'dependencies.lock.json').read_text())
    required = ['freerdp', 'libvncclient', 'cxx', 'cxx-build', 'rust-manifest'] + list(PERFORMANCE_API) + list(SSH_API) + list(VENDORED_CRATES) + ['libghostty-vt-deps']
    required += [key for key in lock['artifacts'] if key.startswith('rust-notice-')]
    required += ['qt-metadata-' + p for p in ('macos', 'linux-arm64', 'linux-amd64')]
    for key in required:
        a = lock['artifacts'][key]
        if args.fetch:
            fetch(a, cache)
        else:
            verify_bytes((cache / a['file']).read_bytes(), a['sha256'])
    audit(cache, lock)
    assert before == dict(os.environ)
    print('PASS: pinned source checksums, FreeRDP/russh/libghostty-vt/LibVNCClient APIs, vendored WinRM crates, license artifacts, minimal Qt packages, cxx toolchain, containment')


if __name__ == '__main__':
    main()
