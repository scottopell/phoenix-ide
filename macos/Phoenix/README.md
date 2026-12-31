# Phoenix for macOS

Phoenix.app is a thin native host for the Phoenix web UI. It keeps Phoenix's HTTP, SSE, WebSocket, persistence, terminal, browser, and update contracts in the Rust server while adding a native macOS window, Dock/Cmd+Tab identity, global shortcut, settings, diagnostics, microphone permission, and `phoenix://` handoff.

The app icon is derived from the canonical `ui/public/phoenix.svg` bird/flame mark, adapted to a padded dark macOS application tile for legibility from 16px through 1024px.

## Server modes

On first launch Phoenix.app presents an inline local-first setup view in the main window with three provider options (**Auth Helper** via `~/.config/phoenix-ide/config.toml` with TOML paste and live helper testing, **Codex / ChatGPT** in-app sign-in, or **API Keys** stored in Keychain), plus a secondary **Connect to an existing server…** link for managed deployments. Draft edits in Settings remain local to that window until **Apply and Connect**; simply closing Settings never changes the next launch target.

### Managed deployment

Connects to a configured canonical HTTP(S) origin (default `http://localhost:8031`). Phoenix.app verifies the public `GET /api/version` identity, loads Phoenix's ordinary login flow in WKWebView, and verifies authenticated `GET /api/deployment` through that same WebKit cookie session. HTTP attached origins are accepted only for localhost or loopback hosts; remote attached deployments must use HTTPS.

Any authenticated Phoenix deployment (`launchd_managed`, `systemd_managed`, `bare_supervisor_managed`, `development`, etc.) is accepted as ready and its reported ownership is displayed in Connection Status. Managed mode is read-only unless the authenticated connection matches the signed-in Mac user’s running `com.phoenix-ide.server` LaunchAgent. Phoenix.app checks the exact loopback origin, local access, launchd ownership, build identity, and socket activation. A remote connection, a different local server, or an installed server without the native `launchd` commands does not get local controls.

**Settings → Managed deployment** shows the LaunchAgent’s reported `config.toml` path and lets you edit the whole file. **Save** rejects static API keys and validates the edited file with the installed server before replacing it atomically with owner-only file permissions. It does not restart the server. Keep credentials in credential helpers or in the server’s environment, not in the file.

**Restart local server** is separate. The app tracks the native launchd transaction while the connection drops. It reconnects after launchd commits and shows **Ready** only after verifying the new server PID, the same build, and the authenticated local connection. A rejected, failed, or unconfirmed restart is not a rollback. Phoenix.app does not update the Managed server or manage its database or logs.

### Bundled Phoenix

Launches only `Phoenix.app/Contents/Helpers/phoenix_ide` (or a clearly marked Debug override) using `Process.executableURL`. The sidecar always receives:

- `PHOENIX_BIND_ADDR=127.0.0.1`
- `PHOENIX_TLS=off`
- the real user `HOME` and working directory, so terminals, Git, SSH, skills, and `~` behave normally
- a private runtime root under `~/Library/Application Support/Phoenix/sidecar-home` used only for Phoenix/Codex-owned mutable state
- private `PHOENIX_STATE_DIR`, `PHOENIX_DATA_DIR`, `CODEX_HOME`, `PHOENIX_TMP_DIR`, database, `PHOENIX_LOG_FILE`, and `PHOENIX_FATAL_LOG_FILE` paths beneath that runtime root (with `PHOENIX_LOG_STDOUT=false`)
- a fixed configured loopback port
- a login-shell-captured `PATH` merged ahead of standard macOS/Homebrew directories so credential helpers and developer CLIs work even when launched from Finder
- allowlisted inherited Phoenix LLM/gateway/config environment variables (`LLM_API_KEY_HELPER`, `LLM_API_KEY_HELPER_TTL_MS`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `OPENAI_RESPONSES_BASE_URL`, `OPENAI_CHAT_COMPLETIONS_BASE_URL`, `LLM_CUSTOM_HEADERS`, `LLM_REQUEST_TAGS`, `LLM_AUTH_HEADER`, `PHOENIX_LLM_MODELS`, `PHOENIX_LLM_REQUEST_MODELS`, `DEFAULT_MODEL`, and `XDG_CONFIG_HOME`) when present in the launcher environment; non-secret provider/gateway configuration also loads directly from `$XDG_CONFIG_HOME/phoenix-ide/config.toml` (default `~/.config/phoenix-ide/config.toml`) `[llm]`

An advisory file lock prevents concurrent Phoenix.app owners from opening that private runtime. This is state isolation, not a filesystem sandbox: the sidecar and its terminals retain ordinary access to the user's files. Phoenix.app creates the private runtime/data directories before taking that lock so the lock itself remains outside the managed data tree and cleanup still works after launch-preparation failures. A busy port is a bind failure; the app never adopts or kills a listener discovered by port. Any transition away from bundled mode first stops the exact child Phoenix.app launched, coalesces overlapping reconnect requests, and only then connects the latest candidate mode. Readiness accepts only a deployment whose echoed `instance_id` matches the exact child Phoenix.app launched. Quit sends SIGTERM to the exact child, allows 35 seconds for Phoenix's 30-second graceful drain, then escalates to SIGKILL.

Optional Anthropic/OpenAI keys are stored in Keychain and injected only into the app-owned child environment. Phoenix.app writes or deletes those Keychain entries only during **Apply and Connect**; clearing a field in Settings does not touch Keychain until that apply step. If the saved settings already match the active connection, Apply still persists/acknowledges secrets but does not reconnect or restart. The legacy plaintext `anthropicApiKey` preference is deleted from both the current preference domain and the legacy `com.scottopell.pa` domain. Diagnostics are typed and allowlisted; raw environments and secret values are never rendered. The app-owned launcher capture is bounded to a recent rotating `launcher.log` so diagnostics remain available without unbounded growth.

## Build and test

```bash
swift test --package-path macos/Phoenix
xcodebuild \
  -project macos/Phoenix/Phoenix.xcodeproj \
  -scheme Phoenix \
  -configuration Debug \
  -derivedDataPath "$PWD/.phoenix/phoenix-macos-derived" \
  CODE_SIGNING_ALLOWED=NO build
```

Debug builds may omit the sidecar and use attached mode. Release builds fail unless `PHOENIX_SIDECAR_PATH` names an executable with every requested architecture:

```bash
PHOENIX_SIDECAR_PATH=/absolute/path/to/phoenix_ide \
  xcodebuild -project macos/Phoenix/Phoenix.xcodeproj \
  -scheme Phoenix -configuration Release build
```

The packaging phase copies the executable to `Contents/Helpers/phoenix_ide`, removes any stale helper during Debug no-sidecar builds, checks the packaged helper's architectures and exact repository-derived Phoenix build identity, and verifies nested signing when code signing is enabled. The app and sidecar form one release artifact; managed Phoenix's deployment updater does not own this sidecar.

Signed hardened-runtime builds also require the `com.apple.security.device.audio-input` entitlement for WebKit microphone capture; Phoenix.app includes it and still denies camera-only or combined camera/microphone requests.

## URL scheme

- `phoenix://open`
- `phoenix://status`
- `phoenix://conversation/<transcript-uuid>` (legacy, opens the exact transcript on the selected server)
- `phoenix://conversation/<product-conversation-uuid>?origin=<encoded-origin>` (server-bound, opens the conversation without pinning a transcript)

A server-bound link carries one percent-encoded HTTP(S) origin, e.g. `origin=https%3A%2F%2Fphoenix.example.net%3A8031`, with no credentials, path, query, or fragment. The scheme, host, and effective port must match the saved server setting and the authenticated WebView. If the live connection is still switching to the saved server, the link waits for it. Links do not switch servers or follow validation redirects; a saved server change drops a queued server-bound link.

Validation checks the UUID returned by the server. The product snapshot endpoint returns the product UUID; its `/route` endpoint only returns the root transcript ID, which can differ.

Deep links never create, mutate, or seed conversations. Malformed links, unsupported actions such as `phoenix://new`, and `pa://` links are rejected.

## Trust and origin policy

Phoenix.app uses normal macOS TLS trust. It does not bypass certificate validation. Install the Phoenix-managed local CA through the supported Phoenix deployment flow when needed. Identity verification rejects cross-origin redirects instead of silently rebinding the configured origin. Activated links, popup `window.open` requests, microphone permission, and notification permission are internal only when scheme, host, and effective port exactly match the configured origin.

Same-origin `window.open('about:blank')` and OAuth sign-in flows use a managed `.authPopup` child WebKit window titled `"Phoenix Sign In"`; the first cross-origin OAuth navigation opens in the user's default browser and closes the blank child. Other legitimate same-origin child windows (such as `blob:` diagram previews or `/preview/...` documents) use a `.childWindow` role titled `"Phoenix"` (synced to the document title on load) with the same non-primary restrictions. OAuth callbacks return to Phoenix's server endpoint; Phoenix.app never needs the browser's cookies or callback handling. Managed child windows cannot request microphone/notification permission, download files, or mutate primary deployment-verification state. Literal `file://`, custom schemes, and credential-bearing URLs are always cancelled.

## Manual compatibility matrix

Run a signed Finder-launched build, not only Xcode:

- Managed launchd deployment: login, shared Safari/iOS conversation history, reconnect, and quit without process changes.
- Bundled sidecar: private history, verified loopback/non-TLS/non-socket-activated deployment, second-owner refusal, occupied-port failure, intentional restart, graceful quit, and force-stop fallback.
- Web transports: fetch, SSE, terminal WebSocket, browser-view WebSocket, downloads, clipboard, drag/drop, notifications, voice input, default-browser OAuth handoff, and Web Inspector.
- Failures: offline, wrong service, auth required, TLS trust failure, no models, sidecar crash, missing sidecar, and hotkey conflict.
- Deep links: a legacy link pins the requested transcript; a matching server-bound link opens the product conversation without pinning a transcript. Malformed links, unknown UUIDs, and links for a different scheme, host, or port do not navigate or mutate server state.
- Security: no key/token/password/custom secret header in preferences, diagnostics, app logs, error text, or process arguments.

The project intentionally retains macOS 15.0 as its deployment target until every used SwiftUI/AppKit/WebKit callback is compatibility-tested on an older target.

### Optional offline dictation

Open **Settings → Dictation**, select a local model and click **Check and save**. Phoenix looks for existing Cohere and Whisper Turbo GGUF files and offers an explicit **Download** if missing. No separate runtime, account or Handy installation is needed. Existing MLX snapshots are under advanced settings. Checking never records audio or changes your server. Deselect the models and click **Turn off** to disable them.

In the authenticated remote composer, choose **This Mac** to keep audio on the Mac. A connected host is a separate, independently enabled option. The remote web app must support the dictation picker. See [model and runtime requirements](../../specs/voice-input/executive.md).
