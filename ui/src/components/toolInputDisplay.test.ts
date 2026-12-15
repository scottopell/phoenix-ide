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

describe('Coordinator conversation-management inputs', () => {
  it('renders a readable request line instead of JSON', () => {
    expect(formatToolInput('inspect_task_proposal', { instance: 'staging-box', product_conversation_id: 'p-1' }))
      .toEqual({ display: 'Inspect plan · conversation p-1 · on staging-box', isMultiline: false });
    expect(formatToolInput('create_conversation', { request: { op: 'create', cwd: '/repo', objective: 'First line\nSecond line', workspace: 'use_this_checkout' } }))
      .toEqual({ display: 'Create · /repo · Use this checkout\nFirst line\nSecond line', isMultiline: true });
  });

  it('keeps the full message visible', () => {
    const message = 'x'.repeat(500);
    expect(formatToolInput('send_conversation_message', { target: '@conv:abc', message, message_id: 'm' }).display).toBe(`→ @conv:abc\n${message}`);
  });

  it('keeps full feedback visible for both proposal decision input forms', () => {
    const feedback = 'Please narrow scope.\n' + 'Move the migration to a follow-up task. '.repeat(12).trimEnd();
    const legacy = { decision: 'request_changes', feedback };
    const nested = { decision: { action: 'request_changes', feedback } };
    for (const input of [legacy, nested]) {
      expect(formatToolInput('decide_task_proposal', { ...input, product_conversation_id: 'p1' }))
        .toEqual({ display: `Request changes · conversation p1\n${feedback}`, isMultiline: true });
    }
  });

  it('leaves unrelated tools on the generic JSON display', () => {
    expect(formatToolInput('custom_tool', { a: 1 }).display).toBe(JSON.stringify({ a: 1 }, null, 2));
  });
});
