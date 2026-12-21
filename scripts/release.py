"""Build the Windows release of Keybard Overlay for a release tag, and its update feed.

    python scripts/release.py --tag v4.7 --keybard <keybard checkout> --out <folder>

The Keybard checkout must already hold its builds (npm run build:svalboard and
npm run build:paranoid). The tag sets everything:

- the app's version, as a semantic version the updater can compare: v4.7 is 4.7.0 and
  x4.7 is 4.7.0-x, so the full release counts as newer than its prerelease;
- the channel: `v` tags are Stable, `x` tags are Unstable, each with its own feed file;
- the installers: NSIS for both; MSI for Stable only (MSI versions can't carry `-x`).

Signing:
- Updates are signed with the updater key (TAURI_SIGNING_PRIVATE_KEY, or
  TAURI_SIGNING_PRIVATE_KEY_PATH, and TAURI_SIGNING_PRIVATE_KEY_PASSWORD). Without one,
  pass --no-updater: installers are built, but no feed.
- Authenticode is scripts/sign.ps1, which signs when a certificate is configured in the
  environment and otherwise leaves the files unsigned (see docs/signing.md).

Nothing is uploaded or published; the files land in --out for a person or the release
workflow to attach.
"""
import argparse
import datetime
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PLATFORM = 'windows-x86_64'


def run(command, **kwargs):
    print('>', ' '.join(str(c) for c in command), flush=True)
    return subprocess.run(command, cwd=ROOT, check=True, **kwargs)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--tag', required=True, help='release tag: v4.7 (Stable) or x4.7 (Unstable)')
    parser.add_argument('--keybard', type=Path, help='Keybard checkout with its builds')
    parser.add_argument('--staged', action='store_true', help="reuse the web build already in dist/ (only the app's own pages and build.json are refreshed)")
    parser.add_argument('--out', type=Path, required=True, help='folder for the installers and feed')
    parser.add_argument('--download-base', help='where the installers will be downloaded from (default: the GitHub release of the tag)')
    parser.add_argument('--notes', default='', help='one line for the feed')
    parser.add_argument('--test', action='store_true', help='mark as a test build')
    parser.add_argument('--no-updater', action='store_true', help='build without update files (no updater key)')
    args = parser.parse_args()

    version, channel = subprocess.run(['cargo', 'run', '-q', '-p', 'keybard-overlay-core', '--example', 'semver', '--', args.tag],
                                      cwd=ROOT, check=True, capture_output=True, text=True).stdout.split()
    if args.staged:
        dist = ROOT / 'dist'
        if not (dist / 'web' / 'index.html').exists(): raise SystemExit('Nothing staged in dist/: run with --keybard')
        build = json.loads((dist / 'build.json').read_text(encoding='utf-8'))
        build.update(version=args.tag, testBuild=bool(args.test))
        (dist / 'build.json').write_text(json.dumps(build), encoding='utf-8')
        shutil.rmtree(dist / 'ui', ignore_errors=True)
        shutil.copytree(ROOT / 'ui', dist / 'ui')
    else:
        if not args.keybard: raise SystemExit('Give --keybard, or --staged to reuse dist/')
        stage = [sys.executable, str(ROOT / 'scripts' / 'stage.py'), '--keybard', str(args.keybard), '--tag', args.tag]
        run(stage + (['--test'] if args.test else []))

    env = dict(os.environ)
    key_path = env.pop('TAURI_SIGNING_PRIVATE_KEY_PATH', None)
    if key_path and not env.get('TAURI_SIGNING_PRIVATE_KEY'):
        env['TAURI_SIGNING_PRIVATE_KEY'] = Path(key_path).read_text(encoding='utf-8').strip()
        env.setdefault('TAURI_SIGNING_PRIVATE_KEY_PASSWORD', '')
    updater = not args.no_updater
    if updater and not env.get('TAURI_SIGNING_PRIVATE_KEY'):
        raise SystemExit('No updater key: set TAURI_SIGNING_PRIVATE_KEY_PATH, or pass --no-updater')
    bundles = 'nsis,msi' if channel == 'stable' else 'nsis'
    config = {'version': version, 'bundle': {'createUpdaterArtifacts': updater}}
    npx = shutil.which('npx') or 'npx'
    run([npx, 'tauri', 'build', '--bundles', bundles, '--config', json.dumps(config)], env=env)

    target = Path(env.get('CARGO_TARGET_DIR') or ROOT / 'target') / 'release'
    args.out.mkdir(parents=True, exist_ok=True)
    installer = next((target / 'bundle' / 'nsis').glob(f'*_{version}_x64-setup.exe'))
    files = [installer] + list((target / 'bundle' / 'msi').glob(f'*_{version.split("-")[0]}_x64_*.msi') if channel == 'stable' else [])
    for file in files: shutil.copyfile(file, args.out / file.name)
    # The program's symbols (line tables only), kept beside the installers but not in them: put
    # beside keybard-overlay.exe, they let the watchdog name this program's frames in overlay.log.
    symbols = args.out / 'symbols'
    symbols.mkdir(exist_ok=True)
    shutil.copyfile(target / 'keybard_overlay.pdb', symbols / 'keybard_overlay.pdb')
    if updater:
        signature = Path(str(installer) + '.sig').read_text(encoding='utf-8').strip()
        base = (args.download_base or f'https://github.com/svalboard/keybard/releases/download/{args.tag}').rstrip('/')
        entry = {'signature': signature, 'url': f'{base}/{installer.name.replace(" ", ".")}'}
        feed = {'version': version, 'tag': args.tag, 'notes': args.notes,
                'pub_date': datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ'),
                'platforms': {PLATFORM: entry, f'{PLATFORM}-nsis': entry}}
        (args.out / f'{channel}.json').write_text(json.dumps(feed, indent=2) + '\n', encoding='utf-8', newline='\n')
        shutil.copyfile(str(installer) + '.sig', args.out / (installer.name + '.sig'))
    sums = ''.join(f'{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n' for p in sorted(args.out.iterdir()) if p.is_file() and p.name != 'SHA256SUMS.txt')
    (args.out / 'SHA256SUMS.txt').write_text(sums, encoding='utf-8', newline='\n')
    print(f'\nKeybard Overlay {args.tag} ({version}, {channel}) in {args.out}:')
    for p in sorted(args.out.iterdir()):
        if p.is_file(): print(f'  {p.stat().st_size / 1e6:6.2f} MB  {p.name}')
    print(f'  symbols: {symbols / "keybard_overlay.pdb"} (not for upload; matches this build only)')


if __name__ == '__main__': main()
