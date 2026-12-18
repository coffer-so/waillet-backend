"""Generate a deterministic private search index from the locked public Coffer SDK."""
import json
import sys
from pathlib import Path
here = Path(__file__).resolve().parent
sdk = Path(sys.argv[1])
assert json.loads((sdk / 'package.json').read_text())['version'] == '2.2.0'
with (here / 'coffer.jsonl').open('w') as stream:
    for source in sorted((sdk / 'src/idl').glob('*.json')):
        data = json.loads(source.read_text())
        for group in ('instructions', 'errors', 'events', 'types'):
            for item in data.get(group, []):
                line = dict(program=data['metadata']['name'], address=data['address'], group=group, **item)
                print(json.dumps(line, separators=(',', ':')), file=stream)
