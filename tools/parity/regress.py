#!/usr/bin/env python3
"""Visual regression gate for the GPUI port (Phase 5).

One command builds the parity app, captures every scenario offscreen (no focus
is taken), compares each capture with the committed Qt references and fails
when any scenario falls below its recorded floor:

  .dev/parity-venv/bin/python tools/parity/regress.py            # build, capture, compare, gate
  .dev/parity-venv/bin/python tools/parity/regress.py --no-build --no-capture   # re-gate existing captures
  .dev/parity-venv/bin/python tools/parity/regress.py --update-baseline         # accept current results

Floors live in tools/parity/baseline.json: per scenario, the accepted `exact`
and `near` shares and SSIM. A run fails if a metric drops more than the slack
(default 0.02 percentage points of pixels, 0.0005 SSIM), if a capture is
missing or changes size, or if a capture activated an app (`active`, focus
stealing). Results go to build/parity/regress/: report.json, summary.md and the
compare.py heat maps.

Exit status: 0 pass, 1 regression, 2 tooling failure.
"""
import argparse
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PY = sys.executable
REFERENCE = ROOT / 'docs/gpui-migration/reference/qt'
CAPTURES = ROOT / 'build/parity/captures/gpui'
OUT = ROOT / 'build/parity/regress'
BASELINE = ROOT / 'tools/parity/baseline.json'
SLACK_PIXELS = 0.0002
SLACK_SSIM = 0.0005


def run(command, **kwargs):
    print('$', ' '.join(str(c) for c in command), flush=True)
    result = subprocess.run(command, cwd=ROOT, **kwargs)
    if result.returncode != 0:
        print(f'tooling failure: {command[0]} exited {result.returncode}', file=sys.stderr)
        sys.exit(2)
    return result


def gate(report, baseline):
    """Rows of (scenario, status, detail) and whether every scenario passed."""
    rows, ok = [], True
    for name in sorted(set(report) | set(baseline)):
        metrics, floor = report.get(name), baseline.get(name)
        if metrics is None or metrics.get('missing'):
            rows.append((name, 'FAIL', 'no GPUI capture'))
            ok = False
            continue
        if floor is None:
            rows.append((name, 'NEW', f'exact {metrics["exact"]:.2%}, no baseline yet'))
            continue
        problems = []
        if not metrics['size_match']:
            problems.append('size differs from the reference')
        if metrics.get('activation_mismatch'):
            problems.append('a capture activated an app')
        for key, slack in (('exact', SLACK_PIXELS), ('near', SLACK_PIXELS), ('ssim', SLACK_SSIM)):
            if metrics[key] < floor[key] - slack:
                problems.append(f'{key} {metrics[key]:.4%} < floor {floor[key]:.4%}' if key != 'ssim' else f'ssim {metrics[key]:.4f} < {floor[key]:.4f}')
        status = 'FAIL' if problems else 'pass'
        ok = ok and not problems
        rows.append((name, status, '; '.join(problems) or f'exact {metrics["exact"]:.2%} near {metrics["near"]:.2%} ssim {metrics["ssim"]:.4f}'))
    return rows, ok


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--no-build', action='store_true')
    parser.add_argument('--no-capture', action='store_true')
    parser.add_argument('--only', action='append', default=[])
    parser.add_argument('--update-baseline', action='store_true')
    args = parser.parse_args()
    only = [arg for name in args.only for arg in ('--only', name)]
    if not args.no_build:
        run(['gpui/cargo.sh', 'build', '-p', 'cmremote-gpui', '--features', 'parity'])
        run(['gpui/bundle.sh', 'debug'], stdout=subprocess.DEVNULL)
    if not args.no_capture:
        run([PY, 'tools/parity/capture.py', 'gpui', *only])
    run([PY, 'tools/parity/compare.py', '--ref', str(REFERENCE), '--cand', str(CAPTURES), '--out', str(OUT), *only])
    report = json.loads((OUT / 'report.json').read_text())
    baseline = json.loads(BASELINE.read_text()) if BASELINE.exists() else {}
    if args.update_baseline:
        for name, metrics in report.items():
            if not metrics.get('missing'):
                baseline[name] = {k: round(metrics[k], 6) for k in ('exact', 'near', 'ssim')}
        BASELINE.write_text(json.dumps(baseline, indent=1, sort_keys=True) + '\n')
        print(f'baseline updated: {len(baseline)} scenarios')
    if args.only:
        baseline = {k: v for k, v in baseline.items() if k in args.only}
    rows, ok = gate(report, baseline)
    lines = ['| Scenario | Result | Detail |', '|---|---|---|'] + [f'| {n} | {s} | {d} |' for n, s, d in rows]
    (OUT / 'summary.md').write_text('\n'.join(lines) + '\n')
    width = max(len(n) for n, _, _ in rows)
    for name, status, detail in rows:
        print(f'{status:4}  {name:{width}}  {detail}')
    print('PASS' if ok else 'REGRESSION', f'({sum(s == "pass" for _, s, _ in rows)}/{len(rows)} scenarios at or above their floors)')
    return 0 if ok else 1


if __name__ == '__main__':
    sys.exit(main())
