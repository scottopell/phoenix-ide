import { describe, expect, it } from 'vitest';
import { bashInputCopyText, bashOperation, formatToolInput } from './toolInputDisplay';

describe('Coordinator Bash operation envelopes', () => {
  it('renders and copies the command when optional arguments are null', () => {
    const input = {
      request: {
        op: 'run', cmd: 'pwd', work_scope_id: 'scope', label: null,
        wait_seconds: null, lines: null, since: null,
      },
    };
    expect(formatToolInput('bash', input).display).toBe('$ pwd');
    expect(bashInputCopyText(input)).toBe('pwd');
  });

  it('renders the operation and preserves its envelope when copying', () => {
    const input = { request: { op: 'wait', handle: 'h1', wait_seconds: 4, lines: null, since: null } };
    expect(bashOperation(input)?.op).toBe('wait');
    expect(formatToolInput('bash', input).display).toBe('wait h1 (up to 4s)');
    expect(bashInputCopyText(input)).toBe(JSON.stringify(input));
  });
});
