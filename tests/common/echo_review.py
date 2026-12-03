#!/usr/bin/env python3
import json
import pathlib
import sys

args = sys.argv[1:]
if args == ["exec", "--help"]:
    print("--ignore-user-config --sandbox --ephemeral --skip-git-repo-check --config "
          "--output-schema --output-last-message --model")
    sys.exit(0)
if args == ["login", "status"]:
    print("Logged in using ChatGPT")
    sys.exit(0)
if args == ["--version"]:
    print("codex-cli fixture")
    sys.exit(0)
payload = json.loads(sys.stdin.read().split('Input JSON:\n', 1)[1])
cues = [{'cue_id': c['cue_id'], 'text': c['source_text']} for c in payload['cues']]
pathlib.Path(sys.argv[sys.argv.index('--output-last-message')+1]).write_text(json.dumps({'cues': cues, 'issues': []}))
