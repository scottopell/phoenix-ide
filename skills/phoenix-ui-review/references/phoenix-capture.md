# Phoenix capture paths

Read [Phoenix's vision](../../../VISION.md) and the applicable feature requirements before judging whether presentation supports the intended task. Phoenix values a readable conversation, durable work, inspectable harness state, and progressive disclosure. A proposal to hide information should account for how the user would recover it when needed.

## Start the inventory

Reconcile this starting list with the current build and navigation. Record access or environment gaps in the report.

| Surface | Starting points |
| --- | --- |
| Web, desktop and narrow | Navigation, sidebar and conversation list, new conversation, transcript and scroll controls, composer and attachments, ongoing work and approval, tool results, context and model controls, settings, terminal, files and diffs, PR review, and coordinator views |
| Native iOS | Setup and settings, conversation list and actions, new conversation, transcript and tool or question cards, composer and attachments, sheets and safe areas, keyboard and large text, and offline, queued, or reconnecting states |
| Host-specific views | Inspect a native wrapper or installed web app where its chrome, windowing, safe area, or inputs change the result. Record which host was exercised. A narrow web viewport covers responsive web only. |

## Obtain reproducible renders

- **Web fixtures.** Start with `./dev.py qa --help` for available capture commands and check `ui/src/stories/` and `ui/src/fixtures/` for additional states. If a capture script blocks exploration, open the story directly and record which checks the alternate capture supports. Follow the [Ladle fixture skill](../../phoenix-ladle-fixture/SKILL.md) if a repair needs a durable fixture that does not already exist.
- **Web app.** Follow the repo's `./dev.py` workflow and use the browser tooling available in the harness. Prefer an isolated dev instance and representative seeded data for end-to-end checks. Confirm shell-level findings in the assembled app, especially overlays, responsive layout, navigation, and scroll ownership.
- **Native iOS.** Follow the [iOS README](../../../ios/README.md) for build, Simulator, `PhoenixMobileFixtures` and live `PhoenixMobileUIQA` instructions. Use the fixture harness for deterministic states and the app on a disposable Simulator for interaction and full-screen composition. Use real-device evidence when the claim depends on hardware, the installed app, or behavior the Simulator cannot establish.
- **Evidence.** Record the precise URL, story, or launch inputs and interaction steps, plus viewport or device, theme and relevant font or keyboard settings. Confirm the resolved CSS viewport or device settings and the actual rendered state before comparing captures. Capture the full composition and use detail crops only where needed. Keep test data and evidence paths stable across before and after. Label fixture evidence when the same state could not be reached in the assembled app.
