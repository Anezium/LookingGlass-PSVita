#!/usr/bin/env python3
"""Check the PS Vita LiveArea assets in vita/sce_sys/ and optionally inside a VPK.

Validates dimensions, 8-bit indexed palette (<= 256 colours), file size (< 420 KiB),
UTF-8 CRLF template XML, and exact member bytes when --vpk is provided.
"""
import argparse
from io import BytesIO
from pathlib import Path
import xml.etree.ElementTree as ET
import zipfile

import PIL
from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / 'vita'
IMAGES = {'sce_sys/icon0.png': (128, 128),
          'sce_sys/livearea/contents/bg.png': (840, 500),
          'sce_sys/livearea/contents/startup.png': (280, 158)}
TEMPLATE = 'sce_sys/livearea/contents/template.xml'


def check(vpk=None):
    expected = set(IMAGES) | {TEMPLATE}
    actual = {str(p.relative_to(ASSETS)) for p in ASSETS.rglob('*') if p.is_file()}
    if actual != expected:
        raise ValueError(f'Unexpected static files: {actual ^ expected}')
    for relative, size in IMAGES.items():
        data = (ASSETS / relative).read_bytes()
        with Image.open(BytesIO(data)) as im:
            if im.format != 'PNG' or im.mode != 'P' or im.size != size:
                raise ValueError(f'Invalid LiveArea image: {relative}')
            im.load()
            colors = im.getcolors(maxcolors=256)
            if colors is None or len(colors) > 256 or len(data) > 420 * 1024:
                raise ValueError(f'Palette or size exceeds LiveArea bound: {relative}')
    xml = (ASSETS / TEMPLATE).read_bytes()
    other = xml.replace(b'\r\n', b'')
    if len(xml) > 32 * 1024 or b'\n' in other or b'\r' in other:
        raise ValueError('Template must be UTF-8 CRLF and below 32 KiB')
    tree = ET.fromstring(xml.decode('utf-8'))
    if tree.tag != 'livearea' or tree.attrib != {'style': 'psmobile', 'format-ver': '01.00', 'content-rev': '1'}:
        raise ValueError('Unexpected LiveArea template')
    if (tree.findtext('livearea-background/image') != 'bg.png' or
            tree.findtext('gate/startup-image') != 'startup.png'):
        raise ValueError('Template image reference mismatch')
    if vpk:
        with zipfile.ZipFile(vpk) as archive:
            names = archive.namelist()
            required = expected | {'eboot.bin', 'sce_sys/param.sfo'}
            if not required <= set(names) or len(names) != len(set(names)):
                raise ValueError('VPK has missing or duplicate required members')
            for relative in expected:
                if archive.read(relative) != (ASSETS / relative).read_bytes():
                    raise ValueError(f'VPK asset differs: {relative}')
    print('PASS LiveArea images, palette, dimensions, XML' + (' and actual VPK member bytes' if vpk else '') +
          f' (Pillow {PIL.__version__})')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--vpk', type=Path)
    args = parser.parse_args()
    check(args.vpk)


if __name__ == '__main__':
    main()
