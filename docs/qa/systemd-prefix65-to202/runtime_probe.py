#!/usr/bin/env python3
"""Synthetic runtime delivery component, NOT a complete target202 qualification.

Future authorized isolated guest integration (nothing runs on import):
1. Use the authentic frozen201 executable to migrate a COPY of schema65; seed
   benign completed/accepted parent/child records with its supported schema.
   Retain that process/fixture provenance separately. Never edit _migrations.
2. capture201 DB SNAPSHOT; run published202's migration-only command while all
   servers are stopped; compare202 DB SNAPSHOT. Both require --binding.
3. Start `provider PLAN LOG --port PORT` in the no-NIC guest. Launch the exact
   published candidate with ANTHROPIC_BASE_URL=http://127.0.0.1:PORT/v1/messages,
   a disposable API key and isolated config/home. Disable other integrations.
4. `--binding BINDING drive DB PLAN URL PID REPORT` against that reopened process.
   PLAN keys: spawning_parent, successor, child, prior_run, instruction, kickoff,
   result, call_id. Use unique synthetic marker strings, not real conversations.

Both live commands additionally REQUIRE --data-dir DIR --fixture-receipt
DIR/synthetic-fixture-receipt.json; provider also needs --database DIR/runtime.sqlite.
DIR must already be canonical, owned by guest root and mode0700. Its existing
mode0600 .phoenix-runtime-probe-isolated JSON must equal
{"format":"phoenix-disposable-synthetic-runtime-v1","receipt_sha256":"<receipt SHA256>"}.
The mode0600 receipt requires format=phoenix-synthetic-runtime-fixture-v1,
synthetic_fixture=true, exact absolute data_dir/database paths, plan_sha256
(SHA256 of json.dumps(plan, sort_keys=True).encode()), and genuine201 containing
binary_sha256, database_sha256 and nonempty evidence pointers. These assertions
must be supplied by the fixture/export owner; this program never creates them
and does not pretend their contents independently prove provenance. DB must be
mode0600 at DIR/runtime.sqlite. Log/report paths are fixed to DIR/provider.jsonl
and DIR/durable-db-acceptance.json, created exclusively mode0600. The historical
guest guard additionally requires real systemd/QEMU, its secure explicit guest
acknowledgement marker and no IPv4/IPv6 default routes.

The integration owner must export the genuine201 fixture and prove the candidate
migration/reopen; this component does not generate a source DB or forge a ledger.
The provider lists only claude-sonnet-4-6 by default (published RC39). A private
plan with catalog=current-main selects claude-sonnet-5-5 for both discovery and
exact inference checks. Use runtime_guest.py private-seed to render its SQL;
the RC39-bound journey/export does not become a private-main qualification.
Neither deterministic Messages profile qualifies GPT-6.2 Sol parallel Work.
Discovery does not make a removed model valid. Inference emits only
continue_subagent, submit_result, then a final text turn.
It never forwards requests. An unexpected request fails closed. Provider logs
contain complete SYNTHETIC prompts; never point this at a real user database.

Public HTTP cannot retry an originating assistant/tool identity. Chat retries
are not native-tool retries. Exact-origin crash/retry, foreign/scope/archive
runtime refusals and a zero-pending migration-only second pass remain separate
obligations. Consequently every report keeps successor_runtime_delivery false
as the FULL qualification flag. A component pass means durable_db_acceptance
only; it does not assert provider-final-response consumption or a full journey.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import importlib.util
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import sqlite3
import stat
import sys
import time
from urllib.parse import quote, urlsplit
from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

import binding


def require(value, message):
    if not value:
        raise RuntimeError(message)


def guest_guard():
    """Reuse the historical root/systemd/QEMU/acknowledgement/no-default-route guard."""
    here = Path(__file__).resolve().parent
    bundled = here / 'historical_guest_lifecycle.py'
    source = bundled if bundled.is_file() else here.parent / 'systemd-prefix65-to201/guest_lifecycle.py'
    spec = importlib.util.spec_from_file_location('runtime_probe_historical_guard', source)
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    module.guest_guard()


def private_file(path):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
            and stat.S_IMODE(info.st_mode) == 0o600, 'private regular 0600 file required: ' + str(path))


def disposable_fixture_guard(database, plan, data_dir, receipt):
    # This is a required caller-supplied assertion, not generated provenance.
    guest_guard()
    data_dir, database, receipt = map(Path, (data_dir, database, receipt))
    require(data_dir.is_absolute() and data_dir == data_dir.resolve(), 'canonical isolated data dir required')
    info = data_dir.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.geteuid()
            and stat.S_IMODE(info.st_mode) == 0o700, 'isolated data dir must be private 0700')
    require(database == data_dir / 'runtime.sqlite' and database == database.resolve(), 'unexpected database path')
    require(receipt == data_dir / 'synthetic-fixture-receipt.json', 'unexpected fixture receipt path')
    private_file(receipt)
    marker = data_dir / '.phoenix-runtime-probe-isolated'
    private_file(marker)
    assertion = json.loads(marker.read_text())
    require(assertion == {'format': 'phoenix-disposable-synthetic-runtime-v1',
                          'receipt_sha256': binding.digest(receipt)}, 'isolated data dir marker mismatch')
    proof = json.loads(receipt.read_text())
    require(proof.get('format') == 'phoenix-synthetic-runtime-fixture-v1'
            and proof.get('synthetic_fixture') is True and proof.get('data_dir') == str(data_dir)
            and proof.get('database') == str(database), 'explicit synthetic fixture receipt required')
    plan_hash = hashlib.sha256(json.dumps(plan, sort_keys=True).encode()).hexdigest()
    require(proof.get('plan_sha256') == plan_hash, 'fixture receipt does not bind this plan')
    origin = proof.get('genuine201', {})
    require(all(isinstance(origin.get(k), str) and len(origin[k]) == 64
                and all(c in '0123456789abcdef' for c in origin[k])
                for k in ('binary_sha256', 'database_sha256'))
            and isinstance(origin.get('evidence'), list) and origin['evidence']
            and all(isinstance(v, str) and v.strip() for v in origin['evidence']),
            'explicit genuine201 provenance pointers required; guard cannot invent or authenticate them')
    private_file(database)
    return proof


@contextmanager
def private_output(path):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'w') as output:
        os.fchmod(output.fileno(), 0o600)
        yield output


@contextmanager
def read_db(path):
    # URI escaping matters for paths with '?' or '#'. mode=ro must never create.
    db = sqlite3.connect(Path(path).resolve().as_uri() + '?mode=ro', uri=True)
    try:
        db.row_factory = sqlite3.Row
        db.execute('BEGIN')
        yield db
    finally:
        db.close()


def ledger(db):
    return [list(row) for row in db.execute('SELECT version,name FROM _migrations ORDER BY version')]


def snapshot(path, expected):
    with read_db(path) as db:
        require(ledger(db) == expected, 'database ledger is not the exact approved prefix')
        require(db.execute('PRAGMA integrity_check').fetchall()[0][0] == 'ok', 'integrity failure')
        require(not db.execute('PRAGMA foreign_key_check').fetchall(), 'foreign key failure')
        tables = {}
        for (name,) in db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name != '_migrations' ORDER BY name"):
            identifier = '"' + name.replace('"', '""') + '"'
            # Hex BLOBs explicitly: no lossy string conversion in preserved rows.
            rows = [[{'blob_hex': v.hex()} if isinstance(v, bytes) else v for v in row]
                    for row in db.execute('SELECT * FROM ' + identifier)]
            tables[name] = {'columns': [r[1] for r in db.execute('PRAGMA table_info(' + identifier + ')')],
                            'rows': sorted(rows, key=lambda r: json.dumps(r, sort_keys=True))}
        return {'ledger': expected, 'tables': tables}


def compare_migration(path, before, approved):
    require(before['ledger'] == approved[:-1], 'snapshot must be genuine-prefix201 shaped')
    after = snapshot(path, approved)
    require(after['tables'] == before['tables'], 'migration changed persisted rows or table shape')
    return after


def catalog_model(plan):
    here = str(Path(__file__).resolve().parent)
    if here not in sys.path:
        sys.path.insert(0, here)
    from runtime_guest import catalog_model as model_for_plan
    return model_for_plan(plan)


def plan_load(path):
    plan = json.loads(Path(path).read_text())
    catalog_model(plan)
    keys = ('spawning_parent', 'successor', 'child', 'prior_run', 'instruction', 'kickoff', 'result', 'call_id')
    require(all(isinstance(plan.get(k), str) and plan[k].strip() for k in keys), 'incomplete synthetic plan')
    require(len({plan[k] for k in keys[:3]}) == 3, 'fixture requires distinct parent/successor/child')
    return plan


def sse(block, model, number):
    tool = block['type'] == 'tool_use'
    start = dict(block)
    if tool:
        start['input'] = {}
    else:
        start['text'] = ''
    events = [('message_start', {'message': {'id': f'probe-{number}', 'type': 'message', 'role': 'assistant',
               'model': model, 'content': [], 'usage': {'input_tokens': 1, 'output_tokens': 0}}}),
              ('content_block_start', {'index': 0, 'content_block': start})]
    if tool:
        events.append(('content_block_delta', {'index': 0, 'delta': {'type': 'input_json_delta',
                       'partial_json': json.dumps(block['input'])}}))
    else:
        events.append(('content_block_delta', {'index': 0, 'delta': {'type': 'text_delta', 'text': block['text']}}))
    events += [('content_block_stop', {'index': 0}),
               ('message_delta', {'delta': {'stop_reason': 'tool_use' if tool else 'end_turn',
                                           'stop_sequence': None}, 'usage': {'output_tokens': 1}}),
               ('message_stop', {})]
    return ''.join(f'event: {name}\ndata: {json.dumps(dict(type=name, **data))}\n\n' for name, data in events).encode()


class Script:
    """Single serialized journey; protocol retries are rejected, never hidden."""
    def __init__(self, plan):
        self.plan = plan
        self.model = catalog_model(plan)
        self.step = 0
        self.failed = None

    def respond(self, request):
        require(self.failed is None, 'provider is permanently failed: ' + str(self.failed))
        try:
            return self._respond(request)
        except Exception as error:
            self.failed = str(error)
            raise

    def _respond(self, request):
        p = self.plan
        require(request.get('model') == self.model and request.get('stream') is True,
                'unexpected inference model/stream')
        messages = request.get('messages', [])
        require(messages and messages[-1].get('role') == 'user', 'expected final user/tool-result message')
        latest = json.dumps(messages[-1], sort_keys=True)
        tools = {t['name'] for t in request.get('tools', [])}
        if self.step == 0:
            require(p['kickoff'] in latest and 'continue_subagent' in tools, 'unexpected parent request')
            block = {'type': 'tool_use', 'id': p['call_id'], 'name': 'continue_subagent',
                     'input': {'child_id': p['child'], 'after_run_id': p['prior_run'],
                               'additional_turns': 1, 'instruction': p['instruction']}}
        elif self.step == 1:
            require(p['instruction'] in latest and 'submit_result' in tools, 'unexpected child request')
            block = {'type': 'tool_use', 'id': 'probe-child-submit', 'name': 'submit_result',
                     'input': {'result': p['result']}}
        elif self.step == 2:
            content = messages[-1].get('content', [])
            require(isinstance(content, list) and any(
                b.get('type') == 'tool_result' and b.get('tool_use_id') == p['call_id']
                and p['result'] in json.dumps(b) and not b.get('is_error', False)
                for b in content), 'parent did not receive exact successful tool result')
            block = {'type': 'text', 'text': 'Synthetic continuation delivery observed.'}
        else:
            raise RuntimeError('unexpected extra provider request')
        response = sse(block, request['model'], self.step)
        self.step += 1
        return response


def serve(plan, log, port, *, database, data_dir, receipt):
    disposable_fixture_guard(database, plan, data_dir, receipt)
    require(Path(log) == Path(data_dir) / 'provider.jsonl', 'unexpected provider log path')
    script = Script(plan)
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            try:
                require(script.failed is None, 'provider is permanently failed: ' + str(script.failed))
                require(self.path == '/v1/models', 'unexpected provider discovery path')
                require(self.headers.get('Content-Length', '0') == '0'
                        and self.headers.get('Transfer-Encoding') is None, 'unexpected discovery body')
                # RC39 259791e: discovery::fetch_model_listing reads data[].id.
                record = {'event': 'model_discovery', 'method': self.command, 'path': self.path,
                          'models': [script.model]}
                response = json.dumps({'data': [{'id': model} for model in record['models']]}).encode()
                status = 200
            except Exception as error:
                script.failed = script.failed or str(error)
                record = {'error': str(error), 'step': script.step,
                          'method': self.command, 'path': self.path}
                response = json.dumps(record).encode()
                status = 400
            output.write(json.dumps(record, sort_keys=True) + '\n')
            output.flush()
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(response)))
            self.end_headers()
            self.wfile.write(response)
        def do_POST(self):
            try:
                require(self.path == '/v1/messages', 'unexpected provider path')
                size = int(self.headers.get('Content-Length', '0'))
                require(0 < size <= 8 * 1024 * 1024, 'unbounded request')
                request = json.loads(self.rfile.read(size))
                response = script.respond(request)
                record = {'step': script.step, 'request': request,
                          'method': self.command, 'path': self.path}
                status = 200
            except Exception as error:
                script.failed = script.failed or str(error)
                record = {'error': str(error), 'step': script.step,
                          'method': self.command, 'path': self.path}
                response = json.dumps(record).encode()
                status = 400
            output.write(json.dumps(record, sort_keys=True) + '\n')
            output.flush()
            self.send_response(status)
            self.send_header('Content-Type', 'text/event-stream' if status == 200 else 'application/json')
            self.send_header('Content-Length', str(len(response)))
            self.end_headers()
            self.wfile.write(response)
        def send_error(self, code, message=None, explain=None):
            script.failed = script.failed or f'unexpected HTTP request: {code} {message}'
            output.write(json.dumps({'error': script.failed, 'step': script.step,
                                     'method': self.command, 'path': self.path}) + '\n')
            output.flush()
            super().send_error(code, message, explain)
        def log_message(self, *args):
            pass
    with private_output(log) as output:
        with HTTPServer(('127.0.0.1', port), Handler) as server:
            server.serve_forever()


def loopback_url(url):
    parsed = urlsplit(url)
    require(parsed.scheme == 'http' and parsed.hostname == '127.0.0.1' and parsed.port
            and not parsed.username and not parsed.password and parsed.path in ('', '/')
            and not parsed.query and not parsed.fragment, 'explicit loopback HTTP origin required')
    return parsed


def process_check(pid, database, url, approved):
    """Linux guest only: bind executable, DB handle and listening socket to PID."""
    parsed = loopback_url(url)
    proc = Path('/proc') / str(int(pid))
    require(binding.digest(proc / 'exe') == approved['asset_sha256'], 'running executable is not published asset')
    targets = []
    for fd in (proc / 'fd').iterdir():
        try:
            targets.append(str(fd.readlink()))
        except FileNotFoundError:
            pass
    require(str(Path(database).resolve()) in targets, 'candidate does not hold this database')
    # IPv4 127.0.0.1 only; wildcard listeners are deliberately refused.
    endpoint = f'0100007F:{parsed.port:04X}'
    sockets = [line.split()[9] for line in (proc / 'net/tcp').read_text().splitlines()[1:]
               if line.split()[1] == endpoint and line.split()[3] == '0A']
    require(any(f'socket:[{inode}]' in targets for inode in sockets), 'API listener is not owned by candidate PID')
    env = (proc / 'environ').read_bytes().split(b'\0')
    routes = [v.decode().split('=', 1)[1] for v in env if v.startswith(b'ANTHROPIC_BASE_URL=')]
    require(len(routes) == 1, 'explicit local provider override required')
    provider = urlsplit(routes[0])
    require(provider.scheme == 'http' and provider.hostname == '127.0.0.1' and provider.port
            and provider.path == '/v1/messages' and not provider.username and not provider.password
            and not provider.query and not provider.fragment, 'provider is not the local deterministic endpoint')
    return {'pid': int(pid), 'asset_sha256': approved['asset_sha256'], 'provider': routes[0]}


def delivery(database, plan):
    p = plan
    with read_db(database) as db:
        runs = list(db.execute('SELECT * FROM sub_agent_runs WHERE predecessor_run_id=?', (p['prior_run'],)))
        require(len(runs) == 1, 'expected exactly one successor run')
        run = dict(runs[0])
        require(run['child_conversation_id'] == p['child'] and run['terminal_cause'] == 'submit_result'
                and run['parent_accepted_at_unix_micros'] is not None, 'continued child not completed and accepted')
        batch = dict(db.execute('SELECT * FROM sub_agent_batches WHERE batch_id=?', (run['batch_id'],)).fetchone())
        require(batch['parent_conversation_id'] == p['successor'] and batch['origin_tool_use_id'] == p['call_id']
                and batch['origin_assistant_message_id'], 'wrong invoking transcript or call')
        child = db.execute('SELECT parent_conversation_id FROM conversations WHERE id=?', (p['child'],)).fetchone()
        require(child and child[0] == p['spawning_parent'], 'original spawn provenance changed')
        origin = batch['origin_assistant_message_id']
        source = db.execute('SELECT content FROM messages WHERE message_id=? AND conversation_id=? AND message_type=\'agent\'',
                            (origin, p['successor'])).fetchone()
        expected_input = {'child_id': p['child'], 'after_run_id': p['prior_run'],
                          'additional_turns': 1, 'instruction': p['instruction']}
        require(source and any(b.get('type') == 'tool_use' and b.get('id') == p['call_id']
                               and b.get('name') == 'continue_subagent' and b.get('input') == expected_input
                               for b in json.loads(source[0])), 'durable exact invoking tool call missing')
        # Rust identity uses UTF-8 byte length, not Python character count.
        answer = f'tool-result:{len(origin.encode())}:{origin}:{p["call_id"]}'
        message = db.execute('SELECT content FROM messages WHERE message_id=? AND conversation_id=?',
                             (answer, p['successor'])).fetchone()
        require(message is not None, 'exact successor tool result is absent')
        tool = json.loads(message[0])
        require(tool['tool_use_id'] == p['call_id'] and tool['is_error'] is False
                and tool['content'] == f'Child: {p["child"]}\nRun: {run["run_id"]}\nCompleted: {p["result"]}',
                'successor result does not contain exact successful child/run report')
        instruction = db.execute('SELECT content,origin_kind FROM messages WHERE message_id=? AND conversation_id=?',
                                 ('sub-agent-continuation:' + run['batch_id'], p['child'])).fetchone()
        require(instruction and json.loads(instruction[0])['text'] == p['instruction']
                and instruction[1] == 'sub_agent_task', 'durable child instruction missing or changed')
        return {'run': run, 'batch': batch, 'tool_result_message_id': answer}


def fixture_check(database, plan):
    p = plan
    with read_db(database) as db:
        parent = db.execute('SELECT * FROM conversations WHERE id=?', (p['spawning_parent'],)).fetchone()
        successor = db.execute('SELECT * FROM conversations WHERE id=?', (p['successor'],)).fetchone()
        child = db.execute('SELECT * FROM conversations WHERE id=?', (p['child'],)).fetchone()
        require(parent and successor and child, 'synthetic fixture rows missing')
        require(all(row['model'] == catalog_model(plan) for row in (parent, successor, child)),
                'fixture models differ from the selected synthetic catalog')
        require(parent['continued_in_conv_id'] == p['successor']
                and parent['product_conversation_id'] == successor['product_conversation_id']
                and child['product_conversation_id'] == parent['product_conversation_id']
                and child['parent_conversation_id'] == p['spawning_parent'], 'fixture is not a parent handoff')
        prior = db.execute('SELECT * FROM sub_agent_runs WHERE run_id=?', (p['prior_run'],)).fetchone()
        require(prior and prior['child_conversation_id'] == p['child'] and prior['terminal_cause'] == 'submit_result'
                and prior['parent_accepted_at_unix_micros'] is not None, 'fixture needs accepted explicitly completed child')
        require(db.execute('SELECT 1 FROM sub_agent_continuation_parents WHERE parent_conversation_id=? AND child_conversation_id=?',
                           (p['successor'], p['child'])).fetchone(), 'successor has no current child authority')


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise RuntimeError('API redirects are forbidden')


def drive(database, plan, url, pid, approved, *, data_dir, receipt, timeout=30):
    disposable_fixture_guard(database, plan, data_dir, receipt)
    identity = process_check(pid, database, url, approved)
    fixture_check(database, plan)
    with read_db(database) as db:
        require(ledger(db) == approved['ledger'], 'candidate did not migrate to exact202')
        require(not db.execute('SELECT 1 FROM sub_agent_runs WHERE predecessor_run_id=?', (plan['prior_run'],)).fetchone(),
                'fixture already has a continuation; not a fresh runtime journey')
    payload = {'message_id': 'runtime-probe-' + hashlib.sha256(plan['kickoff'].encode()).hexdigest(),
               'text': plan['kickoff'], 'images': []}
    request = Request(url.rstrip('/') + '/api/conversations/' + quote(plan['successor'], safe='') + '/chat',
                      data=json.dumps(payload).encode(), headers={'Content-Type': 'application/json'}, method='POST')
    opener = build_opener(ProxyHandler({}), NoRedirect())
    try:
        with opener.open(request, timeout=5) as response:
            require(200 <= response.status < 300, 'chat was not accepted')
    except HTTPError as error:
        with error:
            body = error.read(4097)
        diagnostic = body[:4096].decode('utf-8', errors='replace')
        if len(body) > 4096:
            diagnostic += ' [truncated]'
        raise RuntimeError(f'chat was not accepted: HTTP {error.code}; response={diagnostic!r}') from error
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            observed = delivery(database, plan)
            return {'component': 'durable_db_acceptance', 'component_passed': True, 'identity': identity,
                    'full_provider_journey_verified': False,
                    'delivery': observed, 'qualification': {'successor_runtime_delivery': False},
                    'remaining': ['genuine201 exporter/provenance', 'migration-only preservation comparison',
                                  'exact-origin restart/retry', 'foreign/scope/archive runtime refusal',
                                  'zero-pending second migration pass', 'provider request-log review']}
        except RuntimeError as error:
            last = str(error)
            time.sleep(0.1)
    raise RuntimeError('runtime delivery timed out: ' + str(last))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binding', type=Path, default=binding.BINDING)
    sub = parser.add_subparsers(dest='command', required=True)
    for name in ('capture201', 'compare202'):
        cmd = sub.add_parser(name)
        cmd.add_argument('database', type=Path)
        cmd.add_argument('snapshot', type=Path)
    cmd = sub.add_parser('provider')
    cmd.add_argument('plan', type=Path)
    cmd.add_argument('log', type=Path)
    cmd.add_argument('--port', type=int, required=True)
    cmd = sub.add_parser('drive')
    for key in ('database', 'plan'):
        cmd.add_argument(key, type=Path)
    cmd.add_argument('url')
    cmd.add_argument('pid', type=int)
    cmd.add_argument('report', type=Path)
    for live in (sub.choices['provider'], sub.choices['drive']):
        live.add_argument('--data-dir', type=Path, required=True)
        live.add_argument('--fixture-receipt', type=Path, required=True)
    sub.choices['provider'].add_argument('--database', type=Path, required=True)
    args = parser.parse_args()
    if args.command == 'provider':
        serve(plan_load(args.plan), args.log, args.port, database=args.database,
              data_dir=args.data_dir, receipt=args.fixture_receipt)
        return
    approved = binding.load(args.binding)
    if args.command == 'capture201':
        result = snapshot(args.database, approved['ledger'][:-1])
        with args.snapshot.open('x') as output:
            json.dump(result, output, sort_keys=True)
    elif args.command == 'compare202':
        compare_migration(args.database, json.loads(args.snapshot.read_text()), approved['ledger'])
    else:
        require(not args.report.exists(), 'report already exists')
        require(args.report == args.data_dir / 'durable-db-acceptance.json', 'unexpected report path')
        result = drive(args.database, plan_load(args.plan), args.url, args.pid, approved,
                       data_dir=args.data_dir, receipt=args.fixture_receipt)
        with private_output(args.report) as output:
            json.dump(result, output, sort_keys=True)


if __name__ == '__main__':
    main()
