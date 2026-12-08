#!/usr/bin/env python3
"""Isolated RC39 runtime follow-up checks; separate from the delivery component journey.

This harness never edits release bytes or a live database. Each case exports a fresh
synthetic fixture through runtime_guest (including genuine-201 migration provenance),
then runs the exact binding-approved 202 candidate. Refusal plans must describe
ordinary /chat calls; the runtime, not this harness, decides admission.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys
import threading
from urllib.error import HTTPError
from urllib.request import Request, build_opener, ProxyHandler

import binding
import runtime_guest as guest
import runtime_journey as journey
import runtime_probe as probe

HERE = Path(__file__).resolve().parent
require = probe.require


def prepare_synthetic_cwd(database, plan):
    expected = '/tmp/phoenix-runtime-synthetic'
    with probe.read_db(database) as db:
        for transcript in (plan['spawning_parent'], plan['successor'], plan['child']):
            row = db.execute('SELECT s.cwd FROM conversations c JOIN work_scopes s ON s.id=c.work_scope_id WHERE c.id=?',
                             (transcript,)).fetchone()
            require(row is not None and row['cwd'] == expected,
                    'fixture cwd differs from the bounded synthetic directory')
    Path(expected).mkdir(parents=True, exist_ok=True)


def dispatched_nonterminal(database, plan):
    """Observe committed run/call state, never manufacture it in SQL."""
    with probe.read_db(database) as db:
        rows = list(db.execute('SELECT * FROM sub_agent_runs WHERE predecessor_run_id=?', (plan['prior_run'],)))
        require(len(rows) == 1, 'expected one persisted continuation run at provider barrier')
        run = dict(rows[0])
        require(run['child_conversation_id'] == plan['child'] and run['terminal_cause'] is None
                and run['terminal_at_unix_micros'] is None and run['initial_dispatch_claimed_at_unix_micros'] is not None, 'continuation run is not dispatched and nonterminal')
        opening = db.execute('SELECT content FROM messages WHERE conversation_id=? AND message_id=?',
                             (plan['child'], 'sub-agent-continuation:' + run['run_id'])).fetchone()
        require(opening is not None and json.loads(opening[0]).get('text') == plan['instruction'],
                'continued instruction is not durably recorded before child request')
        return run


def post_chat(url, conversation, message_id, text, timeout=10):
    payload = {'message_id': message_id, 'text': text, 'images': []}
    request = Request(url.rstrip('/') + '/api/conversations/' + conversation + '/chat',
                      data=json.dumps(payload).encode(), headers={'Content-Type': 'application/json'}, method='POST')
    try:
        with build_opener(ProxyHandler({}), probe.NoRedirect()).open(request, timeout=timeout) as response:
            require(200 <= response.status < 300, 'ordinary chat request rejected at HTTP boundary')
            return response.read(4096).decode('utf-8', errors='replace')
    except HTTPError as error:
        with error:
            diagnostic = error.read(4096).decode('utf-8', errors='replace')
        raise RuntimeError(f'ordinary chat rejected: HTTP {error.code}; response={diagnostic!r}') from error


# Direct guest runner; no full qualification claim.
class FollowupProvider:
    def __init__(self, plan, mode, log):
        self.plan, self.mode, self.log = plan, mode, log
        self.model = probe.catalog_model(plan)
        self.step = 0
        self.lock = threading.Lock()
        self.arrived, self.abort = threading.Event(), threading.Event()
        self.failed = None

    def record(self, record):
        with self.lock:
            with self.log.open('a', encoding='utf8') as out:
                out.write(json.dumps(record, sort_keys=True) + '\n')
                out.flush()

    def choose(self, request):
        p = self.plan
        probe.require(request.get('model') == self.model and request.get('stream') is True,
                      'unexpected inference model/stream')
        messages = request.get('messages', [])
        probe.require(messages and messages[-1].get('role') == 'user', 'missing latest user/tool message')
        latest = json.dumps(messages[-1], sort_keys=True)
        tools = {t['name'] for t in request.get('tools', [])}
        with self.lock:
            self.step += 1
            step = self.step
        self.record({'event': 'inference', 'step': step, 'request': request})
        probe.require(self.failed is None, 'provider permanently failed')
        if step == 1:
            probe.require(p['kickoff'] in latest and 'continue_subagent' in tools, 'unexpected parent opening')
            return {'type': 'tool_use', 'id': p['call_id'], 'name': 'continue_subagent', 'input': {
                'child_id': p['child'], 'after_run_id': p['prior_run'], 'additional_turns': 1,
                'instruction': p['instruction']}}
        if self.mode == 'restart' and step == 2:
            probe.require(p['instruction'] in latest and 'submit_result' in tools, 'barrier is not child inference')
            self.record({'event': 'child_barrier_entered', 'step': step})
            self.arrived.set()
            probe.require(self.abort.wait(120), 'child barrier timed out before controlled interruption')
            return None  # Old child socket is closed without any inference response.
        expected = 3 if self.mode == 'restart' else 2
        probe.require(step == expected, 'extra inference request')
        results = messages[-1].get('content', [])
        matches = [b for b in results if b.get('type') == 'tool_result' and b.get('tool_use_id') == p['call_id']]
        probe.require(len(matches) == 1, 'exact native tool-result missing')
        if self.mode == 'restart':
            probe.require(matches[0].get('is_error', False) is False, 'restart settlement became a tool error')
            probe.require('Sub-agent interrupted by server restart' in json.dumps(matches[0]),
                          'restarted parent did not receive native interruption settlement')
        else:
            probe.require(matches[0].get('is_error') is True, 'ordinary refusal did not yield error result')
            probe.require('Sub-agent is not available to this parent' in json.dumps(matches[0]),
                          'refusal did not reach the native child-access boundary')
        return {'type': 'text', 'text': 'Synthetic followup observed.'}


def provider_server(script, port):
    from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass
        def do_GET(self):
            if self.path != '/v1/models':
                self.send_error(404)
                script.failed = 'unexpected discovery path'
                return
            payload = json.dumps({'data': [{'id': script.model}]}).encode()
            script.record({'event': 'discovery', 'path': self.path})
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
        def do_POST(self):
            try:
                probe.require(self.path == '/v1/messages', 'unexpected inference path')
                size = int(self.headers.get('Content-Length', '0'))
                probe.require(0 < size <= 2 * 1024 * 1024, 'inference body size')
                block = script.choose(json.loads(self.rfile.read(size)))
                if block is None:
                    self.close_connection = True
                    return
                self.send_response(200)
                self.send_header('Content-Type', 'text/event-stream')
                self.send_header('Connection', 'close')
                self.end_headers()
                self.wfile.write(probe.sse(block, script.model, script.step))
                self.wfile.flush()
                self.close_connection = True
            except Exception as error:
                script.failed = str(error)
                script.record({'event': 'error', 'error': str(error)})
                self.send_error(400, 'synthetic provider rejected request')
    server = ThreadingHTTPServer(('127.0.0.1', port), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread


def setup_variant(database, plan, mode):
    """Pre-start synthetic fixture construction, never mutation of a running candidate."""
    import sqlite3
    with sqlite3.connect(database) as db:
        db.execute('PRAGMA foreign_keys=ON')
        if mode == 'foreign':
            db.execute("INSERT INTO product_conversations(id,kind,ordinary_lifecycle) VALUES('synthetic-foreign-product','ordinary','open')")
        if mode in ('foreign', 'scope'):
            db.execute("INSERT INTO work_scopes(id,authority_kind,lifecycle,created_at,updated_at,environment_kind,cwd) VALUES('synthetic-other-scope','work','active','2026-12-07T00:00:00Z','2026-12-07T00:00:00Z','unowned_cwd','/tmp/phoenix-runtime-synthetic')")
            product = 'synthetic-foreign-product' if mode == 'foreign' else 'synthetic-runtime-product'
            db.execute("INSERT INTO product_conversation_work_scopes(product_conversation_id,work_scope_id) VALUES(?, 'synthetic-other-scope')", (product,))
            if mode == 'scope':
                db.execute('UPDATE conversations SET work_scope_id=? WHERE id=?',
                           ('synthetic-other-scope', plan['successor']))
            else:
                db.execute("""INSERT INTO conversations (
                    id, product_conversation_id, slug, title, user_initiated,
                    state, state_kind, state_updated_at, created_at, updated_at,
                    archived, transcript_generation, model, llm_language, cm_kind,
                    runtime_role, work_scope_id)
                    SELECT 'synthetic-foreign-parent', ?, 'synthetic-foreign-parent',
                    'Synthetic foreign parent', 1, '{"type":"idle"}', 'idle',
                    state_updated_at, created_at, updated_at, 0, 1, model, llm_language,
                    'direct', 'user', 'synthetic-other-scope'
                    FROM conversations WHERE id=?""", (product, plan['successor']))
                plan['successor'] = 'synthetic-foreign-parent'
        elif mode == 'archive':
            db.execute('UPDATE conversations SET archived=1 WHERE id=?', (plan['child'],))
        elif mode != 'restart':
            raise RuntimeError('unknown followup case')
        probe.require(not db.execute('PRAGMA foreign_key_check').fetchall(), 'synthetic variant foreign-key violation')


def observed(database, plan):
    with probe.read_db(database) as db:
        runs = [dict(r) for r in db.execute('SELECT * FROM sub_agent_runs WHERE predecessor_run_id=?', (plan['prior_run'],))]
        instructions = [dict(r) for r in db.execute("SELECT message_id,content FROM messages WHERE conversation_id=? AND message_id LIKE 'sub-agent-continuation:%'", (plan['child'],))]
        results = []
        final = []
        for row in db.execute('SELECT message_id,message_type,content FROM messages WHERE conversation_id=? ORDER BY sequence_id', (plan['successor'],)):
            value = json.loads(row['content'])
            if row['message_type'] == 'tool' and value.get('tool_use_id') == plan['call_id']:
                results.append({'message_id': row['message_id'], 'content': value})
            if row['message_type'] == 'agent' and isinstance(value, list) and any(b.get('text') == 'Synthetic followup observed.' for b in value):
                final.append(row['message_id'])
        state = db.execute('SELECT state_kind FROM conversations WHERE id=?', (plan['successor'],)).fetchone()[0]
        return {'runs': runs, 'instructions': instructions, 'results': results, 'final_messages': final, 'state': state}


def terminal_observation(database, plan, mode):
    result = observed(database, plan)
    probe.require(result['state'] == 'idle' and len(result['final_messages']) == 1 and len(result['results']) == 1,
                  'parent native result/final idle not durably complete')
    if mode == 'restart':
        probe.require(len(result['runs']) == 1 and len(result['instructions']) == 1, 'restart duplicated/lost continuation')
        run = result['runs'][0]
        probe.require(run['terminal_cause'] == 'runtime_failure' and run['parent_accepted_at_unix_micros'] is not None,
                      'interrupted run not durably settled and parent accepted')
        probe.require(result['results'][0]['content'].get('is_error', False) is False,
                      'restart settlement is an error tool result')
        probe.require('Sub-agent interrupted by server restart' in result['results'][0]['content']['content'],
                      'native interrupted result absent')
    else:
        probe.require(not result['runs'] and not result['instructions'], 'refusal admitted a run/instruction')
        probe.require(result['results'][0]['content']['is_error'] is True, 'refusal result is not an error')
        probe.require('Sub-agent is not available to this parent' in result['results'][0]['content']['content'],
                      'refusal did not reach the native child-access boundary')
    return result


def run_case(source65, frozen201, candidate, root, plan_path, binding_path, mode):
    import signal
    plan, approved = probe.plan_load(plan_path), binding.load(binding_path)
    data_dir = root / mode
    report = {'case': mode, 'passed': False, 'errors': [], 'fixture': None}
    children, server, provider, thread = [], None, None, None
    try:
        report['fixture'] = guest.export_fixture(source65, frozen201, data_dir, plan_path,
                                                HERE / 'runtime_fixture.sql', binding_path)
        database = data_dir / 'runtime.sqlite'
        setup_variant(database, plan, mode)
        prepare_synthetic_cwd(database, plan)
        provider_port, api_port = (19081, 19082)
        env = journey.environment(data_dir, provider_port, api_port)
        migrated = journey.start([str(candidate), '--migrate-only'], data_dir, env, 'candidate-migrate', children, report)
        probe.require(migrated.wait(timeout=180) == 0, 'candidate migration failed')
        with probe.read_db(database) as db:
            access = db.execute('SELECT 1 FROM sub_agent_continuation_parents WHERE parent_conversation_id=? AND child_conversation_id=?', (plan['successor'], plan['child'])).fetchone()
            probe.require(bool(access) == (mode == 'restart'), 'fixture access boundary did not match scenario')
        guest.sqlite_backup(database, data_dir / 'before-runtime.sqlite')
        provider = FollowupProvider(plan, mode, data_dir / 'provider.jsonl')
        guest.private_write(provider.log, b'')
        http, thread = provider_server(provider, provider_port)
        server = journey.start([str(candidate)], data_dir, env, 'candidate-first', children, report)
        base = f'http://127.0.0.1:{api_port}'
        def owned_ready(process):
            journey.tcp_ready(api_port)
            return probe.process_check(process.pid, database, base, approved)
        report['first_ownership'] = journey.wait_for(lambda: owned_ready(server), [server], 60)
        post_chat(base, plan['successor'], 'synthetic-followup-kickoff', plan['kickoff'])
        if mode == 'restart':
            probe.require(provider.arrived.wait(60), 'no genuine child inference barrier')
            report['before_restart'] = journey.wait_for(lambda: dispatched_nonterminal(database, plan), [server], 20)
            guest.sqlite_backup(database, data_dir / 'inflight.sqlite')
            with probe.read_db(database) as db:
                report['child_state_at_barrier'] = db.execute('SELECT state_kind FROM conversations WHERE id=?', (plan['child'],)).fetchone()[0]
            probe.require(report['child_state_at_barrier'] == 'llm_requesting', 'child not genuinely requesting at barrier')
            report['barrier_observed'] = True
            report['prekill_ownership'] = owned_ready(server)
            # Signal only the child Popen we created after proving PID/exe/DB/listener ownership.
            server.kill()
            probe.require(server.wait(timeout=15) == -signal.SIGKILL, 'controlled process did not exit by SIGKILL')
            report['interruption'] = {'signal': 'SIGKILL', 'returncode': server.returncode,
                                      'response_released_before_kill': provider.abort.is_set()}
            probe.require(not provider.abort.is_set(), 'child response barrier released before crash')
            provider.abort.set()
            reopened = journey.start([str(candidate)], data_dir, env, 'candidate-reopened', children, report)
            report['reopened_ownership'] = journey.wait_for(lambda: owned_ready(reopened), [reopened], 60)
            server = reopened
        report['settled'] = journey.wait_for(lambda: terminal_observation(database, plan, mode), [server], 60)
        probe.require(provider.failed is None and provider.step == (3 if mode == 'restart' else 2),
                      'unexpected inference/error after scenario')
        if mode == 'restart':
            probe.require(report['settled']['runs'][0]['run_id'] == report['before_restart']['run_id'],
                          'restart replaced the admitted run')
        guest.sqlite_backup(database, data_dir / 'settled.sqlite')
        report['provider_inference_count'] = provider.step
        report['passed'] = True
    except Exception as error:
        report['errors'].append(f'{type(error).__name__}: {error}')
    finally:
        if provider is not None:
            provider.abort.set()
        for child in reversed(children):
            if child.poll() is None:
                try:
                    journey.stop(child)
                except Exception as error:
                    report['passed'] = False
                    report['errors'].append('cleanup: ' + str(error))
        if thread is not None:
            http.shutdown()
            http.server_close()
            thread.join(timeout=5)
        if data_dir.exists():
            guest.private_write(data_dir / 'case-evidence.json', json.dumps(report, indent=2, sort_keys=True).encode() + b'\n')
    return report


def direct_main():
    parser = argparse.ArgumentParser(description='Disposable exact RC39 refusal and in-flight restart followup')
    for field in ('source65', 'frozen201', 'candidate', 'data-dir', 'plan', 'binding'):
        parser.add_argument('--' + field, required=True, type=Path)
    args = parser.parse_args()
    guest.guest_guard()
    approved = binding.load(args.binding)
    candidate = args.candidate.resolve(strict=True)
    probe.require(binding.digest(candidate) == approved['asset_sha256'] and os.access(candidate, os.X_OK), 'exact RC39 required')
    root = args.data_dir.resolve()
    probe.require(not root.exists(), 'fresh isolated followup directory required')
    root.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    root.mkdir(mode=0o700)
    report = {'format': 'phoenix-runtime-followup-v1', 'component_passed': False,
              'full_qualification': False, 'exact_origin_replay': False,
              'candidate_git_sha': approved['git_sha'], 'candidate_sha256': approved['asset_sha256'],
              'cases': [], 'errors': []}
    try:
        for mode in ('foreign', 'scope', 'archive', 'restart'):
            report['cases'].append(run_case(args.source65, args.frozen201, candidate, root,
                                           args.plan.resolve(), args.binding.resolve(), mode))
        report['component_passed'] = all(r['passed'] for r in report['cases'])
    except Exception as error:
        report['errors'].append(f'{type(error).__name__}: {error}')
    finally:
        guest.private_write(root / 'runtime-followup-evidence.json', json.dumps(report, indent=2, sort_keys=True).encode() + b'\n')
    return 0 if report['component_passed'] else 1

if __name__ == '__main__':
    raise SystemExit(direct_main())
