# Voice input

I want to speak into an editable message without starting a voice conversation or giving up control of what gets sent.

### REQ-VOICE-001: Choose where audio goes

Phoenix SHALL offer a recording destination only when the client can capture audio and the destination explicitly supports the speech model. The choice SHALL name the model and processing location, independent of chat. The connected-host route SHALL require an authenticated owner, explicit host enablement, and an available local speech runtime and weights. Neither a chat plan, peer trust nor host proximity grants speech access. Phoenix SHALL NOT silently switch routes, download models without an explicit user action or forward a clip to another destination. The selected model and processing location SHALL be bound together for capture and retry. If a remembered choice becomes unavailable, Phoenix SHALL name it as unavailable and require an explicit replacement. An unavailable route SHALL NOT enable recording. The microphone SHALL start a valid remembered buffered choice in one action, or the sole eligible choice on first use after discovery. A separate control SHALL offer model selection and recovery without intercepting ordinary recording. Browser speech is a separately selected live mode under REQ-VOICE-011, not a model in this catalog.

### REQ-VOICE-002: Capture feedback

For a Phoenix-buffered clip, with microphone permission Phoenix SHALL show stable elapsed time, a speech-responsive waveform that settles to quiet at silence, and accessible Stop & transcribe, Pause and Discard controls. Provide a reduced-motion presentation. The recorder SHALL occupy the empty editor’s space but keep a populated draft, selection and attachments in context. Capture SHALL remain in the foreground without a fixed session length. The model and location SHALL remain visible without extra transmission dialogs. Only This Mac may produce incremental previews before Stop. The connected host SHALL receive no buffered audio before explicit Stop or an explicit request to transcribe a saved take. Native microphone permission is required regardless of destination.

### REQ-VOICE-003: Review

A successful result SHALL be a single editable change, never an automatic message or agent action. Only explicit Send or Steer submits the draft. Submission SHALL be unavailable while a dictation is unresolved. The ordinary text and attachment submission and rejection rules apply after insertion.

### REQ-VOICE-004: Stop, keep and discard

Stop SHALL release capture immediately, drain pending samples and request final text from the selected destination. Pause SHALL stop capture without sending; Resume SHALL require explicit action and retain the saved audio. Escape SHALL release capture, interrupt outstanding work where possible and keep buffered speech without transcribing, sending, changing the draft or stopping an agent. Discard SHALL stop the microphone before confirmation. When a take or recognized text could be lost, including paused, processing and saved takes, require explicit confirmation with a non-destructive default. Escape in the prompt SHALL retain the take without resuming. Empty input SHALL NOT require confirmation. Ignore late results after retirement. A late permission grant SHALL NOT start abandoned capture. Clicking outside SHALL NOT submit audio.

### REQ-VOICE-005: Failure and privacy

Phoenix SHALL explain permission, interruption, unavailable destination, empty speech and request failures without logging speech or transcription. On retryable failure it SHALL offer explicit retry of the same clip on the same route or discard. It SHALL NOT queue recordings for background delivery. The capture device SHALL keep interrupted audio available for explicit recovery, local export or discard rather than expiring it on a timer. Successful insertion and intentional discard SHALL remove local recording data. Storage or quota failure SHALL stop capture and identify incomplete audio. Recovery SHALL NOT run automatically or silently switch models, servers or locations. Unavailable dictation SHALL NOT disable ordinary input.

### REQ-VOICE-006: Edit at the selection

Insert at the captured caret or replace the selected text, preserving surrounding text, attachments, annotations and focus intent. An untouched draft without a selection uses its end. Offer one undo that restores the prior text and selection only while that edit is still current. If the draft changed, offer explicit insertion at the current selection or discard rather than overwriting edits.

### REQ-VOICE-007: Mobile and interruptions

Controls SHALL be touch and keyboard accessible without requiring the software keyboard. Rotation alone SHALL NOT restart recording. Backgrounding, loss of microphone, suspension or storage exhaustion SHALL release capture and offer explicit transcription of usable buffered speech or discard; never resume automatically.

### REQ-VOICE-008: Composer ownership

Only the originating composer lifetime and current recording attempt may accept a result. Sending, cancellation, navigation and replacement SHALL invalidate obsolete callbacks. [REQ-IR-009](../inline-references/requirements.md#req-ir-009-recover-a-late-expansion-rejection-without-replacing-new-work) SHALL restore rejected text as ordinary text only when eligible and never replace another recording, a newer edit or attachments.

### REQ-VOICE-009: Connected host contract

On the owner API, `GET /api/dictation` SHALL return `{ "models": [...], "reusable": [...] }` containing only explicitly enabled, locally loadable speech model IDs. The connected host and This Mac advertise their own subsets of `whisper-large-v3-turbo`, `whisper-large-v3`, `cohere-transcribe-03-2026` and `whisper-large-v3-turbo-gguf`. Unknown entries SHALL NOT become choices. `POST /api/dictation?model=<id>` SHALL require the exact enabled ID and SHALL NOT infer a default. It accepts only mono, 16 kHz signed little-endian PCM16 (`application/octet-stream`, 1–400000 whole samples for GGUF and 1–960000 for MLX) and returns `{ "text": string }` on success. Responses SHALL NOT be cached. The host SHALL bound concurrent work and processing time, validate the destination again and fail closed. The host SHALL NOT retain audio or transcription results, include them in chat requests, traces or error bodies. The request bound SHALL NOT impose a session limit.

### REQ-VOICE-010: This Mac

When the macOS app is attached to a remote deployment it MAY offer an explicitly enabled Mac-local speech model. Only the active authenticated primary document at the configured origin SHALL have access. Navigation or connection retirement SHALL invalidate old work. The model choice SHALL distinguish This Mac from the connected host and bind capture and retry to the same destination. When This Mac is selected Phoenix SHALL send no audio to the connected host. The page SHALL NOT supply executable paths, model paths or process options. A failed or missing bridge SHALL NOT result in an HTTP audio request.

### REQ-VOICE-011: Explicit legacy browser speech

Where browser recognition is supported the web client MAY offer it separately from Phoenix recording. Starting recognition SHALL require an explicit action labeled with the browser service and its live behavior. It SHALL NOT add a confirmation dialog. It SHALL NOT be preselected, invoked as fallback, receive a buffered clip or make a Phoenix audio request. This live service owns microphone capture and has no Phoenix waveform, retained clip or retry. Stop SHALL apply only final text to the original editable draft under REQ-VOICE-003/006/008. Escape and interruptions SHALL stop recognition, prevent late results from editing the draft and offer any already finalized text for review. Never promise to recover browser-managed audio.

### REQ-VOICE-012: Native Mac model settings

The Mac app SHALL let the user enable, verify and disable local models independently of server settings. Discovering an interpreter or snapshot location SHALL NOT authorize execution. Only user-selected local models that load successfully may replace a working configuration. Saving SHALL retire microphone and retry attempts for the prior local configuration without interrupting connected-host recordings, persist across connections, revoke work from the superseded configuration and refresh the authenticated primary document without reconnecting the server. Turning off all local models SHALL override launch-time choices. Local paths SHALL remain native to the app. Using an existing model SHALL NOT require microphone access, a model download or a change to the connected host.

### REQ-VOICE-013: Recoverable takes and provisional text

A buffered take SHALL use bounded capture memory and bounded, serial model input. Store ordered samples and completed ranges privately on the capture device, never in the server workspace or message queue. A reload SHALL recover only the committed prefix, scoped to the originating conversation or new-composer context. Multiple views SHALL NOT process the same take concurrently. Transcription SHALL prefer pauses, preserve sample order, mark uncertain seams for review and never skip a non-silent unrecognized range without an explicit user decision. A retry SHALL resume after the completed prefix without replaying it into the result. An in-flight preview SHALL be replaceable and SHALL NOT become part of the final draft. A recovered, incomplete or conflicted take SHALL require explicit insertion. The user SHALL be able to keep a failed take without blocking ordinary input.

### REQ-VOICE-014: Local model selection

The native Mac settings SHALL offer Cohere Transcribe March 2026 (English) and Whisper large-v3 Turbo GGUF. The app SHALL discover compatible local snapshots without launching a third-party app, executing user-supplied code on discovery, or writing to a shared cache. Choosing a suggested GGUF SHALL NOT require supplying a runtime location. Only an explicit Download action may fetch the displayed model. Verify its pinned size and SHA-256 before publishing a complete file in the app-owned directory. A cancelled or failed download SHALL NOT replace usable weights or activate a model. Local choices are distinct from host opt-in. Unsupported weights, invalid input, decoder truncation and repetition errors SHALL NOT produce a successful transcript.

### REQ-VOICE-015: Reusable worker

The app and Mac server SHALL run the bundled GGUF engine as a child of the signed Phoenix executable, before server configuration or logging. Use bounded, length-prefixed pipes, require a positive model-specific acknowledgment, and never send transcript text or PCM to logs. Reuse the loaded model only within the same processing lifetime, destination and model. Keep previews provisional; finalization SHALL decode the tail again. A cancelled, incomplete or failed exchange SHALL NOT be reused. End and loss of authority SHALL retire the worker; abandoned idle sessions SHALL expire without discarding recorded audio. Only explicitly advertised reusable models support warmup.

A web composer MAY send an authenticated empty POST with `X-Phoenix-Dictation-Action: prepare` and a fresh `X-Phoenix-Dictation-Take` UUID to the selected connected host during capture. The same model and UUID SHALL identify subsequent audio requests and bodyless `end`. Control requests SHALL NOT include audio; a control failure SHALL NOT interrupt recording. A later processing lifetime SHALL use a different UUID. This Mac SHALL perform these operations via its verified native bridge only. Never send local-model PCM, previews, identifiers or control requests to a workspace. Only final text may be offered for insertion. Send remains explicit.
