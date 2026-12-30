import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { SavedTake } from './SavedTake';
import { openJournal, wavPart, type Take } from './journal';

vi.mock('./journal', () => ({ openJournal: vi.fn(), wavPart: vi.fn() }));

function deferred<T>() {
  let resolve!: (input: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

it('waits for a pending WAV part to release the take before preparing its replacement', async () => {
  const take: Take = { id: 'a', scope: 's', destination: {location: 'host', model: 'whisper-large-v3-turbo'}, started: 1 };
  const size = 300 * 16000;
  const first = deferred<Blob>();
  const closed = deferred<void>();
  const close = vi.fn().mockImplementationOnce(() => closed.promise).mockResolvedValue(undefined);
  const db = { append: vi.fn(), lastSample: async () => size + 1000, read: vi.fn(), results: vi.fn(), commit: vi.fn(), close };
  vi.mocked(openJournal).mockResolvedValue(db);
  vi.mocked(wavPart).mockReturnValueOnce(first.promise).mockResolvedValueOnce(new Blob());
  render(<SavedTake take={take} available recover={vi.fn()} />);
  fireEvent.click(screen.getByRole('button', { name: 'Export WAV' }));
  const picker = await screen.findByLabelText('Five-minute audio part');
  fireEvent.change(picker, { target: { value: '1' } });
  await act(async () => first.resolve(new Blob()));
  expect(close).toHaveBeenCalledOnce();
  expect(openJournal).toHaveBeenCalledOnce();
  await act(async () => closed.resolve());
  await waitFor(() => expect(wavPart).toHaveBeenLastCalledWith(db, size, size + 1000));
  expect(await screen.findByRole('link', { name: 'Save WAV part 2' })).toHaveAttribute('download', 'dictation-1-2.wav');
  expect(openJournal).toHaveBeenCalledTimes(2);
  expect(close).toHaveBeenCalledTimes(2);
});

it('keeps recovery and discard disabled until a closed export releases the journal', async () => {
  const take: Take = { id: 'b', scope: 's', destination: {location: 'host', model: 'whisper-large-v3'}, started: 2 };
  const wav = deferred<Blob>();
  const closed = deferred<void>();
  const close = vi.fn(() => closed.promise);
  const recover = vi.fn();
  vi.mocked(openJournal).mockReset().mockResolvedValue({ append: vi.fn(), lastSample: async () => 16000,
    read: vi.fn(), results: vi.fn(), commit: vi.fn(), close });
  vi.mocked(wavPart).mockReset().mockReturnValueOnce(wav.promise);
  render(<SavedTake take={take} available recover={recover} />);
  const button = (name: string) => screen.getByRole('button', { name });
  fireEvent.click(button('Export WAV'));
  await waitFor(() => expect(wavPart).toHaveBeenCalledOnce());
  fireEvent.click(button('Close export'));
  expect(button('Transcribe saved audio')).toBeDisabled();
  expect(button('Discard saved audio')).toBeDisabled();
  await act(async () => wav.resolve(new Blob()));
  expect(close).toHaveBeenCalledOnce();
  expect(button('Transcribe saved audio')).toBeDisabled();
  fireEvent.click(button('Discard saved audio'));
  expect(recover).not.toHaveBeenCalled();
  await act(async () => closed.resolve());
  expect(button('Transcribe saved audio')).toBeEnabled();
  fireEvent.click(button('Discard saved audio'));
  expect(recover).toHaveBeenCalledExactlyOnceWith(take, true);
});
