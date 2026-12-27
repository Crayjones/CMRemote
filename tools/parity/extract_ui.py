#!/usr/bin/env python3
"""Extracts the Qt Designer inventory (actions, menus, toolbars, widgets) and the
palette/stylesheet tokens from the Qt sources into JSON.

The GPUI port reads the generated files instead of re-typing strings, so menu
text, icons, shortcuts and enabled state cannot drift from the Qt reference.

  python3 tools/parity/extract_ui.py            # writes docs/gpui-migration/*.json
  python3 tools/parity/extract_ui.py --check    # fails if the committed JSON is stale
"""
import argparse
import json
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / 'docs/gpui-migration'
UI = ROOT / 'app/ui'

# Shortcuts assigned in C++ rather than in the forms (MainWindowTree.cpp, LocalShortcuts.h).
CODE_SHORTCUTS = {
    'actionTreeConnect': 'Ctrl+Shift+C', 'actionTreeDuplicate': 'Ctrl+D', 'actionTreeRename': 'F2',
    'actionTreeDelete': 'Delete', 'actionMoveUp': 'Ctrl+Up', 'actionMoveDown': 'Ctrl+Down',
    'actionOptions': 'Preferences (Cmd+, on macOS; Ctrl+, elsewhere)',
}


def text(element):
    return ''.join(element.itertext()).strip()


def props(element):
    result = {}
    for prop in element.findall('property'):
        name = prop.get('name')
        child = next(iter(prop), None)
        if child is None:
            continue
        if child.tag == 'iconset':
            normal = child.find('normaloff')
            result[name] = (normal.text if normal is not None else child.text or '').strip()
        elif child.tag in ('rect', 'size'):
            result[name] = {c.tag: int(c.text) for c in child}
        elif child.tag == 'font':
            result[name] = {c.tag: c.text for c in child}
        elif child.tag == 'bool':
            result[name] = child.text == 'true'
        elif child.tag == 'number':
            result[name] = int(child.text)
        else:
            result[name] = text(prop)
    return result


def widget_tree(element):
    node = {'class': element.get('class') or element.tag, 'name': element.get('name', '')}
    p = props(element)
    if p:
        node['properties'] = p
    attributes = {a.get('name'): text(a) for a in element.findall('attribute')}
    if attributes:
        node['attributes'] = attributes
    actions = [a.get('name') for a in element.findall('addaction')]
    if actions:
        node['actions'] = actions
    children = []
    for child in element:
        if child.tag in ('widget', 'layout', 'spacer'):
            children.append(widget_tree(child))
        elif child.tag == 'item':
            for grandchild in child:
                if grandchild.tag in ('widget', 'layout', 'spacer'):
                    children.append(widget_tree(grandchild))
            item_props = props(child)
            if item_props.get('text'):
                children.append({'class': 'item', 'properties': item_props,
                                 'children': [widget_tree(i) for i in child.findall('item')]})
    if children:
        node['children'] = children
    return node


def forms():
    result = {}
    for path in sorted(UI.glob('*.ui')):
        root = ET.parse(path).getroot()
        top = root.find('widget')
        if top is None:
            continue
        actions = {}
        for action in root.iter('action'):
            p = props(action)
            entry = {k: v for k, v in p.items() if k in ('text', 'shortcut', 'icon', 'checkable', 'checked', 'enabled', 'toolTip', 'statusTip')}
            if action.get('name') in CODE_SHORTCUTS and 'shortcut' not in entry:
                entry['shortcut'] = CODE_SHORTCUTS[action.get('name')]
                entry['shortcutSource'] = 'code'
            actions[action.get('name')] = entry
        result[path.name] = {'root': widget_tree(top), 'actions': actions}
    return result


def palettes():
    source = (ROOT / 'app/Appearance.cpp').read_text()
    light, dark = source.split('// Visual Studio Dark', 1)
    def parse(block):
        roles = {}
        for match in re.finditer(r'set\(QPalette::(\w+),\s*(?:"(#[0-9a-fA-F]{6})"|Qt::(\w+))\)', block):
            role, hexa, named = match.groups()
            roles[role] = hexa.lower() if hexa else {'white': '#ffffff', 'black': '#000000'}[named]
        disabled = re.search(r'QPalette::Disabled, role, QColor\("(#[0-9a-fA-F]{6})"\)', block)
        if disabled:
            roles['DisabledText'] = disabled.group(1).lower()
        base = re.search(r'QPalette::Disabled, QPalette::Base, QColor\("(#[0-9a-fA-F]{6})"\)', block)
        if base:
            roles['DisabledBase'] = base.group(1).lower()
        return roles
    return {'light': parse(light), 'dark': parse(dark)}


def stylesheet_rules():
    qss = (UI / 'theme.qss').read_text()
    qss = re.sub(r'/\*.*?\*/', '', qss, flags=re.S)
    rules = []
    for selector, body in re.findall(r'([^{}]+)\{([^}]*)\}', qss):
        declarations = {}
        for declaration in body.split(';'):
            if ':' in declaration:
                key, value = declaration.split(':', 1)
                declarations[key.strip()] = value.strip()
        rules.append({'selector': ' '.join(selector.split()), 'declarations': declarations})
    return rules


def outputs():
    return {
        'ui-inventory.json': forms(),
        'qt-palette.json': palettes(),
        'qt-stylesheet.json': stylesheet_rules(),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--check', action='store_true')
    args = parser.parse_args()
    stale = []
    for name, data in outputs().items():
        encoded = json.dumps(data, indent=1, ensure_ascii=False, sort_keys=True) + '\n'
        path = OUT / name
        if args.check:
            if not path.is_file() or path.read_text() != encoded:
                stale.append(name)
        else:
            OUT.mkdir(parents=True, exist_ok=True)
            path.write_text(encoded)
    if stale:
        sys.exit('stale: ' + ', '.join(stale) + ' (run tools/parity/extract_ui.py)')


if __name__ == '__main__':
    main()
