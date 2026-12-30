# Dictation status

Web, iPhone and iPad can dictate on a connected Apple Silicon Mac. The macOS app can also use its own processor when attached to a remote workspace. The microphone starts the last available choice, or the sole eligible buffered route on first use. The sliders button changes model and location and opens saved audio. The last Phoenix choice is remembered for that server. If it disappears, choose again; neither a chat plan, Codex, a cloud service nor another peer substitutes for it. Keyboard entry remains available.

**Browser speech (legacy)** is separate. The user starts **Browser service · Live** explicitly. The browser may transmit audio immediately. There is no additional confirmation. It cannot use or retry a buffered recording. The legacy `design.md` is not the current interaction contract; see ADR-408 and ADR-409.

## Connected host setup

On an authenticated Apple Silicon server, set `PHOENIX_DICTATION_GGUF_MODELS` to a comma-separated selection of `cohere-transcribe-03-2026` and `whisper-large-v3-turbo-gguf` to use existing weights. The server checks its own user’s `Library/Application Support/Phoenix/Dictation` and standard Hugging Face hub cache. It honors `HF_HUB_CACHE` or `HF_HOME`; it does not download weights. For explicit paths, use `PHOENIX_DICTATION_COHERE_GGUF` or `PHOENIX_DICTATION_WHISPER_TURBO_GGUF` with the corresponding absolute GGUF file path. No Python, Handy or second executable is required for GGUF. The host and app never inherit each other's enablement.

### Existing MLX snapshots

Set `PHOENIX_DICTATION_MLX_PYTHON` to an absolute path to an installed, trusted Python interpreter with MLX, `mlx-whisper` and NumPy. At server startup enable either or both snapshots by absolute path:

| Setting | Model ID | Required local snapshot |
|---|---|---|
| `PHOENIX_DICTATION_MLX_TURBO_DIR` | `whisper-large-v3-turbo` | `mlx-community/whisper-large-v3-turbo`, 4 decoder layers, `weights.safetensors` |
| `PHOENIX_DICTATION_MLX_LARGE_V3_DIR` | `whisper-large-v3` | `mlx-community/whisper-large-v3-mlx`, 32 decoder layers, `weights.npz` |

Each snapshot must contain `config.json` and the matching weights. Use a fixed revision directory, not a mutable alias. MLX weights are operator-provided. Handy's selected Cohere GGUF is not an MLX Whisper snapshot. Configuration paths never come from the client. A passwordless or unconfigured server offers no models.

`GET /api/dictation` lists loadable models and the reusable subset. A client can warm a selected worker using an empty control request on Record. The host first receives PCM after explicit Stop, Transcribe or Retry. Requests are serialized with a 45-second processing timeout; idle GGUF sessions expire after 90 seconds. Timeouts do not shorten the recording. Paused or interrupted audio stays on the device until insertion or discard, subject to device storage limits. Stopping processing cannot retract transmitted bytes.

## Evidence and limits

- REQ-VOICE-001/009: `api::dictation::tests` covers owner authentication, size and disabled routes. The ignored `synthetic_mac_owner_roundtrip` accepts only operator-provided **synthetic** PCM at `PHOENIX_TEST_SYNTHETIC_PCM` (16 kHz PCM16LE mono, “Phoenix dictation test, seven blue pencils”), checks availability, malformed and silent input, then verifies the output through the authenticated router. `PHOENIX_TEST_EXPECT_MODELS` names the expected comma-separated IDs in table order (default Turbo). No live server required.
- REQ-VOICE-002–008: `InputArea.voice-ownership.test.tsx` covers simulated capture, explicit release, late results, scoped drafts, recovery, interruption and retry. `VoiceRecorder.test.tsx` exercises worklet sample conversion at three rates. The integration replaces browser recognizer callback tests with final-only results under the approved interaction.
- Headless Chromium with a synthetic Web Audio source and offline MLX replay is not physical iPhone, Safari or WebKit microphone qualification. No production deployment implied.

## This Mac (REQ-VOICE-010)

Open **Settings → Dictation**. Select **Cohere Transcribe · English** or **Whisper Turbo · GGUF** and click **Check and save**. The app prefers existing files; **Download** is a separate user action that fetches the displayed size from a pinned Hugging Face revision. An unavailable network does not prevent using existing files. The app does not download a worker. The Mac release’s signed `Contents/Helpers/phoenix_ide` includes the engine. Its notices are available with `--dictation-notices`.

The advanced disclosure keeps MLX choices, custom paths and the existing app environment defaults available. Clearing all choices and saving overrides launch-time model selection. Only the authenticated primary document of the active remote connection gets the option. WebKit delivers PCM to the bundled worker; the server sees no audio. The reviewed text becomes an ordinary draft. No cross-host pairing, native cloud access or app registration is involved.

`MacDictationTests` exercises model discovery, saved preferences, disabling environment-seeded settings (REQ-VOICE-012), real offline inference with fixtures and input limits. `InputArea.voice-ownership.test.tsx` exercises the JS side of the bridge with a simulated native handler, including explicit retry without server fallback. Native iOS 17+ uses the connected host only (REQ-IOS-032).

Saving new paths cancels existing This Mac attempts. Update the serving web app for immediate catalog refresh and cancellation of local capture; older pickers require a fresh connection (reopen the app) after a settings change. Old clips cannot run against the replacement interpreter.

## Long web recordings (REQ-VOICE-013)

Desktop, mobile web and the web composer in Phoenix.app use an origin-scoped IndexedDB journal and one Web Lock per take. Stop & transcribe produces an editable draft, not a sent message. Escape stops the mic and keeps the recording. Discard stops capture first and asks before deleting a take. Stop uploads connected-host audio serially in chunks of at most 25 seconds. This Mac can also show provisional text during capture, normally after six seconds. The app must be able to reach the authenticated local bridge. This is batch inference, not token streaming. Model requests retain their individual bounds.

The journal commits about one second at a time and bounds pending writes. Uncommitted audio can be lost on a crash. Pause or interruption stops the mic; Resume continues the take. Keep releases the composer. Open dictation options in the same conversation or new-draft directory to transcribe, save local WAV parts or discard. The recovery action explicitly selects the same named model and location using current settings. Only completed ranges are reused. A forced cut without a pause requires review. The no-speech escape hatch marks the range in the draft instead of silently dropping words. Browser storage is not a backup; no recovery across devices, cleared site data or different origins. Native iOS has its own capture path and model list.

Coverage: `VoiceRecorder.test.tsx` checks packet drain, cut behavior and WAV encoding. `InputArea.voice-ownership.test.tsx` covers stop, local preview, interruptions, retry without prefix duplication, scope changes, explicit gap review and draft ownership. Browser storage and long synthetic sessions need separate qualification beyond mocked media tests.


## GGUF worker (REQ-VOICE-014–015)

`transcribe-cpp` 0.6.0 statically links the native Metal engine on Apple Silicon. The only published executable is the existing Phoenix binary. Its `--dictation-worker-v1` mode takes a validated model ID and file path, acknowledges the loaded model, then processes bounded little-endian length-prefixed PCM frames over pipes. No new listening service. Model checks, errors and cancellation never authorize a different destination. `SpeechCatalog` pins two Q5_K_M files from `handy-computer` on Hugging Face. The app validates the existing file digest at Check and save; a release with the updated picker is required for the new setup UI and worker mode. The remote web UI must know the model ID to offer it. No weights are shipped.

`testBundledWorkerReusesModelForOnlyOneTake`, `synthetic_reuse`, `owner_session_controls_are_bodyless_and_scoped` and `synthetic_mac_owner_roundtrip` are opt-in tests. Use `PHOENIX_TEST_DICTATION_BINARY` pointing to an Apple Silicon Phoenix build, `PHOENIX_TEST_COHERE_GGUF`, `PHOENIX_TEST_SYNTHETIC_PCM` and the host selection above. Routine checks cover framing, discovery, local installation/digest verification with tiny fixtures, control races, preview and retry. Synthetic Cohere inference is not a claim of recognition quality. Whisper Turbo GGUF needs a matching installed snapshot; no automated test downloads weights.
