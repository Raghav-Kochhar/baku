"""Run both pinned upstream suites verbatim against native glTF import and export."""
from collections import Counter
import json
import os
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
BLENDER_REV = '19b49268ac05cb5f3acdecb16927c0342a6836f8'
ADDON_REV = '726240f2320052a006d0f2b8736889855b920f8a'


def checkout(key, rev):
    path = Path(os.environ[key]).resolve()
    head = subprocess.check_output(['git', '-C', path, 'rev-parse', 'HEAD'], text=True).strip()
    if head != rev:
        raise SystemExit(f'{path}: expected {rev}, got {head}')
    subprocess.run(['git', '-C', path, 'diff', '--quiet', 'HEAD', '--', 'tests'], check=True)
    return path / 'tests'


def main():
    blender_tests = checkout('BLENDER_SRC', BLENDER_REV)
    tests = checkout('GLTF_BLENDER_IO', ADDON_REV)
    dest = Path(sys.argv[1]).resolve()
    dest.mkdir(parents=True, exist_ok=False)
    env = dict(os.environ, BA_GLTF_HOOK=str(HERE / 'hook.py'),
               PATH=f"{HERE}{os.pathsep}{os.environ['PATH']}", OUT_PREFIX=str(dest / 'addon'))
    for var in ['BLENDER', 'BA_GLTF_WRITER']:
        env[var] = str(Path(env[var]).resolve(strict=True))
    env.pop('BLENDER_TEST_UPDATE', None)
    env['PYTHONDONTWRITEBYTECODE'] = '1'
    totals = Counter()
    inventory = {}

    def count(name, found, passed, failed):
        if found != passed + failed or found == 0:
            raise SystemExit(f'{name}: incomplete run; see {dest}')
        print(f'{name}: found {found}, passed {passed}, failed {failed}', flush=True)
        inventory[name] = dict(found=found, ported=found, passed=passed, failed=failed)
        totals.update(inventory[name])

    # Mocha's test.js dynamically enumerates scenes, roundtrips and both output
    # formats. Keep its validator, pixel tests, epsilon and skip rules intact.
    with (dest / 'mocha.json').open('w') as report:
        result = subprocess.run(['node', 'node_modules/mocha/bin/mocha.js', '--reporter', 'json'],
                                cwd=tests, env=env, stdout=report)
    mocha = json.loads((dest / 'mocha.json').read_text())
    stats = mocha['stats']
    if stats['tests'] != 614 or bool(result.returncode) != bool(stats['failures']):
        raise SystemExit('Unexpected Mocha inventory or exit status')
    count('Khronos', stats['tests'], stats['passes'], stats['failures'])
    for failure in mocha['failures']:
        print('FAIL', failure['fullTitle'])

    for kind, expected in [('export', 23), ('roundtrip', 12), ('import', 9)]:
        # The import report inspects the scene created by Baku, not the stock importer.
        data = blender_tests / 'files' / 'io_tests' / 'gltf' / kind
        script = blender_tests / 'python' / f'io_gltf_{kind}_test.py'
        log = dest / f'{kind}.log'
        with log.open('w') as out:
            result = subprocess.run([HERE / 'blender', '--python', script, '--',
                                     '--testdir', data, '--outdir', dest / kind],
                                    env=env, stdout=out, stderr=subprocess.STDOUT)
        text = log.read_text(errors='replace')
        match = re.search(r'(\d+) input files tested, (\d+) passed', text)
        if not match or int(match[1]) != expected or bool(result.returncode) != (int(match[2]) != expected):
            raise SystemExit(f'Incomplete Blender suite: {log}')
        count('Blender ' + kind, expected, int(match[2]), expected - int(match[2]))
        for case in re.findall(r'^FAILED ([^\s(]+)$', text, re.M):
            print('FAIL', case)
    inventory['total'] = totals
    (dest / 'summary.json').write_text(json.dumps(inventory, indent=2) + '\n')
    print('Total: {found} found, {ported} ported, {passed} passed, {failed} failed'.format(**totals))
    return int(bool(totals['failed']))


if __name__ == '__main__':
    sys.exit(main())
