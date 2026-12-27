"""Writes THIRD_PARTY_LICENSES.txt: every crate that ends up in the Windows program, with its license text."""
import json, subprocess, pathlib, collections
root = pathlib.Path(__file__).resolve().parents[2]
if not (root / 'Cargo.toml').exists(): root = pathlib.Path.cwd()
target = 'x86_64-pc-windows-gnu'
tree = subprocess.run(['cargo', 'tree', '--offline', '-p', 'vc-app', '-e', 'normal', '--target', target, '--prefix', 'none', '-f', '{p}'], cwd=root, capture_output=True, text=True, check=True).stdout
used = {tuple(l.split()[:2]) for l in tree.splitlines() if l.strip()}
meta = json.loads(subprocess.run(['cargo', 'metadata', '--offline', '--format-version', '1', '--filter-platform', target], cwd=root, capture_output=True, text=True, check=True).stdout)
texts, missing = collections.OrderedDict(), []
for p in sorted(meta['packages'], key=lambda p: p['name']):
    if (p['name'], 'v' + p['version']) not in used or not p['source']: continue
    d = pathlib.Path(p['manifest_path']).parent
    files = sorted(f for f in d.iterdir() if f.is_file() and f.name.lower().startswith(('license', 'licence', 'copying', 'unlicense', 'notice', 'copyright')))
    if not files: missing.append(f"{p['name']} {p['version']}: {p['license']} ({p['repository']})")
    for f in files:
        texts.setdefault(f.read_text(errors='replace').strip(), []).append(f"{p['name']} {p['version']} ({p['license']})")
out = ['SVCraft contains the following open source libraries, under their own licenses.\n']
for text, who in texts.items(): out.append('=' * 100 + '\n' + '\n'.join(sorted(set(who))) + '\n' + '-' * 100 + '\n' + text + '\n')
if missing: out.append('=' * 100 + '\nThese name their license but do not ship its text:\n' + '\n'.join(missing) + '\n')
(root / 'THIRD_PARTY_LICENSES.txt').write_text('\n'.join(out))
print(len(texts), 'texts,', len(missing), 'without text:', missing)
