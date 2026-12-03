#!/usr/bin/env python3
import sys, json, pathlib
payload = json.loads(sys.stdin.read().split('Input JSON:\n', 1)[1])
cues = [{'cue_id': c['cue_id'], 'text': c['source_text']} for c in payload['cues']]
pathlib.Path(sys.argv[sys.argv.index('--output-last-message')+1]).write_text(json.dumps({'cues': cues, 'issues': []}))
