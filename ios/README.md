# Phoenix iOS Client

A native SwiftUI client for the Phoenix API, focused on **robustness to
network gaps**: everything you've seen stays readable offline, and messages
you write while disconnected queue locally and deliver themselves when
connectivity returns. Think "usable on the subway."

It is a deliberately simplified companion to the web UI — conversations,
messages, tool activity, and sending — not a replacement (no terminal,
diff viewer, chains, or file browser).

Spec: [`specs/ios_client/`](../specs/ios_client/requirements.md).

## Building

Requires a Mac with Xcode 15+ (iOS 17 SDK). The Xcode project is generated
from `PhoenixMobile/project.yml` with [XcodeGen](https://github.com/yonaskolb/XcodeGen):

```bash
brew install xcodegen
scripts/build-ios-markdown.sh   # the Rust Markdown parser; prints what to install
cd ios/PhoenixMobile
xcodegen generate
open PhoenixMobile.xcodeproj
```


Select your device or an arm64 simulator and run. The Markdown parser
(`crates/phoenix-markdown`) needs rustup and the two iOS targets, and its first
build fetches its crates. Run the script again when it changes: the app target
fails with that instruction while the parser is missing or out of date.

To install on a physical device, set your development team in
Signing & Capabilities (or add `DEVELOPMENT_TEAM` under
`settings.base` in `project.yml` and regenerate).

## Connecting to a server

On first launch, enter the server URL and password:

- **Dev server:** `./dev.py status` prints the URL (e.g.
  `https://localhost:8034`). From a device, replace `localhost` with the
  Mac's LAN name (e.g. `https://your-mac.local:8034`).
- **Prod deploy:** `https://<host>:8031` by default.
- **Password:** the same password the web login uses. The app sends it as
  `Authorization: Bearer <password>` (same scheme as `phoenix-client.py`);
  it is stored in the iOS Keychain. Leave blank if the server runs with
  auth disabled.

Phoenix servers usually serve TLS with a self-signed certificate — leave
**Trust self-signed certificate** on for those. Trust is **pinned on first
use**: the first successful connection records the certificate's SHA-256
fingerprint, and a later mismatch fails closed until you explicitly forget
the pin in Settings → Security (e.g. after reinstalling the server). The
bundled ATS exception (`NSAllowsArbitraryLoads`) exists for this
personal-tool posture; the pin governs what is actually trusted.

For reaching your server away from home (the actual subway case), put the
server on a tailnet/VPN and use its tailnet hostname.

## TestFlight

Internal testing only: up to 100 App Store Connect users, no beta review. A build
**expires 90 days after upload**; ship a new one before then.

### First build: from your Mac, no key

Account owner, once:

1. [Identifiers](https://developer.apple.com/account/resources/identifiers/list):
   choose the **paid** team at the top right and register the App ID
   `com.scottopell.phoenix-ide` (explicit, no capabilities). Skip this if that team
   already lists it. If Apple says it is unavailable, another team owns it, such as a
   free personal team that Xcode once signed with. The paid team cannot use it until
   that team deletes it, or the app takes another bundle ID.
2. [Apps](https://appstoreconnect.apple.com/apps) → **+** → New App: iOS, that
   bundle ID, any SKU, and a name nobody else uses in the App Store. The phone
   shows "Phoenix" whatever the name is.
3. That app → TestFlight → **+** next to Internal Testing: make a group, enable
   automatic distribution, add yourself. A tester must be a user in
   [Users and Access](https://appstoreconnect.apple.com/access/users) with the Account
   Holder, Admin, App Manager, Developer or Marketing role and access to the app. The
   Account Holder already qualifies.
4. Confirm the export-compliance answer. `project.yml` declares
   `ITSAppUsesNonExemptEncryption: false` because the app's only encryption is
   HTTPS from iOS (URLSession) and its only other cryptography is a SHA-256 hash of
   the server certificate; the Rust parser has none. Apple's
   [overview](https://developer.apple.com/help/app-store-connect/manage-app-information/overview-of-export-compliance)
   makes this your decision. This is the reasoning, not legal advice.

On the Mac: Xcode 26 or later with the iOS platform installed (Xcode → Settings →
Components), and XcodeGen (`brew install xcodegen`). Once the checkout has
`scripts/build-ios-markdown.sh`, also rustup with the two iOS targets: the script
prints the command when one is missing.

Then, with the Apple account signed in, Xcode → Settings → Accounts opened once since
the Mac started (an open Xcode is not enough: the export fails with "No Accounts"), and
`gh` signed in, from a clean checkout of the head of `main`:

```bash
APPLE_TEAM_ID=<team id> python3 scripts/ios_release.py local upload
```

It requires the head of `main` and a passing iOS CI run for the same sources, and builds
from a new checkout of that commit, so this one can change meanwhile. It runs the unit
and fixture UI tests on a simulator it creates and deletes, which needs the simulator of
Xcode's iOS SDK installed, then archives, checks, signs, checks again and uploads. The
archive stays in `~/Library/Developer/PhoenixReleases`, and a failure to sign or upload it
prints the command that goes on from there. Nothing deletes these archives: they
accumulate until you do. `local validate` stops before the
upload. App Store Connect's "What to Test" is typed there, not uploaded; this prints a
draft from the commits since the last build:

```bash
python3 scripts/ios_release.py notes <commit of the last build>
```

The archive check accepts one plain app. Adding a resource bundle, a storyboard, or a deployment
target that makes Xcode embed a Swift compatibility dylib, will be refused by name until
the check allows it.

`validate` uploads nothing, but it reaches Apple: it may create a certificate and
profile in the account, and Xcode may write a certificate's **private key to your login
keychain**. Delete it in Keychain Access if you do not want to keep it.

5. Install [TestFlight](https://apps.apple.com/app/testflight/id899247664) on the
   phone and accept the emailed invitation.

The build number is the UTC minute of the archive (`202612011530`), by the clock of
the machine that built it. `MARKETING_VERSION` in `project.yml` is the version; raise
it when you want a new one. Uploads need Xcode 26 or later with the iOS 26 SDK
([requirements](https://developer.apple.com/news/upcoming-requirements/)); Apple has
announced the iOS 27 SDK for April 2027, when `DEVELOPER_DIR` in the workflow must move.

### Later builds: the hosted workflow

Optional. Account owner, once, in this order:

1. [Users and Access → Integrations](https://appstoreconnect.apple.com/access/integrations/api):
   make a **new** team key with the **Admin** role. Lower roles are reported not to
   reach cloud-managed signing. The role cannot be edited and the key downloads once.
2. [Repository → Settings → Environments](https://github.com/scottopell/phoenix-ide/settings/environments):
   create `ios-testflight` **before the first dispatch** (GitHub otherwise creates it
   unprotected).
   - Deployment branches and tags: **Selected branches and tags**, with one branch
     rule, `main`. Not "Protected branches only": `main` is protected by a ruleset,
     which that choice does not count, so it would allow every branch.
   - Required reviewer: yourself.
   - Allow administrators to bypass: **off**.
   - Prevent self-review: **off**, or you could not approve your own dispatch.
   - The approval is not proof of a person: automation signed in as you, such as an
     agent with your `gh` login, can still give it.
3. In that environment add `APPLE_TEAM_ID`, `APP_STORE_CONNECT_KEY_ID`,
   `APP_STORE_CONNECT_ISSUER_ID` and `APP_STORE_CONNECT_API_KEY` (the `.p8` text). Do
   not copy the macOS release key: see
   [ADR-316](../specs/adrs/316_testflight-builds-sign-after-building-with-their-own-key.md).

To ship: [Actions → iOS TestFlight](https://github.com/scottopell/phoenix-ide/actions/workflows/ios-testflight.yml)
→ Run workflow on `main`. Start with `validate`, which uploads nothing but may create a
certificate and profile. Then run `upload`. One job builds without secrets; the second
waits for your approval, then signs. Each waits for its own macOS runner, which has
recently taken from seconds to 20 minutes, so allow up to an hour before Apple's
processing.

The commit must be the head of `main`, also when the second job starts, so a merge in
between means dispatching again. It needs a passing iOS CI run for the same iOS
sources. In **Apple Main**, both simulator jobs must pass for the same inputs. If
validation failed or did not finish, rerun the affected Apple Main run. A PR's
`ci:ios` result doesn't qualify a TestFlight upload.

### Replacing a development install

iOS upgrades an app in place, keeping its data, when the bundle ID and the team are
the same.

- A development build from before 2026-09-07 is `com.phoenix.mobile`, **a different
  app**. TestFlight installs beside it and nothing carries over. Open the old app
  and send everything that is queued before you delete it.
- A development build of `com.scottopell.phoenix-ide` signed by the same team should
  be upgraded in place, with its queue, cache, password and pin. Nobody has tried it
  on a device, so send queued messages first anyway.
- The same bundle ID from another team cannot be upgraded: delete it first, which
  deletes its queue.

Never delete the app, clear its cache or sign out while messages are queued. All
three discard them.

### Reaching prod from the phone

- Install Tailscale on the phone and sign in to the same tailnet. Server URL:
  `https://<host>.<tailnet>.ts.net:8031`. The password needs `https`.
- Prod's certificate must name that host (`PHOENIX_TLS_HOSTS`). The app accepts a
  self-signed chain but still checks the host name and dates.
- The first connection pins the certificate. A renewed or reissued one is refused
  until Settings → Security → Forget pin. Do the first connection on a network you
  trust.
- There is no push. Nudges come from background refresh, which iOS runs when it
  chooses, at most every 15 minutes and often much less, and not after you
  force-quit the app or in Low Power Mode. Queued messages are sent when the app is
  open, not in the background.

## Testing

```bash
cd ios/PhoenixMobile
xcodegen generate
xcodebuild test -project PhoenixMobile.xcodeproj -scheme PhoenixMobile \
  -destination 'platform=iOS Simulator,name=iPhone 16'
```

CI runs that unit-test scheme plus a separate no-server fixture UI scheme on a
macOS runner. Main runs them for iOS input changes; PRs request them with `ci:ios`.
The Linux-based `./dev.py check` lanes cannot cover Swift. See
[Apple checks in GitHub Actions](../docs/apple-ci.md).

The DEBUG-only fixture harness launches deterministic transcript/state screens
without creating `AppModel`, starting sessions, touching persistence, or
opening network connections. Run the fixture UI tests separately from live UIQA:

```bash
cd ios/PhoenixMobile
xcodegen generate
xcrun simctl boot 'iPhone 16' 2>/dev/null || true
xcrun simctl bootstatus 'iPhone 16' -b
xcodebuild test -project PhoenixMobile.xcodeproj -scheme PhoenixMobileFixtures \
  -destination 'platform=iOS Simulator,name=iPhone 16' \
  CODE_SIGNING_ALLOWED=NO \
  CODE_SIGN_IDENTITY=''
```

The opt-in live-server UI journey keeps its own scheme so normal CI and
fixture UI tests never depend on a running Phoenix instance. Start an
auth-disabled dev server with `PHOENIX_ENABLE_MOCK_MODEL=1`, then run:

```bash
cd ios/PhoenixMobile
xcodegen generate
xcrun simctl boot 'iPhone 16' 2>/dev/null || true
xcrun simctl bootstatus 'iPhone 16' -b
xcrun simctl uninstall 'iPhone 16' com.scottopell.phoenix-ide 2>/dev/null || true
xcodebuild test -project PhoenixMobile.xcodeproj -scheme PhoenixMobileUIQA \
  -destination 'platform=iOS Simulator,name=iPhone 16' \
  PHOENIX_UI_TEST_SERVER_URL_VALUE=https://127.0.0.1:<port> \
  PHOENIX_UI_TEST_CWD_VALUE=/tmp
```

The uninstall only clears Phoenix from that simulator, making the first-run
TLS setup deterministic on every run.

The native UI test sends events directly to the Simulator through XCUITest;
it does not take over the Mac's mouse or keyboard. It covers first-run
self-signed TLS setup, explicit mock-model conversation creation, optimistic
send reconciliation without duplicate bubbles, and cold-launch persistence.

**The testing pattern:** pure components get *contract tests* — one test
per rule of the contract they implement, named after that rule. One focused
XCUITest covers the highest-risk live UI journey; the remaining views stay
outside the unit suite. Representative exemplars:

- `Tests/SSEParserTests.swift` — contract: the SSE wire format.
- `Tests/OutboxTests.swift` — contract: the delivery rules in
  `specs/user_message_queue/user_message_queue.allium` (+ REQ-IOS-002
  deviations). Persistence runs for real against a per-test temp
  directory via the `DiskStore.baseDirectory` seam.
- `Tests/ConversationSessionReducerTests.swift` — event ordering, turn-close,
  and hard-delete behavior at the session boundary.
- `Tests/DiskStoreVersioningTests.swift` — upgrade/downgrade protection for
  every durable store.

When adding logic, keep it out of views and in a pure type or an explicit
session boundary so it can be tested this way. High-value remaining cases
include broader `PhoenixEvent` init/pending-replay decoding and sequence-floor
fuzzing.

## How offline works

| Concern | Mechanism |
|---|---|
| Navigate & read offline | Conversation list + per-conversation snapshots cached as JSON under Application Support; rendered before any network I/O |
| Queue messages offline | Outbox per conversation, persisted to disk *before* the send is attempted; survives app restarts |
| No duplicate sends | The queue entry's local id **is** the `message_id` the server deduplicates on, so retries/resends are idempotent |
| Auto-delivery | Outbox drains on connectivity restore (`NWPathMonitor`), SSE reconnect, app foreground, and turn completion |
| Spotty streaming | SSE reconnect with exponential backoff + jitter; every reconnect gets a fresh `init` snapshot including the server's replay ring (`pending_events`), so a mid-turn reconnect resumes the in-flight view instead of blanking |
| Sending mid-turn | Server accepts it as a steering message; the entry shows "queued for after current turn" until it lands in history |
| Hard failures | A definitive server rejection marks the entry failed with Retry/Discard; transport failures never fail an entry, they just wait |

The outbox implements the same delivery contract as the web UI
(`specs/user_message_queue/user_message_queue.allium`); iOS-specific
deviations are recorded in `specs/ios_client/requirements.md`.

## Code map

```
PhoenixMobile/Sources/
  PhoenixMobileApp.swift    App entry; scene-phase resync hooks
  AppModel.swift            Settings (Keychain/UserDefaults), API + session ownership
  Support/
    JSONValue.swift         Generic JSON tree for polymorphic wire payloads
    Keychain.swift          Password storage
    CertPinStore.swift      Trust-on-first-use certificate pin (self-signed TLS)
    ConnectivityMonitor.swift  NWPathMonitor -> offline banner + drain triggers
    DiskStore.swift         Versioned atomic JSON persistence — read the
                            versioning rule in its header before changing
                            any persisted struct
    ImageProcessing.swift   Picked photos -> bounded JPEG ImagePayload
    AttentionMonitor.swift  STOPGAP nudge tier: BGAppRefresh list diff ->
                            local notifications. Deleted (not extended)
                            when server-side APNs lands (tasks/20004)
    BackgroundRefresh.swift BGTaskScheduler plumbing for the stopgap tier
  API/
    Models.swift            Wire types (Conversation, Message, envelopes)
    PhoenixAPI.swift        REST client, Bearer auth, self-signed trust delegate
    SSE.swift               Byte-level SSE parser + PhoenixEvent decoding
    ConversationState.swift Typed state decode with .other/.unknown fallback
  Store/
    Outbox.swift            Persistent offline message queue (the contract)
    ConversationAction.swift  Action seam: online-only vs outboxed policy axis
    ConversationListStore.swift  Cached conversation list
    ConversationSession.swift    Per-conversation reducer + SSE loop + drains
  Views/                    SwiftUI screens (list, conversation, composer, setup…)
    ToolViews.swift         Per-tool native renderers (bash, think) + dispatch;
                            unknown tools fall back to the generic JSON cards
    StateViews.swift        Typed-state detail dispatch (working detail,
                            needs-action cards, error card + dismiss)
    QuestionCard.swift      In-app question answering (single/multi select,
                            Other text, dismiss) — TaskApprovalCard's sibling
    AttachmentViews.swift   Base64 image rendering with visible decode
                            fallback; strips for messages + tool results
```
