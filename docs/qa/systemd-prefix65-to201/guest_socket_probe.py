"""Traffic probes for the disposable prefix65-to-201 guest lifecycle.

These probes are valid only in the isolated QA guest, after both persistent
inhibits are installed and both production units have been stopped. They do not
modify the installed service/socket configuration.
"""
from __future__ import annotations

import json
import socket
import subprocess
import time
import uuid
from pathlib import Path


class SocketProbeError(RuntimeError):
    pass


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise SocketProbeError(message)


def _listener(path: Path) -> tuple[str, int]:
    """Read the sole admitted TCP ListenStream from the installed socket file."""
    content = path.read_text()
    section = None
    listeners: list[str] = []
    for raw in content.splitlines():
        line = raw.strip()
        if not line or line.startswith(('#', ';')):
            continue
        if line.startswith('[') and line.endswith(']'):
            section = line[1:-1]
        elif section == 'Socket' and '=' in line:
            key, value = line.split('=', 1)
            if key == 'ListenStream':
                listeners.append(value.strip())
    _require(len(listeners) == 1, 'installed socket must have exactly one ListenStream')
    value = listeners[0]
    if value.isdecimal():
        host, port_text = '::1', value
    elif value.startswith('[') and ']:' in value:
        host, port_text = value[1:].split(']:', 1)
    elif value.count(':') == 1:
        host, port_text = value.rsplit(':', 1)
    else:
        raise SocketProbeError('installed ListenStream is not a supported TCP endpoint')
    _require(host in {'127.0.0.1', '::1', '0.0.0.0', '::'},
             'QA traffic probe refuses non-loopback/non-wildcard listener')
    _require(port_text.isdecimal() and 1 <= int(port_text) <= 65535,
             'installed ListenStream has invalid port')
    # Exercise the loopback address in the configured address family.
    return ('::1' if ':' in host else '127.0.0.1', int(port_text))


def _state(helper, manifest):
    ctl = helper.Systemctl(manifest)
    ctl.verify_protected_configuration()
    ctl.assert_inactive()
    observed = ctl.inspect()
    _require(not observed.service_active and not observed.socket_active and observed.main_pid == 0,
             'production service/socket activated during traffic probe')
    return ctl


def _traffic(host: str, port: int, attempts: int = 3, after_attempt=None,
             payload: bytes | None = None) -> list[dict[str, object]]:
    """Make bounded loopback TCP attempts; record errno/result, never wait unbounded."""
    outcomes = []
    for _ in range(attempts):
        try:
            connection = socket.create_connection((host, port), timeout=1.0)
        except OSError as exc:
            outcomes.append({'connected': False, 'errno': exc.errno, 'error': str(exc)[:240]})
        else:
            outcome: dict[str, object] = {'connected': True}
            outcomes.append(outcome)
            try:
                with connection:
                    if payload is not None:
                        try:
                            connection.sendall(payload)
                            outcome['send'] = {'sent': True}
                        except OSError as exc:
                            outcome['send'] = {'sent': False, 'errno': exc.errno,
                                               'error': str(exc)[:240]}
            except OSError as exc:
                outcome['close_error'] = str(exc)[:240]
        if after_attempt is not None:
            after_attempt()
        time.sleep(0.05)
    return outcomes


def _condition_snapshot(service: str) -> dict[str, object]:
    """Read the service condition result and its last-evaluation timestamp."""
    result = subprocess.run(
        ['systemctl', 'show', service, '--property=ConditionResult',
         '--property=ConditionTimestampMonotonic', '--property=Conditions'],
        capture_output=True, text=True, timeout=10)
    _require(result.returncode == 0,
             f'could not inspect activation condition for {service}: {result.stderr.strip()[:400]}')
    values = {}
    for line in result.stdout.splitlines():
        if '=' in line:
            key, value = line.split('=', 1)
            values[key] = value
    timestamp = values.get('ConditionTimestampMonotonic', '')
    _require(timestamp.isdecimal(),
             f'{service} has no valid ConditionTimestampMonotonic: {result.stdout.strip()[:400]}')
    unit = subprocess.run(['systemctl', 'cat', service], capture_output=True, text=True, timeout=10)
    _require(unit.returncode == 0 and 'ConditionPathExists=!/' in [line.strip() for line in unit.stdout.splitlines()],
             'effective unit source lacks the exact persistent false condition')
    return {
        'inhibit_condition': 'ConditionPathExists=!/',
        'condition_result': values.get('ConditionResult', ''),
        'condition_timestamp_monotonic': int(timestamp),
        'conditions': values.get('Conditions', ''),
    }


def _wait_for_fresh_failed_condition(service: str, before: dict[str, object],
                                     timeout: float = 5.0) -> dict[str, object]:
    """Require a post-trigger condition evaluation that failed the exact fence."""
    deadline = time.monotonic() + timeout
    last = _condition_snapshot(service)
    while True:
        fresh = last['condition_timestamp_monotonic'] > before['condition_timestamp_monotonic']
        expected_condition = last.get('inhibit_condition') == 'ConditionPathExists=!/'
        if fresh and last['condition_result'] == 'no' and expected_condition:
            return last
        if time.monotonic() >= deadline:
            raise SocketProbeError(
                f'timed out waiting for fresh failed ConditionPathExists=!/ on {service}; '
                f'before={before!r}; after={last!r}')
        time.sleep(0.1)
        last = _condition_snapshot(service)


def _diagnostic_command(args: list[str]) -> dict[str, object]:
    try:
        result = subprocess.run(args, capture_output=True, text=True, timeout=5)
        return {'returncode': result.returncode, 'stdout': result.stdout[-12000:],
                'stderr': result.stderr[-2000:]}
    except Exception as exc:
        return {'error': str(exc)[:400]}


def _trigger_diagnostics(name, port, start, outcomes, before, service, production_socket):
    try:
        current_condition = _condition_snapshot(service)
    except Exception as exc:
        current_condition = {'error': str(exc)[:400]}
    return {
        'socket': name, 'port': port, 'start_result': start,
        'outcomes': outcomes, 'condition_before': before,
        'condition_current': current_condition,
        'socket_status': _diagnostic_command([
            'systemctl', 'show', name, '--property=Result', '--property=ActiveState',
            '--property=SubState', '--property=FlushPending', '--property=Triggers',
            '--property=DeferAcceptUSec', '--property=Listen',
            '--property=TriggerLimitIntervalUSec', '--property=TriggerLimitBurst']),
        'journal': _diagnostic_command([
            'journalctl', '--no-pager', '--lines=80', '--since=-2min',
            '--boot=0', '--output=short-precise',
            '--unit=' + name, '--unit=' + service, '--unit=' + production_socket]),
    }


def _dependency_trigger(helper, manifest) -> dict[str, object]:
    """Use a temporary socket unit to send a real socket-activation job to service.

    This does not start the production socket. The temporary listener is test-only
    and targets the fenced production service; the production service's persistent
    condition/refuse policy must deny activation. It is cleaned on every exit.
    """
    ctl = helper.Systemctl(manifest)
    port_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    port_sock.bind(('127.0.0.1', 0))
    port = port_sock.getsockname()[1]
    port_sock.close()
    name = f'phoenix-prefix65-traffic-{uuid.uuid4().hex}.socket'
    unit_path = Path('/run/systemd/system') / name
    service = ctl.service
    unit_path.write_text(
        '[Unit]\nDescription=Disposable traffic-trigger activation probe\n'
        '[Socket]\nListenStream=127.0.0.1:%d\nService=%s\n'
        'FlushPending=yes\nDeferAcceptSec=30s\n' % (port, service))
    systemd = ['systemctl']
    start = None
    before = None
    outcomes = []
    failure: SocketProbeError | None = None
    try:
        result = subprocess.run(systemd + ['daemon-reload'], capture_output=True, text=True, timeout=10)
        _require(result.returncode == 0, 'systemd reload failed for temporary traffic probe')
        result = subprocess.run(systemd + ['start', name], capture_output=True, text=True, timeout=10)
        start = {'returncode': result.returncode, 'stdout': result.stdout[-2000:],
                 'stderr': result.stderr[-2000:]}
        _require(result.returncode == 0, 'temporary trigger socket did not start')
        before = _condition_snapshot(service)
        outcomes = _traffic('127.0.0.1', port, payload=b'prefix65 QA activation probe\n')
        _require(any(row['connected'] for row in outcomes),
                 'temporary activation listener did not accept any TCP connection')
        after = _wait_for_fresh_failed_condition(service, before)
        _state(helper, manifest)
        return {'unit': name, 'port': port, 'attempts': outcomes,
                'condition_before': before, 'condition_after': after,
                'claim': 'accepted test-only socket traffic caused a fresh failed ConditionPathExists=!/ evaluation; service remained inactive with MainPID 0'}
    except Exception as exc:
        try:
            diagnostics = _trigger_diagnostics(
                name, port, start, outcomes, before, service, ctl.socket)
        except Exception as diagnostic_error:
            diagnostics = {'diagnostic_error': str(diagnostic_error)[:400]}
        failure = SocketProbeError(f'{exc}; diagnostics={json.dumps(diagnostics)}')
        raise failure from exc
    finally:
        try:
            try:
                subprocess.run(systemd + ['stop', name], capture_output=True, text=True, timeout=10)
            finally:
                try:
                    unit_path.unlink(missing_ok=True)
                finally:
                    try:
                        subprocess.run(systemd + ['daemon-reload'], capture_output=True, text=True, timeout=10)
                    finally:
                        _state(helper, manifest)
        except Exception as cleanup_error:
            if failure is None:
                raise
            failure.add_note(f'cleanup_error={cleanup_error!r}')


def probe_fenced_socket_traffic(helper, manifest) -> dict[str, object]:
    """Probe stopped production listener and controlled test-only dependency trigger.

    Call at every lifecycle checkpoint/reboot boundary with persistent inhibits
    already installed. Production listener attempts must fail to connect because
    the socket unit is stopped; this alone does not exercise activation. The
    temporary trigger separately tests traffic-driven dependency activation.
    """
    helper.verify_start_inhibit_files(manifest)
    _state(helper, manifest)
    host, port = _listener(Path(manifest.targets.socket))
    attempts = _traffic(host, port, after_attempt=lambda: _state(helper, manifest))
    _require(not any(row['connected'] for row in attempts),
             'stopped production listener unexpectedly accepted traffic')
    _state(helper, manifest)
    trigger = _dependency_trigger(helper, manifest)
    _state(helper, manifest)
    return {'production_listener': {'host': host, 'port': port, 'attempts': attempts,
                                    'claim': 'stopped production socket did not accept TCP; this is not itself an activation attempt'},
            'controlled_dependency_activation': trigger,
            'unit_state': {'service_active': False, 'socket_active': False, 'main_pid': 0}}


def assert_fenced_traffic(helper, manifest) -> dict[str, object]:
    """Run the ordinary explicit-start fence check plus real traffic probes."""
    helper.verify_start_inhibit_files(manifest)
    return probe_fenced_socket_traffic(helper, manifest)


__all__ = ['SocketProbeError', 'assert_fenced_traffic', 'probe_fenced_socket_traffic']
