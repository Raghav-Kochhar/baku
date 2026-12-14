"""Compare Blender's glTF operator with the native importer in the same process."""
import argparse
import json
import os
from pathlib import Path
import re
from statistics import median
import subprocess


def measure(source, empty):
    settings = source.with_suffix('.json')
    options = json.loads(settings.read_text()) if settings.exists() else {}
    # This is the upstream test driver's UI switch, not an operator keyword.
    options.pop('use_variants', None)
    requests = []
    for i in range(11):
        for oracle in (i % 2 == 0, i % 2 != 0):
            requests.append(json.dumps({'scene': str(empty), 'import': str(source),
                                        'options': options, 'oracle': oracle}))
    result = subprocess.run([os.environ['BA_GLTF_WRITER']], text=True,
                            input='\n'.join(requests) + '\n', capture_output=True)
    if result.returncode:
        raise RuntimeError(f'{source}: {result.stderr[-2000:]}')
    samples = re.findall(r'import (native|stock) ([\d.]+) ms', result.stderr)
    assert len(samples) == len(requests), result.stderr
    return [median(float(t) for kind, t in samples[2:] if kind == mode)
            for mode in ('native', 'stock')]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--roundtrips', action='store_true',
                        help='Also benchmark the twelve Blender roundtrip inputs.')
    args = parser.parse_args()
    directory = Path(os.environ['BLENDER_SRC']) / 'tests/files/io_tests'
    sources = sorted((directory / 'gltf/import').glob('*.gltf'))
    assert len(sources) == 9
    if args.roundtrips:
        sources += sorted((directory / 'gltf/roundtrip').rglob('*.gltf'))
        assert len(sources) == 21
    slower = []
    for source in sources:
        native, stock = measure(source, directory / 'empty.blend')
        print(f'{source.name}: native {native:.3f} ms, stock {stock:.3f} ms', flush=True)
        if native > stock:
            slower.append(source.name)
    print(f'Native no slower: {len(sources) - len(slower)}/{len(sources)}')
    if slower:
        raise SystemExit('Slower: ' + ', '.join(slower))


if __name__ == '__main__':
    main()
