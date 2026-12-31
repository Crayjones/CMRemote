#!/usr/bin/env python3
"""Set the CMRemote release version. CMakeLists.txt is the single source; the app,
installers and About dialog all read it. Used by the GitHub release workflow."""
import argparse
from pathlib import Path
import re
import sys
sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
DOWNLOAD = re.compile(r'(/releases/download/v)\d+\.\d+\.\d+(/CMRemote-)\d+\.\d+\.\d+(-[A-Za-z0-9_.-]+)')
PATTERN = re.compile(r'(project\(RemoteManager VERSION )(\d+\.\d+\.\d+)( )')


def current(root=ROOT):
    match = PATTERN.search((root / 'CMakeLists.txt').read_text())
    if not match: raise SystemExit('CMakeLists.txt has no project version')
    return match.group(2)


def parse(version):
    version = version.strip().removeprefix('v')
    if not re.fullmatch(r'(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)', version):
        raise SystemExit('Version must look like 1.2.3: ' + version)
    return version


def set_version(version, root=ROOT):
    version = parse(version)
    path = root / 'CMakeLists.txt'
    text = path.read_text()
    if tuple(map(int, version.split('.'))) < tuple(map(int, current(root).split('.'))):
        raise SystemExit('Version ' + version + ' is older than ' + current(root))
    path.write_text(PATTERN.sub(lambda m: m.group(1) + version + m.group(3), text, count=1))
    return version


def set_download_links(assets, root=ROOT):
    """Point README downloads at the current version, only for files that release published."""
    version, path = current(root), root / 'README.md'
    def link(match):
        if not (assets / ('CMRemote-' + version + match.group(3))).is_file(): return match.group(0)
        return match.group(1) + version + match.group(2) + version + match.group(3)
    path.write_text(DOWNLOAD.sub(link, path.read_text()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('version', nargs='?', help='New version, e.g. 0.2.0 (omit to print the current one)')
    parser.add_argument('--readme-assets', type=Path, metavar='DIR', help='Update README download links to the current version for the release files in DIR')
    args = parser.parse_args()
    if args.readme_assets: set_download_links(args.readme_assets)
    print(set_version(args.version) if args.version else current())


if __name__ == '__main__':
    main()
