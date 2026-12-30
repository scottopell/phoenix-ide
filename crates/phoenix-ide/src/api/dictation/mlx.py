"""Phoenix offline MLX worker. stdin: PCM16LE. stdout: final text only."""
import json
from pathlib import Path
import sys

import mlx.core as mx
import mlx_whisper
from mlx_whisper.load_models import load_model
import numpy as np

model = Path(sys.argv[1])
variants = {
    'whisper-large-v3-turbo': (4, 'weights.safetensors'),
    'whisper-large-v3': (32, 'weights.npz'),
}
layers, weights = variants[sys.argv[2]]
config = json.loads((model / 'config.json').read_bytes())
if (config.get('model_type'), config.get('n_mels'), config.get('n_audio_layer'),
        config.get('n_text_layer'), config.get('n_vocab')) != ('whisper', 128, 32, layers, 51866):
    sys.exit(1)
if not mx.metal.is_available() or not (model / weights).is_file():
    sys.exit(1)

# Do not let MLX silently prefer a second, unvalidated weight file.
if any((model / f).exists() for f in ('model.safetensors', 'weights.safetensors', 'weights.npz') if f != weights):
    sys.exit(1)

pcm = sys.stdin.buffer.read()
if not pcm:
    load_model(str(model), dtype=mx.float16)
    print("loaded:" + sys.argv[2])
else:
    samples = np.frombuffer(pcm, dtype='<i2').astype(np.float32) / 32768
    if np.any(np.abs(samples) > 0.001):
        result = mlx_whisper.transcribe(samples, path_or_hf_repo=str(model),
                                        temperature=0.0, verbose=None,
                                        condition_on_previous_text=False)
        sys.stdout.buffer.write(result['text'].strip().encode('utf-8'))
