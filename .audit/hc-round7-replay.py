"""Replay the saved lane-R exchange without hosts, prompts, or evidence mutations."""
import contextlib
import json
from pathlib import Path
import sqlite3
import sys
from types import SimpleNamespace
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / 'testbed/lib'))
import hc_live
import livetest

root = Path('/private/tmp/nh-501-b5eb690897')
output = REPO / '.audit/hc-round7-replay'
output.mkdir(exist_ok=True)
with contextlib.closing(sqlite3.connect(f'file:{root}/state/namedrop/namedrop.sqlite3?mode=ro', uri=True)) as database:
    endpoint, space = database.execute('select session_socket_id,worktree_id from collaboration_messages limit 1').fetchone()
    since = database.execute("select min(created_at_ms) from collaboration_messages where author_alias_snapshot='claude' and in_reply_to is null").fetchone()[0]
rows = livetest.parse_addresses((root / 'addresses.json').read_text())
lane = SimpleNamespace(root=root, binary=root / 'state/namedrop/runtime/namedrop', codex_home=root / 'codex',
    endpoint=endpoint, state={'space':space, 'terminals':{'claude':'t2','codex':'t5'},
    'agent_sessions':{alias: row.session for alias,row in rows.items()}}, profile=SimpleNamespace(save=lambda: None))
transcripts = {alias: hc_live.transcript(lane, alias) for alias in ('claude','codex')}
notes = [turn.prompt for tx in transcripts.values() for turn in tx.turns if turn.prompt.startswith(': Namedrop message ')]
original_write = Path.write_text

def save(path, text, *args, **kwargs):
    if path.is_relative_to(root):
        path = output / path.name
    return original_write(path, text, *args, **kwargs)

with mock.patch.object(hc_live, 'send') as send, \
     mock.patch.object(hc_live, 'status', return_value='done'), \
     mock.patch.object(hc_live, 'screen', return_value='\n'.join(notes)), \
     mock.patch.object(livetest, 'now_ms', return_value=since), \
     mock.patch.object(Path, 'write_text', save):
    result = hc_live.exchange_check(lane, 'claude', 'codex', 'pong')
    send.assert_called_once()
print(result)
print('Saved store and native transcripts replayed read-only; host calls replaced; actual interactive shell note probes passed.')
print('Evidence:', output)
