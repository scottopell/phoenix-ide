# ADR-410: Reuse the signed Phoenix executable for a recording’s GGUF session

- **Status:** Accepted
- **Date:** 2026-12-30
- **Affects:** REQ-VOICE-001, REQ-VOICE-009, REQ-VOICE-010, REQ-VOICE-012–015, REQ-DESKTOP-REL-003

## Context

Desktop users select speech models, not native build tools. The Mac app and standalone server ship the same verified Apple Silicon executable. Compatible GGUFs may already exist in the user’s Hugging Face cache. Reloading a model for every preview and final range adds latency, but a resident model service would need its own lifecycle, authentication and distribution.

## Options considered

1. A separate C++ executable per range needs manual installation or another signed artifact. It cannot reuse its model after exit.
2. Link the inference engine into the clients and run it in-process. This complicates cancellation and puts model faults in the server and app processes.
3. Use a private mode of the existing signed executable. Its Rust binding drives the native transcribe.cpp library and Metal. It can keep the model alive for one recording, fail independently, and be killed on retirement.

## Decision

Choose the third option for GGUF, without removing the separate MLX snapshot support. Use one framed pipe per active worker, one request at a time, bounded input and output and no stderr capture. An authenticated host can prepare a model on Record without receiving any audio. This Mac does not involve the remote host. Random worker-lifetime IDs are not journal IDs or credentials. Rotate them on resume and retry. A busy or failed worker does not authorize routing elsewhere.

## Consequences

The Apple Silicon server binary contains the engine and carries the notices. It is signed and verified as the same standalone and embedded helper under the existing release contract. Platform dependencies and build time increase on macOS. Ordinary configuration uses approved model names. A user-initiated download verifies fixed size and digest before atomic installation. Existing shared cache files are read in place and remain under their owner's control. No weights are distributed with Phoenix.
