import hashlib
import json
from pathlib import Path
import sys

verify_draft = sys.argv[2] == 'draft'
files = {path.name: path for path in Path(sys.argv[1]).iterdir() if path.is_file()}
release = json.load(sys.stdin)
assert release['tagName'] == 'v0.1.0-beta.2', release['tagName']
assert release['targetCommitish'] == '28f13c60a46e14a316e5d22e8f2967848a76a82f', release['targetCommitish']
assert release['isPrerelease'] and release['isDraft'] is verify_draft
assert '仍要打开' in release['body'] and 'RookieClip.pkg' in release['body']
assert {asset['name'] for asset in release['assets']} == set(files)
for asset in release['assets']:
    path = files[asset['name']]
    assert asset['size'] == path.stat().st_size, path.name
    with path.open('rb') as stream:
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    assert asset['digest'] == f'sha256:{digest}', (path.name, asset['digest'])
print(f"{len(files)} release assets verified at {release['url']}")
