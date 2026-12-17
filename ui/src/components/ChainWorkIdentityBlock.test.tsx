import { describe, it, expect } from 'vitest';
import { render, screen } from '@testing-library/react';
import type { ChainWorkIdentity } from '../api';
import { ChainWorkIdentityBlock } from './ChainWorkIdentityBlock';

const WORK_IDENTITY: ChainWorkIdentity = {
  work_conv_id: 'm3',
  worktree_path: '/wt/auth',
  branch_name: 'feat-auth',
  base_branch: 'main',
  task_id: '4242',
  task_title: 'Auth refactor',
};

describe('ChainWorkIdentityBlock', () => {
  it('renders the task and workspace identity without Git metadata', () => {
    render(<ChainWorkIdentityBlock identity={WORK_IDENTITY} />);

    expect(screen.getByText('Work identity')).toBeInTheDocument();
    expect(screen.getByText('/wt/auth')).toBeInTheDocument();
    expect(screen.getByText('4242')).toBeInTheDocument();
    expect(screen.getByText(/Auth refactor/)).toBeInTheDocument();
    expect(screen.queryByText('feat-auth')).not.toBeInTheDocument();
    expect(screen.queryByText('main')).not.toBeInTheDocument();
    expect(screen.queryByText('PR')).not.toBeInTheDocument();
  });

  it('accepts product-conversation work identity and a hidden title', () => {
    render(<ChainWorkIdentityBlock identity={{
      work_transcript_row_id: 'row-work',
      worktree_path: '/wt/product',
      branch_name: 'feat-product',
      base_branch: 'main',
      task_id: '5001',
      task_title: 'Product context',
    }} title={null} />);

    expect(screen.getByText('/wt/product')).toBeInTheDocument();
    expect(screen.getByText('5001')).toBeInTheDocument();
    expect(screen.queryByText('Work identity')).not.toBeInTheDocument();
    expect(screen.queryByText('feat-product')).not.toBeInTheDocument();
  });

  it('omits the task row when no task is attached', () => {
    render(<ChainWorkIdentityBlock identity={{ ...WORK_IDENTITY, task_id: null, task_title: null }} />);

    expect(screen.getByText('/wt/auth')).toBeInTheDocument();
    expect(screen.queryByText('4242')).not.toBeInTheDocument();
  });

  it('shows the empty state when the chain owns no managed work scope', () => {
    render(<ChainWorkIdentityBlock identity={null} />);
    expect(screen.getByText('No managed work scope')).toBeInTheDocument();
  });
});
