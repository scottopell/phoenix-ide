import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ContextIndicator, ContextReadout } from './ContextIndicator';

function indicator(used: number, compactsAt?: number) {
  const { container } = render(
    <ContextIndicator used={used} max={1_000_000} compactsAt={compactsAt} conversationId="c" />,
  );
  return {
    root: container.querySelector('.context-indicator')!,
    marker: container.querySelector<HTMLElement>('.context-compaction-marker'),
  };
}

describe('context compaction point', () => {
  it('keeps 80% / 90% levels and no marker by default', () => {
    expect(indicator(799_999).root).not.toHaveClass('warning');
    expect(indicator(800_000).root).toHaveClass('warning');
    expect(indicator(900_000).root).toHaveClass('critical');
    expect(indicator(100_000, 900_000).marker).toBeNull();
  });

  it('marks a configured point and bases the levels on it', () => {
    const calm = indicator(250_000, 400_000);
    expect(calm.root).not.toHaveClass('warning');
    expect(calm.marker?.style.left).toBe('40%');
    expect(calm.root).toHaveAttribute('title', expect.stringContaining('250k / 1M'));
    expect(calm.root).toHaveAttribute('title', expect.stringContaining('Compacts at 400k'));
    expect(indicator(360_000, 400_000).root).toHaveClass('warning');
    expect(indicator(400_000, 400_000).root).toHaveClass('critical');
  });

  it('marks the compact readout too', () => {
    const { container } = render(<ContextReadout used={400_000} max={1_000_000} compactsAt={400_000} />);
    expect(container.querySelector('.context-readout')).toHaveClass('critical');
    expect(container.querySelector('.context-compaction-marker')).not.toBeNull();
  });
});
