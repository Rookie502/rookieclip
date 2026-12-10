import hashlib
import json
import os
from pathlib import Path
import sys

verify_draft = sys.argv[2] == 'draft'
files = {path.name: path for path in Path(sys.argv[1]).iterdir() if path.is_file()}
release = json.load(sys.stdin)
assert release['tagName'] == os.environ['RELEASE_TAG'], release['tagName']
assert release['targetCommitish'] == os.environ['RELEASE_SHA'], release['targetCommitish']
assert release['isPrerelease'] and release['isDraft'] is verify_draft
assert '仍要打开' in release['body'] and 'RookieClip.app' in release['body']
assert {asset['name'] for asset in release['assets']} == set(files)
for asset in release['assets']:
    path = files[asset['name']]
    assert asset['size'] == path.stat().st_size, path.name
    with path.open('rb') as stream:
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    assert asset['digest'] == f'sha256:{digest}', (path.name, asset['digest'])
print(f"{len(files)} release assets verified at {release['url']}")
