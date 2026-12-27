#!/usr/bin/env python3
"""Pixel-level comparison of GPUI captures against Qt references.

For every scenario present in both capture directories it writes:
  <out>/<scenario>-diff.png      reference | candidate | heat map (red = differs)
  <out>/<scenario>-overlay.png   50/50 blend, for spotting offsets
and a report.json with per-scenario metrics:

  exact        share of pixels that are bit-identical (RGB)
  near         share within a tolerance of 8/255 per channel (antialiasing-level)
  mae          mean absolute error, 0–255
  ssim         structural similarity (Gaussian window, grayscale), 1.0 = identical
  size_match   whether both captures have the same pixel size (sizes are padded otherwise)
  regions      bounding boxes (points) of the largest differing areas, to direct fixes

Masks from the scenario metadata (wall-clock text) are excluded from every metric.
When the candidate was rendered offscreen (GPUI `capture`, no native window chrome),
CHROME_MASKS also exclude the traffic lights and the four rounded window corners.

  .dev/parity-venv/bin/python tools/parity/compare.py [--ref build/parity/captures/qt]
      [--cand build/parity/captures/gpui] [--out build/parity/compare] [--only NAME]
  .dev/parity-venv/bin/python tools/parity/compare.py --self-test
"""
import argparse
import json
import sys
from pathlib import Path

import cv2
import numpy as np

ROOT = Path(__file__).resolve().parents[2]
TOLERANCE = 8
# Native chrome missing from offscreen renders, in points: traffic lights (x 8/31/54,
# y 8, 16 px, plus their shadow) and the 12 px rounded corners of a macOS window.
TRAFFIC_LIGHTS = [0, 0, 76, 31]
CORNER = 12


def chrome_masks(size):
    w, h = size
    return [TRAFFIC_LIGHTS, [0, 0, CORNER, CORNER], [w - CORNER, 0, CORNER, CORNER],
            [0, h - CORNER, CORNER, CORNER], [w - CORNER, h - CORNER, CORNER, CORNER]]


def load(path):
    image = cv2.imread(str(path), cv2.IMREAD_UNCHANGED)
    if image is None:
        raise FileNotFoundError(path)
    if image.shape[2] == 4:  # flatten transparent corners onto white, like a screenshot would
        alpha = image[:, :, 3:4].astype(np.float32) / 255
        image = (image[:, :, :3] * alpha + 255 * (1 - alpha)).astype(np.uint8)
    return image


def pad(a, b):
    h, w = max(a.shape[0], b.shape[0]), max(a.shape[1], b.shape[1])
    def grow(x):
        out = np.full((h, w, 3), 255, np.uint8)
        out[:x.shape[0], :x.shape[1]] = x
        return out
    return grow(a), grow(b)


def ssim(a, b, mask):
    a = cv2.cvtColor(a, cv2.COLOR_BGR2GRAY).astype(np.float64)
    b = cv2.cvtColor(b, cv2.COLOR_BGR2GRAY).astype(np.float64)
    c1, c2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
    blur = lambda x: cv2.GaussianBlur(x, (11, 11), 1.5)
    mu_a, mu_b = blur(a), blur(b)
    sigma_a, sigma_b = blur(a * a) - mu_a ** 2, blur(b * b) - mu_b ** 2
    sigma_ab = blur(a * b) - mu_a * mu_b
    index = ((2 * mu_a * mu_b + c1) * (2 * sigma_ab + c2)) / ((mu_a ** 2 + mu_b ** 2 + c1) * (sigma_a + sigma_b + c2))
    return float(index[mask].mean()) if mask.any() else 1.0


def compare(reference, candidate, masks, scale):
    size_match = reference.shape == candidate.shape
    a, b = pad(reference, candidate)
    valid = np.ones(a.shape[:2], bool)
    for x, y, w, h in masks:
        valid[int(y * scale):int((y + h) * scale), int(x * scale):int((x + w) * scale)] = False
    delta = np.abs(a.astype(np.int16) - b.astype(np.int16)).max(axis=2)
    differs = (delta > 0) & valid
    beyond = (delta > TOLERANCE) & valid
    count = valid.sum()
    # Largest differing regions, in points, for directing fixes.
    blobs = cv2.dilate(beyond.astype(np.uint8), np.ones((9, 9), np.uint8))
    contours, _ = cv2.findContours(blobs, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
    regions = sorted((cv2.boundingRect(c) for c in contours), key=lambda r: -r[2] * r[3])[:12]
    metrics = {
        'exact': float(1 - differs.sum() / count),
        'near': float(1 - beyond.sum() / count),
        'mae': float(delta[valid].mean()),
        'ssim': ssim(a, b, valid),
        'size_match': size_match,
        'reference_size': list(reference.shape[1::-1]),
        'candidate_size': list(candidate.shape[1::-1]),
        'regions': [[round(v / scale) for v in r] for r in regions],
    }
    heat = cv2.cvtColor(cv2.cvtColor(a, cv2.COLOR_BGR2GRAY), cv2.COLOR_GRAY2BGR) // 3 + 170
    heat[beyond] = (0, 0, 255)
    heat[differs & ~beyond] = (0, 165, 255)
    heat[~valid] = (200, 200, 200)
    for x, y, w, h in regions:
        cv2.rectangle(heat, (x, y), (x + w, y + h), (255, 0, 0), 2)
    gap = np.full((a.shape[0], 16, 3), 128, np.uint8)
    triptych = np.hstack([a, gap, b, gap, heat])
    overlay = cv2.addWeighted(a, 0.5, b, 0.5, 0)
    return metrics, triptych, overlay


def self_test():
    rng = np.random.default_rng(1)
    image = rng.integers(0, 255, (60, 80, 3), np.uint8)
    metrics, _, _ = compare(image, image.copy(), [], 1)
    assert metrics['exact'] == 1 and metrics['ssim'] > 0.999, metrics
    changed = image.copy(); changed[10:20, 10:20] = 0
    metrics, _, _ = compare(image, changed, [], 1)
    assert metrics['exact'] < 1 and metrics['regions'], metrics
    metrics, _, _ = compare(image, changed, [[10, 10, 10, 10]], 1)
    assert metrics['exact'] == 1, metrics  # masked away
    print('self-test ok')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--ref', default=str(ROOT / 'build/parity/captures/qt'))
    parser.add_argument('--cand', default=str(ROOT / 'build/parity/captures/gpui'))
    parser.add_argument('--out', default=str(ROOT / 'build/parity/compare'))
    parser.add_argument('--only', action='append', default=[])
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    ref, cand, out = Path(args.ref), Path(args.cand), Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    report = {}
    for meta_path in sorted(ref.glob('*.json')):
        if meta_path.name == 'index.json':
            continue
        name = meta_path.stem
        if args.only and name not in args.only:
            continue
        if not (cand / f'{name}.png').exists():
            report[name] = {'missing': True}
            continue
        meta = json.loads(meta_path.read_text())
        cand_meta = json.loads((cand / f'{name}.json').read_text()) if (cand / f'{name}.json').exists() else {}
        masks = list(meta.get('masks', []))
        if cand_meta.get('offscreen'):
            masks += chrome_masks(meta.get('size', [1129, 603]))
        metrics, triptych, overlay = compare(load(ref / f'{name}.png'), load(cand / f'{name}.png'), masks, meta['scale'])
        metrics['activation_mismatch'] = bool(meta.get('active')) != bool(cand_meta.get('active'))
        cv2.imwrite(str(out / f'{name}-diff.png'), triptych)
        cv2.imwrite(str(out / f'{name}-overlay.png'), overlay)
        report[name] = metrics
        flag = ('' if metrics['size_match'] else '  SIZE MISMATCH') + ('  ACTIVATION DIFFERS' if metrics['activation_mismatch'] else '')
        print(f'{name:32} exact {metrics["exact"]:7.2%}  near {metrics["near"]:7.2%}  ssim {metrics["ssim"]:.4f}  mae {metrics["mae"]:5.2f}{flag}')
    (out / 'report.json').write_text(json.dumps(report, indent=1, sort_keys=True))
    missing = [n for n, m in report.items() if m.get('missing')]
    if missing:
        print('missing candidate captures:', ', '.join(missing))


if __name__ == '__main__':
    sys.exit(main())
