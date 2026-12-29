// Browser recognition controls its own audio transport; it never receives a Phoenix clip.
interface Recognizer {
  continuous: boolean;
  interimResults: boolean;
  lang: string;
  onresult: ((event: { results: ArrayLike<{ isFinal: boolean; 0: { transcript: string } }> }) => void) | null;
  onerror: ((event: { error: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
}
type Recognition = new () => Recognizer;
export function browserRecognizer(): Recognition | undefined {
  const browser = window as Window & { SpeechRecognition?: Recognition; webkitSpeechRecognition?: Recognition };
  return browser.SpeechRecognition ?? browser.webkitSpeechRecognition;
}

export class LegacySpeech {
  private timer?: number;
  private text = '';
  private stopped = false;
  constructor(private speech: Recognizer) {}

  start(complete: (text: string) => void, fail: (reason: string) => void) {
    const speech = this.speech;
    speech.continuous = true;
    speech.interimResults = false;
    speech.lang = navigator.language || 'en-US';
    speech.onresult = event => {
      this.text = Array.from(event.results).filter(r => r.isFinal).map(r => r[0].transcript.trim()).join(' ');
    };
    speech.onerror = event => fail(event.error === 'not-allowed' ? 'Allow microphone access in browser settings.' : 'Browser speech failed. Record again.');
    speech.onend = () => {
      this.detach();
      if (this.stopped && this.text.trim()) complete(this.text.trim());
      else fail(this.stopped ? 'No speech detected.' : 'Browser speech ended before Stop. Record again.');
    };
    this.timer = window.setTimeout(() => fail('Browser speech timed out.'), 60_000);
    speech.start();
  }

  private detach() {
    clearTimeout(this.timer);
    this.speech.onresult = this.speech.onerror = this.speech.onend = null;
  }
  stop() {
    if (this.stopped) return;
    this.stopped = true;
    this.speech.stop();
  }
  cancel() {
    this.detach();
    this.speech.abort();
  }
}
