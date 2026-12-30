# Dictation status

Web, iPhone and iPad can dictate on a connected Apple Silicon Mac. The macOS app can also use its own processor when attached to a remote workspace. Choose a model and a location together. The last Phoenix choice is remembered for that server. If it disappears, choose again; neither a chat plan, Codex, a cloud service nor another peer substitutes for it. Keyboard entry remains available.

**Browser speech (legacy)** is separate. The user starts **Browser service · Live** explicitly. The browser may transmit audio immediately. There is no additional confirmation. It cannot use or retry a buffered recording. The legacy `design.md` is not the current interaction contract; see ADR-408 and ADR-409.

## Host setup

Set `PHOENIX_DICTATION_MLX_PYTHON` to an absolute path to an installed, trusted Python interpreter with MLX, `mlx-whisper` and NumPy. At server startup enable either or both snapshots by absolute path:

| Setting | Model ID | Required local snapshot |
|---|---|---|
| `PHOENIX_DICTATION_MLX_TURBO_DIR` | `whisper-large-v3-turbo` | `mlx-community/whisper-large-v3-turbo`, 4 decoder layers, `weights.safetensors` |
| `PHOENIX_DICTATION_MLX_LARGE_V3_DIR` | `whisper-large-v3` | `mlx-community/whisper-large-v3-mlx`, 32 decoder layers, `weights.npz` |

Each snapshot must contain `config.json` and the matching weights. Use a fixed revision directory, not a mutable alias. Neither the app nor server installs, downloads or manages weights. Handy's selected Cohere GGUF is not an MLX Whisper snapshot. Configuration paths never come from the client. A passwordless or unconfigured server offers no models.

`GET /api/dictation` probes loads with offline MLX and returns only model IDs. The client sends `POST /api/dictation?model=<id>` only after Stop or explicit transcription of an interrupted clip. Successful loads are cached per runtime, with file checks on each request. A fresh subprocess handles one clip at a time with a 45-second timeout. Retry stays on the selected model and destination. The web composer keeps unfinished audio locally until insertion or discard, subject to browser storage limits. Cancel retires any pending result but cannot retract transmitted bytes.

## Evidence and limits

- REQ-VOICE-001/009: `api::dictation::tests` covers owner authentication, size and disabled routes. The ignored `synthetic_mac_owner_roundtrip` accepts only operator-provided **synthetic** PCM at `PHOENIX_TEST_SYNTHETIC_PCM` (16 kHz PCM16LE mono, “Phoenix dictation test, seven blue pencils”), checks availability, malformed and silent input, then verifies the output through the authenticated router. `PHOENIX_TEST_EXPECT_MODELS` names the expected comma-separated IDs in table order (default Turbo). No live server required.
- REQ-VOICE-002–008: `InputArea.voice-ownership.test.tsx` covers simulated capture, explicit release, late results, scoped drafts, recovery, interruption and retry. `VoiceRecorder.test.tsx` exercises worklet sample conversion at three rates. The integration replaces browser recognizer callback tests with final-only results under the approved interaction.
- Headless Chromium with a synthetic Web Audio source and offline MLX replay is not physical iPhone, Safari or WebKit microphone qualification. No production deployment implied.

## This Mac (REQ-VOICE-010)

In Phoenix.app, open **Settings → Dictation**. Select the local Whisper variants and use **Check and save**. The app looks for a trusted Python interpreter at `~/.local/share/phoenix-dictation/runtime/bin/python3.13` and sibling snapshot directories `turbo` and `large-v3` under `~/.local/share/phoenix-dictation/`. Choose different paths if needed. Discovery does not execute Python. A failed check leaves the saved selection alone. Clear the choices and choose **Turn off** to disable local inference. The app accepts `PHOENIX_MAC_DICTATION_MLX_PYTHON` and the corresponding `PHOENIX_MAC_DICTATION_MLX_TURBO_DIR` or `PHOENIX_MAC_DICTATION_MLX_LARGE_V3_DIR` as initial values only until the first native save. Connected-host settings are unchanged.

Only the authenticated primary document of the active remote connection gets the option. WebKit delivers PCM to the bundled worker; the server sees no audio. The reviewed text becomes an ordinary draft. No cross-host pairing, native cloud access or app registration is involved.

`MacDictationTests` exercises model discovery, saved preferences, disabling environment-seeded settings (REQ-VOICE-012), real offline inference with fixtures and input limits. `InputArea.voice-ownership.test.tsx` exercises the JS side of the bridge with a simulated native handler, including explicit retry without server fallback. Native iOS 17+ uses the connected host only (REQ-IOS-032).

Saving new paths cancels existing This Mac attempts. Update the serving web app for immediate catalog refresh and cancellation of local capture; older pickers require a fresh connection (reopen the app) after a settings change. Old clips cannot run against the replacement interpreter.

## Long web recordings (REQ-VOICE-013)

Desktop, mobile web and the web composer in Phoenix.app use an origin-scoped IndexedDB journal and one Web Lock per take. Select a model in the microphone menu. Stop uploads connected-host audio serially in chunks of at most 25 seconds. This Mac can also show provisional text during capture, normally after six seconds. The app must be able to reach the authenticated local bridge. This is batch inference, not token streaming. Model requests retain their individual bounds.

The journal commits about one second at a time and bounds pending writes. Uncommitted audio can be lost on a crash. Pause or interruption stops the mic; Resume continues the take. Keep releases the composer. Reopen the mic menu in the same conversation or new-draft directory to transcribe, save local WAV parts or discard. The recovery action explicitly selects the same named model and location using current settings. Only completed ranges are reused. A forced cut without a pause requires review. The no-speech escape hatch marks the range in the draft instead of silently dropping words. Browser storage is not a backup; no recovery across devices, cleared site data or different origins. Native iOS capture is separate and still limited to a single short clip.

Coverage: `VoiceRecorder.test.tsx` checks packet drain, cut behavior and WAV encoding. `InputArea.voice-ownership.test.tsx` covers stop, local preview, interruptions, retry without prefix duplication, scope changes, explicit gap review and draft ownership. Browser storage and long synthetic sessions need separate qualification beyond mocked media tests.
