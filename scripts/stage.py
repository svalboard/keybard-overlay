"""Stage the files the app embeds: the Keybard web build, Keybard Paranoid, the app's own
pages and build.json. Run after building Keybard, before building the app.

    python scripts/stage.py --keybard <keybard checkout> [--tag v4.7] [--test]

The Keybard checkout must hold `dist/` (npm run build:svalboard) and
`dist-paranoid/keybard-paranoid.html` (npm run build:paranoid).
"""
import argparse
import hashlib
import json
import re
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DIST = ROOT / 'dist'


def base_path_problem(index_html):
    """Why a web build can't be served from the Overlay's root, or None. Git Bash rewrites
    VITE_BASE_PATH=/ into its own folder (/Program Files/Git/), which leaves the overlay blank."""
    scripts = re.findall(r'<script[^>]*\ssrc="([^"]+)"', index_html)
    if not scripts or any(not s.startswith('/assets/') for s in scripts):
        return f'index.html loads {scripts}, not /assets/: build Keybard with npm run build:svalboard (in Git Bash, also MSYS_NO_PATHCONV=1)'
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--keybard', type=Path, required=True)
    parser.add_argument('--tag', help='release tag (v4.7, x4.7); omit for a development build')
    parser.add_argument('--test', action='store_true', help='mark as a test build')
    args = parser.parse_args()
    web = args.keybard / 'dist'
    paranoid = args.keybard / 'dist-paranoid' / 'keybard-paranoid.html'
    if not (web / 'index.html').exists(): raise SystemExit(f'No web build in {web}')
    problem = base_path_problem((web / 'index.html').read_text(encoding='utf-8'))
    if problem: raise SystemExit(problem)
    if not paranoid.exists(): raise SystemExit(f'No Keybard Paranoid build at {paranoid}')
    if args.tag and not re.fullmatch(r'[vx]\d+(\.\d+){0,2}', args.tag): raise SystemExit(f'{args.tag} is not a release tag')
    try:
        commit = subprocess.run(['git', 'rev-parse', '--short=7', 'HEAD'], cwd=args.keybard, capture_output=True, text=True, check=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        commit = None
    if DIST.exists(): shutil.rmtree(DIST)
    shutil.copytree(web, DIST / 'web', ignore=shutil.ignore_patterns('*.zip'))
    (DIST / 'web-paranoid').mkdir()
    shutil.copyfile(paranoid, DIST / 'web-paranoid' / 'index.html')
    digest = hashlib.sha256(paranoid.read_bytes()).hexdigest()
    (DIST / 'web-paranoid' / 'SHA256SUMS.txt').write_text(f'{digest}  index.html\n', encoding='utf-8', newline='\n')
    shutil.copytree(ROOT / 'ui', DIST / 'ui')
    build = {'version': args.tag or 'dev', 'keybardCommit': commit, 'testBuild': bool(args.test)}
    (DIST / 'build.json').write_text(json.dumps(build), encoding='utf-8')
    size = sum(p.stat().st_size for p in DIST.rglob('*') if p.is_file())
    print(f'Staged {DIST} ({size / 1e6:.1f} MB): {build}')


if __name__ == '__main__': main()
