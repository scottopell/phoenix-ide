import { useState, useEffect, useRef, useCallback } from 'react';
import { api, ApiResponseError, ExpansionError } from '../api';
import { subscribeModels } from '../modelsPoller';
import type { ProductCreationWorkspace } from '../generated/ProductCreationWorkspace';
import type { CreateProductConversationRequest, ImageData, ModelEffort, ModelsResponse, ProductConversationCreationObservation, RecentManagementRootSuggestion } from '../api';
import type { DirStatus } from '../components/SettingsFields';
import type { ManagedProject } from '../components/Projects/ManagedProjects';
import {
  activeProductCreationRequestId,
  activateProductCreationRequest,
  clearProductCreationRequest,
  clearActiveProductCreationRequestId,
  bindFreshProjectIntent,
  listFreshProjectRecoveries,
  saveFreshProjectRecovery,
  creationRequestId,
  pauseProductCreationRequest,
  readProductCreationRequest,
  storeProductCreationRequest,
} from '../productCreationStore';
import type { FreshProjectRecovery, PendingCreationRequest } from '../productCreationStore';
import { SUPPORTED_IMAGE_TYPES, processImageFiles } from '../utils/images';

import { generateUUID } from '../utils/uuid';
import { createAccessPlanOverride, findModel, resolvePlanRoute } from '../accessPlans';
import { LAST_CWD_KEY, clearNewConversationDraft, clearManagedRecoveryDraft, clearPublishedManagedRecoveryDraft, readManagedRecoveryDraft, readNewConversationDraft, writeNewConversationDraft, writeRecoveryDraft } from '../newConversationDraft';

const LAST_MODEL_KEY = 'phoenix-last-model';
const DRAFT_LLM_LANGUAGE_KEY = 'phoenix-create-llm-language';
const CREATION_OBSERVATION_INTERVAL_MS = 2000;

function effortSupportedByModel(
  models: ModelsResponse | null,
  modelId: string | null,
  effort: ModelEffort | null,
  accessPlan: string | null = null,
): boolean {
  if (!effort) return true;
  const model = findModel(models, modelId);
  const capabilities = model ? resolvePlanRoute(model, accessPlan).effort_capabilities : undefined;
  return capabilities?.support === 'supported' && capabilities.levels.includes(effort);
}

export function reconcileSubscribedModelSelection(
  modelsData: ModelsResponse,
  previousModel: string | null,
  previousEffort: ModelEffort | null,
  previousAccessPlan: string | null = null,
): { selectedModel: string | null; selectedEffort: ModelEffort | null } {
  const selectedModel = modelsData.models.length === 0
    ? null
    : previousModel && modelsData.models.some((model) => model.id === previousModel)
      ? previousModel
      : modelsData.default;
  const accessPlan = selectedModel === previousModel ? previousAccessPlan : null;
  return {
    selectedModel,
    selectedEffort: effortSupportedByModel(modelsData, selectedModel, previousEffort, accessPlan)
      ? previousEffort
      : null,
  };
}

function isDefiniteCreationRejection(error: unknown): boolean {
  return error instanceof ExpansionError
    || (error instanceof ApiResponseError
      && error.status >= 400 && error.status < 500
      && error.status !== 408 && error.status !== 425 && error.status !== 429);
}

function immutableCreationIntent(request: Omit<CreateProductConversationRequest, 'request_id'>): string {
  return JSON.stringify({
    cwd: request.cwd,
    objective: request.objective,
    model: request.model,
    effort: request.effort,
    llm_language: request.llm_language,
    images: request.images ?? [],
    ...(request.access_plan ? { access_plan: request.access_plan } : {}),
    ...(request.workspace === 'use_this_checkout' ? { workspace: request.workspace } : {}),
  });
}

function acceptedCreation(active: PendingCreationRequest, productConversationId: string): PendingCreationRequest {
  if (active.kind !== 'accepted' && active.managedProjectId) {
    return { version: 3, kind: 'managed-accepted', request: active.request, managedProjectId: active.managedProjectId, ...(active.expectedRoots ? { expectedRoots: active.expectedRoots } : {}), productConversationId };
  }
  return { version: 3, kind: 'accepted', requestId: creationRequestId(active), productConversationId };
}

export function useCreateConversation(navigate: (path: string) => void) {
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => { mountedRef.current = false; };
  }, []);
  const [initialActiveRequestId] = useState(activeProductCreationRequestId);
  const [requestId, setRequestId] = useState(() => initialActiveRequestId ?? readManagedRecoveryDraft()?.successor ?? generateUUID());
  const [selectedLlmLanguage, setSelectedLlmLanguage] = useState<string>(() => {
    try { return localStorage.getItem(DRAFT_LLM_LANGUAGE_KEY) ?? 'phoenix-native'; } catch { return 'phoenix-native'; }
  });
  const replayIntentRef = useRef<string | null>(null);
  const [homeDir, setHomeDir] = useState<string>('');
  const [cwd, setCwd] = useState(() => localStorage.getItem(LAST_CWD_KEY) || '');
  const [managedProject, setManagedProject] = useState<ManagedProject | null>(null);
  const [managedSelectionStale, setManagedSelectionStale] = useState(false);
  const [recoverySelectionRequired, setRecoverySelectionRequired] = useState(() => readManagedRecoveryDraft() !== null);
  const [recoverySelectionVersion, setRecoverySelectionVersion] = useState(0);
  const [freshProjectRecoveries, setFreshProjectRecoveries] = useState<FreshProjectRecovery[]>([]);
  const selectedRecoveryId = useRef<string | null>(null);
  const selectManagedProject = (project: ManagedProject | null) => {
    const marker = readManagedRecoveryDraft();
    selectedRecoveryId.current = project && marker?.requestId ? marker.requestId : null;
    if (!project || !managedProject || project.id !== managedProject.id
      || project.checkout_one !== managedProject.checkout_one
      || project.checkout_two !== managedProject.checkout_two
      || project.shared_folder !== managedProject.shared_folder) {
      setSelectedWorkspace('managed_worktree');
    }
    setManagedProject(project);
    setManagedSelectionStale(false);
    setRecoverySelectionRequired(marker !== null && (!project || !marker.requestId));
    if (project) {
      setCwd(project.checkout_one);
    }
  };
  const [dirStatus, setDirStatus] = useState<DirStatus>(() =>
    localStorage.getItem(LAST_CWD_KEY) ? 'exists' : 'checking'
  );
  const [isGitDir, setIsGitDir] = useState<boolean | null>(null);
  const [selectedWorkspace, setSelectedWorkspace] = useState<ProductCreationWorkspace>(() => 'managed_worktree');
  // Sharing a checkout only means something for a directory known to be one.
  const workspace: ProductCreationWorkspace = managedProject || isGitDir === true ? selectedWorkspace : 'managed_worktree';
  const [models, setModels] = useState<ModelsResponse | null>(null);
  const [selectedModel, setSelectedModel] = useState<string | null>(() => localStorage.getItem(LAST_MODEL_KEY));
  const [selectedEffort, setSelectedEffort] = useState<ModelEffort | null>(() => null);
  // null = the selected model's routing default plan.
  const [selectedAccessPlan, setSelectedAccessPlan] = useState<string | null>(() => null);
  const selectedAccessPlanRef = useRef<string | null>(selectedAccessPlan);
  selectedAccessPlanRef.current = selectedAccessPlan;
  const [showAllModels, setShowAllModels] = useState(false);
  const [draft, writeDraft] = useState(readNewConversationDraft);
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const draftRevision = useRef(0);
  const recoveryDraftRestoreReady = useRef(false);
  const recoveryDraftEdited = useRef(false);
  const suppressEmptyDraftWrite = useRef(false);
  const setDraft = useCallback((next: string) => {
    draftRevision.current += 1;
    recoveryDraftEdited.current = true;
    writeDraft(next);
  }, []);
  const [images, setImages] = useState<ImageData[]>(() => []);
  const [files, setFiles] = useState<File[]>([]);
  const [isDragOver, setIsDragOver] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [observedRequest, setObservedRequest] = useState<PendingCreationRequest | null>(null);
  const activeRequestRef = useRef<PendingCreationRequest | null>(null);
  const submissionInFlightRef = useRef(false);
  const [creationObservation, setCreationObservation] = useState<ProductConversationCreationObservation | null>(null);
  const [observationVersion, setObservationVersion] = useState(0);
  const [creating, setCreating] = useState(initialActiveRequestId !== null);
  const navigateRef = useRef(navigate);
  navigateRef.current = navigate;
  const [recentManagementRootSuggestions, setRecentManagementRootSuggestions] = useState<RecentManagementRootSuggestion[]>([]);

  const selectedModelRef = useRef(selectedModel);
  const selectedEffortRef = useRef(selectedEffort);
  const selectModel = useCallback((model: string | null) => {
    if (selectedModelRef.current !== model) {
      selectedAccessPlanRef.current = null;
      setSelectedAccessPlan(null);
    }
    selectedModelRef.current = model;
    setSelectedModel(model);
  }, []);
  const selectEffort = useCallback((effort: ModelEffort | null) => {
    selectedEffortRef.current = effort;
    setSelectedEffort(effort);
  }, []);

  const hydrateRecovery = useCallback((request: CreateProductConversationRequest, objective: string | undefined) => {
    if (objective !== undefined) writeDraft(objective);
    setCwd(request.cwd);
    setSelectedLlmLanguage(request.llm_language ?? 'phoenix-native');
    setSelectedWorkspace(request.workspace ?? 'managed_worktree');
    selectModel(request.model);
    selectEffort(request.effort ?? null);
    selectedAccessPlanRef.current = request.access_plan ?? null;
    setSelectedAccessPlan(request.access_plan ?? null);
    setImages(request.images ?? []);
  }, [selectEffort, selectModel]);

  useEffect(() => {
    selectedModelRef.current = selectedModel;
  }, [selectedModel]);
  useEffect(() => {
    selectedEffortRef.current = selectedEffort;
  }, [selectedEffort]);

  useEffect(() => {
    if (!initialActiveRequestId) return;
    let active = true;
    void readProductCreationRequest(initialActiveRequestId)
      .then(async (pending) => {
        if (!active) return;
        if (!pending) {
          clearActiveProductCreationRequestId(initialActiveRequestId);
          if (!active) return;
          setRequestId(generateUUID());
          setCreating(false);
          return;
        }
        activeRequestRef.current = pending;
        if (pending.kind === 'uncertain') {
          setSelectedLlmLanguage(pending.request.llm_language ?? 'phoenix-native');
          setSelectedWorkspace(pending.request.workspace ?? 'managed_worktree');
          replayIntentRef.current = immutableCreationIntent(pending.request);
        }
        if (pending.kind === 'paused') {
          hydrateRecovery(pending.request, draftRevision.current === 0 ? pending.request.objective : undefined);
          setError(pending.guidance);
          setCreating(false);
          setObservedRequest(pending);
        } else setObservedRequest(pending);
      })
      .catch((storageError: unknown) => {
        if (!active) return;
        setError(`Unable to restore this tab's creation request; no new request will be sent. ${storageError instanceof Error ? storageError.message : ''}`);
      });
    return () => { active = false; };
  }, [initialActiveRequestId, hydrateRecovery]);

  useEffect(() => {
    let active = true;
    void listFreshProjectRecoveries().then((recoveries) => {
      if (!active || activeRequestRef.current || creating || readManagedRecoveryDraft()) return;
      setFreshProjectRecoveries(recoveries);
      if (recoveries.length > 0) setError('A Project recovery is available. Choose it explicitly to continue; your ordinary draft is unchanged.');
    }).catch((error: unknown) => {
      if (active) setError(`Unable to find saved Project recovery. No request was sent. ${error instanceof Error ? error.message : ''}`);
    });
    return () => { active = false; };
  }, [creating, selectEffort, selectModel, setDraft]);

  const selectFreshProjectRecovery = useCallback((recovery: FreshProjectRecovery) => {
    if (readManagedRecoveryDraft() || activeRequestRef.current || submissionInFlightRef.current) {
      setError('Another creation recovery is open. Resolve it before opening another.');
      return;
    }
    recoveryDraftEdited.current = false;
    if (recovery.kind === 'paused') {
      try {
        activateProductCreationRequest(recovery.request.request_id);
        writeRecoveryDraft(recovery.request.objective, recovery.request.request_id);
      } catch (storageError) {
        setError(`Unable to open the paused Project request. No request was sent. ${storageError instanceof Error ? storageError.message : ''}`);
        return;
      }
      activeRequestRef.current = recovery;
      setObservedRequest(recovery);
      setRequestId(recovery.request.request_id);
      setManagedProject(null);
      setRecoverySelectionRequired(true);
      hydrateRecovery(recovery.request, recovery.request.objective);
      setFreshProjectRecoveries([]);
      setError(recovery.guidance);
      return;
    }
    if (recovery.kind === 'uncertain') {
      try { activateProductCreationRequest(recovery.request.request_id); }
      catch (storageError) { setError(`Unable to open this request. No request was sent. ${storageError instanceof Error ? storageError.message : ''}`); return; }
      activeRequestRef.current = recovery;
      setObservedRequest(recovery);
      setRequestId(recovery.request.request_id);
      setCreating(true);
      setFreshProjectRecoveries([]);
      return;
    }
    const originalRequestId = recovery.request.request_id;
    const successorRequestId = recovery.successorRequestId;
    try {
      writeRecoveryDraft(recovery.request.objective, originalRequestId, successorRequestId);
    } catch (storageError) {
      setError(`Unable to open the Project recovery draft. ${storageError instanceof Error ? storageError.message : ''}`);
      return;
    }
    recoveryDraftRestoreReady.current = true;
    selectedRecoveryId.current = originalRequestId;
    setRecoverySelectionRequired(true);
    setRequestId(successorRequestId);
    hydrateRecovery(recovery.request, recovery.recoveryDraftObjective ?? recovery.request.objective);
    setFreshProjectRecoveries([]);
    setError(null);
  }, [hydrateRecovery]);

  useEffect(() => {
    const marker = readManagedRecoveryDraft();
    if (!marker) { recoveryDraftRestoreReady.current = true; return; }
    if (marker.launchedProductId) { recoveryDraftRestoreReady.current = true; return; }
    recoveryDraftRestoreReady.current = false;
    let active = true;
    const matchesMarker = () => {
      const current = readManagedRecoveryDraft();
      return current?.requestId === marker.requestId && current.successor === marker.successor
        && current.startOverObjective === marker.startOverObjective;
    };
    void readProductCreationRequest(marker.requestId).then(async (pending) => {
      if (!active || !matchesMarker()) return;
      const recovery = marker.successor ? await readProductCreationRequest(marker.successor) : null;
      if (!active || !matchesMarker()) return;
      const request = pending && pending.kind !== 'accepted' ? pending.request
        : recovery?.kind === 'recovery-ready' || recovery?.kind === 'paused' ? recovery.request
        : recovery?.kind === 'uncertain' ? recovery.recoveryOriginalRequest : undefined;
      const accepted = recovery?.kind === 'managed-accepted' || recovery?.kind === 'accepted';
      if (accepted || (!request && (marker.successor !== undefined || (marker.startOverObjective === undefined && marker.editObjective === undefined)))) {
        const observedId = marker.successor ?? marker.requestId;
        const observation = await api.getProductConversationCreation(observedId);
        if (!active || !matchesMarker()) return;
        if ((observation.kind !== 'published' && observation.kind !== 'historical_published') || observation.request_id !== observedId) throw new Error('The saved Project recovery is not yet published. Reopen it to check again.');
        const unsentEdit = draftRevision.current !== 0 ? draftRef.current : marker.editObjective;
        if (unsentEdit !== undefined) {
          writeRecoveryDraft(unsentEdit, marker.requestId, undefined, true, false, observation.product_conversation_id, observation.kind === 'published' ? observation.canonical_route : undefined);
        } else {
          clearPublishedManagedRecoveryDraft(observedId);
          if (readManagedRecoveryDraft() !== null) throw new Error('Unable to clear the completed Project recovery marker.');
        }
        recoveryDraftRestoreReady.current = true;
        setRecoverySelectionRequired(unsentEdit !== undefined);
        setRecoverySelectionVersion(version => version + 1);
        setRequestId(generateUUID());
        if (draftRevision.current === 0) writeDraft(unsentEdit ?? readNewConversationDraft());
        return;
      }
      if (!request) {
        if ((marker.startOverObjective !== undefined || marker.editObjective !== undefined) && draftRevision.current === 0) writeDraft(marker.startOverObjective ?? marker.editObjective ?? '');
        recoveryDraftRestoreReady.current = true;
        setRecoverySelectionVersion(version => version + 1);
        return;
      }
      const recoveryDraft = recovery && (recovery.kind === 'recovery-ready' || recovery.kind === 'uncertain') ? recovery.recoveryDraftObjective : undefined;
      hydrateRecovery(request, draftRevision.current === 0 ? marker.editObjective ?? marker.startOverObjective ?? recoveryDraft ?? request.objective : undefined);
      recoveryDraftRestoreReady.current = true;
      setRecoverySelectionVersion(version => version + 1);
    }).catch((error: unknown) => {
      if (active && matchesMarker()) setError(`Unable to restore the original Project request. ${error instanceof Error ? error.message : ''}`);
    });
    return () => { active = false; };
  }, [hydrateRecovery]);

  useEffect(() => {
    const unsub = subscribeModels(modelsData => {
      setModels(modelsData);
      const next = reconcileSubscribedModelSelection(
        modelsData,
        selectedModelRef.current,
        selectedEffortRef.current,
        selectedAccessPlanRef.current,
      );
      selectModel(next.selectedModel);
      selectEffort(next.selectedEffort);
    });
    api.getEnv().then(env => {
      setHomeDir(env.home_dir);
      if (!localStorage.getItem(LAST_CWD_KEY)) {
        setCwd(env.home_dir);
      }
    }).catch(console.error);
    api.listRecentManagementRootSuggestions()
      .then((response) => setRecentManagementRootSuggestions(response.suggestions))
      .catch(console.error);
    return () => { unsub(); };
  }, [selectEffort, selectModel]);

  useEffect(() => { localStorage.setItem(LAST_CWD_KEY, cwd); }, [cwd]);
  useEffect(() => { if (selectedModel) localStorage.setItem(LAST_MODEL_KEY, selectedModel); }, [selectedModel]);
  useEffect(() => {
    if (models && !effortSupportedByModel(models, selectedModel, selectedEffort, selectedAccessPlan)) {
      selectEffort(null);
    }
  }, [models, selectedEffort, selectedModel, selectEffort, selectedAccessPlan]);
  useEffect(() => {
    if (!models || selectedAccessPlan === null) return;
    const model = findModel(models, selectedModel);
    if (!model?.access_plans?.some((route) => route.plan === selectedAccessPlan)) setSelectedAccessPlan(null);
  }, [models, selectedModel, selectedAccessPlan]);
  useEffect(() => {
    if (suppressEmptyDraftWrite.current && draft === '') {
      suppressEmptyDraftWrite.current = false;
      return;
    }
    suppressEmptyDraftWrite.current = false;
    const active = activeRequestRef.current;
    const recoveryMarker = readManagedRecoveryDraft();
    if (recoveryMarker) {
      if (!recoveryDraftRestoreReady.current) return;
      if (recoveryDraftEdited.current && (recoveryMarker.successor || recoveryMarker.startOverObjective !== undefined || recoveryMarker.editObjective !== undefined)) {
        try { writeRecoveryDraft(draft, recoveryMarker.requestId, recoveryMarker.successor, !recoveryMarker.successor, true, recoveryMarker.launchedProductId, recoveryMarker.launchedRoute); }
        catch (storageError) { setError(`Unable to save the Project recovery edit. ${storageError instanceof Error ? storageError.message : ''}`); }
      }
      return;
    }
    if (active && active.kind !== 'accepted' && active.managedProjectId) return;
    writeNewConversationDraft(draft);
  }, [draft, recoverySelectionVersion]);

  const releaseCreation = useCallback(async (message: string | null, rotate = true): Promise<boolean> => {
    const active = activeRequestRef.current;
    try {
      if (active) await clearProductCreationRequest(creationRequestId(active));
    } catch (storageError) {
      if (!mountedRef.current || activeRequestRef.current !== active) return false;
      if (active) {
        setObservedRequest(active);
        setCreating(true);
      }
      setError(`Unable to clear creation recovery state; this exact request remains active. ${storageError instanceof Error ? storageError.message : ''}`);
      return false;
    }
    if (!mountedRef.current || activeRequestRef.current !== active) return false;
    activeRequestRef.current = null;
    setObservedRequest(null);
    setCreationObservation(null);
    setCreating(false);
    setError(message);
    if (rotate) {
      setRequestId(generateUUID());
      replayIntentRef.current = null;
    }
    return true;
  }, []);

  const submitCreationRequest = useCallback(async (uncertain: Extract<PendingCreationRequest, { kind: 'uncertain' }>, surfaceExpansionError = false, recovery?: Extract<PendingCreationRequest, { kind: 'paused' }>) => {
    const isCurrent = () => mountedRef.current && activeRequestRef.current === uncertain;
    try {
      const response = uncertain.managedProjectId
        ? await api.createProductConversation(uncertain.request, uncertain.managedProjectId, uncertain.expectedRoots)
        : await api.createProductConversation(uncertain.request);
      if (!isCurrent()) return;
      if (response.request_id !== uncertain.request.request_id) throw new Error('Creation acceptance did not match the submitted request.');
      const accepted = acceptedCreation(uncertain, response.product_conversation_id);
      await storeProductCreationRequest(accepted);
      if (!isCurrent()) return;
      activeRequestRef.current = accepted;
      setObservedRequest(accepted);
    } catch (err) {
      if (!isCurrent()) return;
      if ((recovery || (err instanceof ApiResponseError && (err.code === 'managed_root_unavailable' || err.code === 'managed_recipe_changed'))) && uncertain.managedProjectId && uncertain.expectedRoots) {
        const paused: Extract<PendingCreationRequest, { kind: 'paused' }> = { ...uncertain, kind: 'paused', managedProjectId: uncertain.managedProjectId, expectedRoots: uncertain.expectedRoots, guidance: err instanceof Error ? err.message : 'Unable to retry the original request.' };
        try {
          await pauseProductCreationRequest(paused);
          if (!isCurrent()) return;
          activeRequestRef.current = paused;
          setObservedRequest(paused);
          setDraft(paused.request.objective);
          setError(paused.guidance);
          setCreating(false);
        } catch (storageError) {
          if (!isCurrent()) return;
          activeRequestRef.current = paused;
          setObservedRequest(paused);
          setCreating(false);
          setError(`Unable to update recovery; the previously saved original request remains active. ${storageError instanceof Error ? storageError.message : ''}`);
        }
        return;
      }
      if (isDefiniteCreationRejection(err)) {
        if (uncertain.managedProjectId) {
          const paused: Extract<PendingCreationRequest, { kind: 'paused' }> = {
            ...uncertain,
            kind: 'paused',
            managedProjectId: uncertain.managedProjectId,
            expectedRoots: uncertain.expectedRoots ?? [],
            guidance: err instanceof Error ? err.message : 'Conversation creation was rejected.',
          };
          try {
            if (paused.expectedRoots.length === 0) throw new Error('The saved Project root recipe is missing.');
            await pauseProductCreationRequest(paused);
            if (!isCurrent()) return;
            writeRecoveryDraft(uncertain.request.objective, uncertain.request.request_id);
            activeRequestRef.current = paused;
            setObservedRequest(paused);
            selectedRecoveryId.current = null;
            setManagedProject(null);
            setRecoverySelectionRequired(true);
            setRecoverySelectionVersion((version) => version + 1);
            setDraft(uncertain.request.objective);
            setCreating(false);
            setError(paused.guidance);
          } catch (storageError) {
            if (!isCurrent()) return;
            setObservedRequest(uncertain);
            setCreating(true);
            setError(`Unable to preserve the rejected Project request for reload; this exact request remains active. ${storageError instanceof Error ? storageError.message : ''}`);
          }
          return;
        }
        const conflict = err instanceof ApiResponseError && err.status === 409;
        const released = await releaseCreation(conflict
          ? 'This request ID conflicts with an existing creation. Submit again to use a new request ID.'
          : err instanceof Error ? err.message : 'Conversation creation was rejected.', conflict);
        if (released && surfaceExpansionError && err instanceof ExpansionError) throw err;
      } else {
        setError(`Creation acceptance is uncertain; checking this exact request. ${err instanceof Error ? err.message : ''}`);
        setObservedRequest(uncertain);
      }
    }
  }, [releaseCreation, setDraft]);

  useEffect(() => {
    if (!observedRequest) return;
    const controller = new AbortController();
    let timeout: number | undefined;
    const observedRequestId = creationRequestId(observedRequest);
    const isCurrent = () => !controller.signal.aborted && activeRequestRef.current !== null
      && creationRequestId(activeRequestRef.current) === observedRequestId;
    const check = async () => {
      const issuedFor = activeRequestRef.current;
      try {
        const result = await api.getProductConversationCreation(observedRequestId, controller.signal);
        if (!isCurrent()) return;
        const active = activeRequestRef.current;
        const expectedProductId = active?.kind === 'accepted' || active?.kind === 'managed-accepted' ? active.productConversationId : null;
        if (result.request_id !== observedRequestId
          || (expectedProductId !== null && result.product_conversation_id !== expectedProductId)) {
          throw new Error('Creation status did not match the submitted request. Continuing to observe the original request.');
        }
        if (active && active.kind !== 'accepted' && active.kind !== 'managed-accepted') {
          const acceptedRequest = acceptedCreation(active, result.product_conversation_id);
          activeRequestRef.current = acceptedRequest;
          try {
            await storeProductCreationRequest(acceptedRequest);
          } catch (error) {
            if (activeRequestRef.current === acceptedRequest) activeRequestRef.current = active;
            throw error;
          }
          if (!isCurrent()) return;
        }
        setCreationObservation(result);
        setError(null);
        if (result.kind === 'published') {
          try {
            await clearProductCreationRequest(observedRequestId);
          } catch (error) {
            if (isCurrent()) {
              setError(`Unable to clear the published creation; checking again. ${error instanceof Error ? error.message : ''}`);
              timeout = window.setTimeout(() => { void check(); }, CREATION_OBSERVATION_INTERVAL_MS);
            }
            return;
          }
          if (!isCurrent()) return;
          const marker = readManagedRecoveryDraft();
          if (marker && (marker.successor ?? marker.requestId) === observedRequestId && marker.editObjective !== undefined) {
            writeRecoveryDraft(marker.editObjective, marker.requestId, undefined, true, false, result.product_conversation_id, result.canonical_route);
            setRecoverySelectionRequired(true);
            selectedRecoveryId.current = null;
            setManagedProject(null);
            setImages([]);
          } else {
            clearPublishedManagedRecoveryDraft(observedRequestId);
          }
          const publishedRequest = activeRequestRef.current;
          const managed = publishedRequest !== null && publishedRequest.kind !== 'accepted'
            && !!publishedRequest.managedProjectId;
          activeRequestRef.current = null;
          setObservedRequest(null);
          setCreating(false);
          if (!readManagedRecoveryDraft()) {
            if (managed) suppressEmptyDraftWrite.current = true;
            setDraft('');
          }
          setImages([]);
          setFiles([]);
          setSelectedLlmLanguage('phoenix-native');
          setSelectedWorkspace('managed_worktree');
          if (!managed) clearNewConversationDraft();
          try {
            localStorage.removeItem(DRAFT_LLM_LANGUAGE_KEY);
          } catch { /* publication is already durable */ }
          if (!readManagedRecoveryDraft()?.launchedProductId) navigateRef.current(result.canonical_route);
          return;
        }
        if (result.kind === 'historical_published') {
          setCreating(false);
          return;
        }
        if (result.kind === 'failed' || result.kind === 'cancelled') {
          setCreating(false);
          setError(result.error || (result.kind === 'cancelled' ? 'Conversation creation cancelled.' : 'Conversation creation failed.'));
          return;
        }
      } catch (err) {
        if (!isCurrent()) return;
        if (activeRequestRef.current !== issuedFor) {
          timeout = window.setTimeout(() => { void check(); }, CREATION_OBSERVATION_INTERVAL_MS);
          return;
        }
        if (err instanceof ApiResponseError && err.status === 404) {
          const active = activeRequestRef.current;
          if (sessionStorage.getItem('phoenix-creation-deletion-ack') === observedRequestId) {
            const released = await releaseCreation('This conversation creation was deleted. You can start a new conversation.');
            if (released) sessionStorage.removeItem('phoenix-creation-deletion-ack');
            else timeout = window.setTimeout(() => { void check(); }, CREATION_OBSERVATION_INTERVAL_MS);
            return;
          }
          if (active?.kind === 'managed-accepted') {
            setError('The accepted Project request is not observable yet. Continuing to check the same request.');
            timeout = window.setTimeout(() => { void check(); }, CREATION_OBSERVATION_INTERVAL_MS);
            return;
          }
          if (active?.kind === 'accepted') {
            const released = await releaseCreation('This conversation creation was removed from the server. You can start a new conversation.');
            if (released) return;
          }
          if (active?.kind === 'uncertain' && observedRequest.kind !== 'paused') {
            if (active.managedProjectId && !active.expectedRoots) {
              setError('This earlier managed request lacks its saved recipe. Its exact identity remains active; a new request will not be sent.');
            } else if (active.managedProjectId && active.expectedRoots) {
              const paused: Extract<PendingCreationRequest, { kind: 'paused' }> = {
                ...active, kind: 'paused', managedProjectId: active.managedProjectId,
                expectedRoots: active.expectedRoots,
                guidance: 'The original Project request may have been accepted. Restore its saved roots before retrying.',
              };
              try {
                await pauseProductCreationRequest(paused);
                if (!isCurrent() || activeRequestRef.current !== active) return;
                activeRequestRef.current = paused;
                setObservedRequest(paused);
                setCreating(false);
                setError(paused.guidance);
              } catch (storageError) {
                setError(`Unable to save the original request for recovery. ${storageError instanceof Error ? storageError.message : ''}`);
              }
            } else {
              await submitCreationRequest(active);
            }
          }
        } else {
          setError(`Unable to observe this creation; checking again. ${err instanceof Error ? err.message : ''}`);
        }
      }
      if (isCurrent()) timeout = window.setTimeout(() => void check(), CREATION_OBSERVATION_INTERVAL_MS);
    };
    void check();
    return () => {
      controller.abort();
      if (timeout !== undefined) window.clearTimeout(timeout);
    };
  }, [observedRequest, observationVersion, releaseCreation, submitCreationRequest, setDraft]);

  const retryMissingRoot = useCallback(async () => {
    const paused = activeRequestRef.current;
    if (!paused || paused.kind !== 'paused' || submissionInFlightRef.current) return;
    submissionInFlightRef.current = true;
    setCreating(true);
    const uncertain: Extract<PendingCreationRequest, { kind: 'uncertain' }> = { version: 3, kind: 'uncertain', request: paused.request, managedProjectId: paused.managedProjectId, expectedRoots: paused.expectedRoots };
    try {
      if (!mountedRef.current || activeRequestRef.current !== paused) return;
      activeRequestRef.current = uncertain;
      await submitCreationRequest(uncertain, false, paused);
    } catch (error) {
      setCreating(false);
      setError(`Retry was not sent. ${error instanceof Error ? error.message : ''}`);
    } finally { submissionInFlightRef.current = false; }
  }, [submitCreationRequest]);

  const resumeCreationObservation = useCallback((requestId: string) => {
    if (!activeRequestRef.current || creationRequestId(activeRequestRef.current) !== requestId) return;
    setCreationObservation(null);
    setCreating(true);
    setObservationVersion((version) => version + 1);
  }, []);

  const acknowledgeCreationDeletion = useCallback((requestId: string) => {
    const active = activeRequestRef.current;
    if (!active || creationRequestId(active) !== requestId) return;
    sessionStorage.setItem('phoenix-creation-deletion-ack', requestId);
    const next = { ...active };
    activeRequestRef.current = next;
    setObservedRequest(next);
    setCreationObservation(null);
    setCreating(true);
    setObservationVersion((version) => version + 1);
  }, []);

  const forgetCreationObservation = useCallback((requestId: string) => {
    if (!activeRequestRef.current || creationRequestId(activeRequestRef.current) !== requestId) return;
    if (!creationObservation || (creationObservation.kind !== 'failed' && creationObservation.kind !== 'cancelled' && creationObservation.kind !== 'historical_published')
      || (creationObservation.kind !== 'historical_published' && creationObservation.allowed_actions.length !== 0
        && !(creationObservation.kind === 'failed' && creationObservation.status === 'cleanup_ambiguous'))) return;
    void releaseCreation('Stopped observing this terminal creation locally. The server record has not been deleted. You can start a new conversation.');
  }, [creationObservation, releaseCreation]);

  const genericFilesEnabled = false;
  const hasMessageContent = draft.trim().length > 0 || images.length > 0 || files.length > 0;
  const canSend = hasMessageContent
    && (!managedProject || draft.trim().length > 0)
    && !managedSelectionStale
    && !recoverySelectionRequired
    && (!readManagedRecoveryDraft() || recoveryDraftRestoreReady.current)
    && activeRequestRef.current === null
    && observedRequest === null
    && !creating
    && (managedProject !== null || (dirStatus !== 'invalid' && dirStatus !== 'checking'));

  const addImages = async (files: File[]) => {
    if (readManagedRecoveryDraft() && (!recoveryDraftRestoreReady.current || readManagedRecoveryDraft()?.successor)) { setError('Original recovery attachments cannot be changed.'); return; }
    try {
      const newImages = await processImageFiles(files);
      if (readManagedRecoveryDraft() && (!recoveryDraftRestoreReady.current || readManagedRecoveryDraft()?.successor)) { setError('Original recovery attachments cannot be changed.'); return; }
      setImages(prev => [...prev, ...newImages]);
    } catch (err) {
      console.error('Error processing images:', err);
    }
  };

  const removeImage = (index: number) => {
    if (readManagedRecoveryDraft() && (!recoveryDraftRestoreReady.current || readManagedRecoveryDraft()?.successor)) { setError('Original recovery attachments cannot be changed.'); return; }
    setImages(prev => prev.filter((_, idx) => idx !== index));
  };

  const addFiles = async (dropped: File[]) => {
    if (readManagedRecoveryDraft() && (!recoveryDraftRestoreReady.current || readManagedRecoveryDraft()?.successor)) { setError('Original recovery attachments cannot be changed.'); return; }
    const unsupportedImage = dropped.find(file => file.type.startsWith('image/') && !SUPPORTED_IMAGE_TYPES.includes(file.type));
    if (unsupportedImage) {
      setError(`${unsupportedImage.name} is not a supported image attachment type.`);
      return;
    }
    const imageFiles = dropped.filter(file => SUPPORTED_IMAGE_TYPES.includes(file.type));
    const genericFiles = dropped.filter(file => !SUPPORTED_IMAGE_TYPES.includes(file.type));
    if (imageFiles.length > 0) await addImages(imageFiles);
    if (genericFiles.length > 0) {
      setError('File attachments are not available for this conversation flow yet.');
    }
  };

  const removeFile = (index: number) => {
    setFiles(prev => prev.filter((_, idx) => idx !== index));
  };

  const updateDraft = setDraft;

  const handleSend = async () => {
    const trimmed = draft.trim();
    if (!trimmed && (managedProject || (images.length === 0 && files.length === 0))) return;
    if (managedProject && (images.length > 20 || images.some(image => !image.media_type.trim() || !image.data.trim())
      || images.reduce((total, image) => total + new TextEncoder().encode(image.data).length, 0) > 35_000_000)) {
      setError('Invalid Project creation intent');
      return;
    }
    const recovery = readManagedRecoveryDraft();
    if (activeRequestRef.current || submissionInFlightRef.current || creating
      || (recovery !== null && !recoveryDraftRestoreReady.current)
      || managedSelectionStale || recoverySelectionRequired || (recovery !== null && (!managedProject || !recovery.requestId || recovery.requestId !== selectedRecoveryId.current))
      || (!managedProject && (dirStatus === 'invalid' || dirStatus === 'checking'))) return;

    submissionInFlightRef.current = true;
    setError(null);
    setCreating(true);

    try {
      if (files.length > 0) {
        setError('File attachments are not available for this conversation flow yet.');
        setCreating(false);
        return;
      }
      if (!selectedModel) {
        setError('Pick a model before creating the conversation.');
        setCreating(false);
        return;
      }
      const accessPlanOverride = createAccessPlanOverride(findModel(models, selectedModel), selectedAccessPlan);
      if (managedProject && managedProject.checkout_one !== cwd) {
        setError('Reselect the Project to restore its checkout, or deselect it.');
        setCreating(false);
        return;
      }
      if (managedProject && !((managedProject.checkout_two === null && managedProject.shared_folder === null)
        || (typeof managedProject.checkout_two === 'string' && typeof managedProject.shared_folder === 'string'))) {
        setError('The Project recipe is incomplete. Reselect or repair the Project before creating a conversation.');
        setCreating(false);
        return;
      }
      const managedProjectId = managedProject?.id;
      const expectedRoots: [string, string][] | undefined = managedProject ? [
        ['git_checkout', managedProject.checkout_one],
        ...(managedProject.checkout_two !== null && managedProject.shared_folder !== null
          ? [['git_checkout', managedProject.checkout_two], ['directory', managedProject.shared_folder]] as [string, string][]
          : []),
      ] : undefined;
      const immutableIntent = JSON.stringify([managedProjectId, expectedRoots, immutableCreationIntent({
        cwd,
        objective: trimmed,
        model: selectedModel,
        effort: selectedEffort,
        ...(accessPlanOverride ? { access_plan: accessPlanOverride } : {}),
        workspace,
        llm_language: selectedLlmLanguage,
        images,
      })]);
      let activeRequestId = recovery?.successor ?? requestId;
      if (!recovery?.successor && replayIntentRef.current !== null && replayIntentRef.current !== immutableIntent) {
        activeRequestId = generateUUID();
        setRequestId(activeRequestId);
      }
      replayIntentRef.current = immutableIntent;
      const createRequest: CreateProductConversationRequest = {
        request_id: activeRequestId,
        cwd,
        objective: trimmed,
        model: selectedModel,
        effort: selectedEffort,
        ...(accessPlanOverride ? { access_plan: accessPlanOverride } : {}),
        ...(workspace === 'use_this_checkout' ? { workspace } : {}),
        llm_language: selectedLlmLanguage,
        ...(images.length > 0 ? { images: images.map((image) => ({ ...image })) } : {}),
      };
      const uncertain: Extract<PendingCreationRequest, { kind: 'uncertain' }> = { version: 3, kind: 'uncertain', request: createRequest, ...(managedProjectId && expectedRoots ? { managedProjectId, expectedRoots } : {}) };
      const durable: PendingCreationRequest = managedProjectId && expectedRoots
        ? { version: 3, kind: 'paused', request: createRequest, managedProjectId, expectedRoots, guidance: 'The original Project request may have been accepted. Observe it or explicitly retry the same request.' }
        : uncertain;
      if (recovery?.successor && durable.kind === 'paused') {
        const intent: Extract<PendingCreationRequest, { kind: 'uncertain' }> = { version: 3, kind: 'uncertain', request: createRequest, managedProjectId: durable.managedProjectId, expectedRoots: durable.expectedRoots };
        await bindFreshProjectIntent(recovery.successor, intent);
      } else await storeProductCreationRequest(durable);
      if (!mountedRef.current) {
        if (!recovery?.successor) try { await clearProductCreationRequest(activeRequestId); } catch { /* no request was submitted */ }
        return;
      }
      activateProductCreationRequest(activeRequestId);
      activeRequestRef.current = uncertain;
      if (managedProjectId && !recovery && readNewConversationDraft() === draft) {
        clearNewConversationDraft();
      }
      if (recovery) {
        // The exact managed request is now durable; its objective must not become a standalone draft.
        suppressEmptyDraftWrite.current = true;
        setDraft('');
        clearManagedRecoveryDraft(recovery.requestId);
        selectedRecoveryId.current = null;
        setRecoverySelectionRequired(false);
      }
      await submitCreationRequest(uncertain, true, recovery?.successor && durable.kind === 'paused' ? durable : undefined);
    } catch (err) {
      if (!mountedRef.current) return;
      if (err instanceof ExpansionError) throw err;
      setCreating(false);
      setError(err instanceof Error ? err.message : 'Failed to persist creation intent; no request was sent.');
    } finally {
      submissionInFlightRef.current = false;
    }
  };

  const settlePausedCreation = useCallback(async () => {
    const active = activeRequestRef.current;
    if (!active || active.kind !== 'paused' || submissionInFlightRef.current || creating) return;
    submissionInFlightRef.current = true;
    setCreating(true);
    try {
      const result = await api.settlePausedProject(active.request, active.managedProjectId, active.expectedRoots);
      if (!mountedRef.current || activeRequestRef.current !== active) return;
      if (result.request_id !== active.request.request_id) throw new Error('Settlement did not match the original request.');
      if (result.kind === 'accepted') {
        const accepted = acceptedCreation(active, result.product_conversation_id);
        await storeProductCreationRequest(accepted);
        if (!mountedRef.current || activeRequestRef.current !== active) return;
        activeRequestRef.current = accepted;
        setObservedRequest(accepted);
        setObservationVersion(version => version + 1);
        return;
      }
      if (!result.successor_request_id || result.successor_request_id === result.request_id) throw new Error('Invalid settlement response.');
      const previous = readManagedRecoveryDraft();
      if (previous && previous.requestId !== result.request_id) throw new Error('Another Project recovery draft is present.');
      const recoveryReady: Extract<PendingCreationRequest, { kind: 'recovery-ready' }> = {
        version: 3, kind: 'recovery-ready', request: active.request,
        managedProjectId: active.managedProjectId, expectedRoots: active.expectedRoots,
        guidance: active.guidance, successorRequestId: result.successor_request_id,
      };
      await saveFreshProjectRecovery(recoveryReady);
      writeRecoveryDraft(active.request.objective, result.request_id, result.successor_request_id);
      clearActiveProductCreationRequestId(result.request_id);
      activeRequestRef.current = null;
      setObservedRequest(null);
      setCreationObservation(null);
      setRequestId(result.successor_request_id);
      replayIntentRef.current = null;
      setManagedProject(null);
      selectedRecoveryId.current = null;
      setRecoverySelectionRequired(true);
      setRecoverySelectionVersion(version => version + 1);
      recoveryDraftEdited.current = false;
      writeDraft(active.request.objective);
      setSelectedWorkspace(active.request.workspace ?? 'managed_worktree');
      setImages(active.request.images ?? []);
      setSelectedLlmLanguage(active.request.llm_language ?? 'phoenix-native');
      selectModel(active.request.model);
      selectEffort(active.request.effort ?? null);
      selectedAccessPlanRef.current = active.request.access_plan ?? null;
      setSelectedAccessPlan(active.request.access_plan ?? null);
      setError(null);
    } catch (error) {
      if (mountedRef.current) setError(`Original request remains in recovery. ${error instanceof Error ? error.message : ''}`);
    } finally {
      submissionInFlightRef.current = false;
      if (mountedRef.current) setCreating(false);
    }
  }, [creating, selectEffort, selectModel]);

  const startOverFromCreation = useCallback((rowRequestId: string, creation: {
    cwd: string;
    objective: string;
    model: string | null;
    effort: ModelEffort | null;
    access_plan?: string | null;
    workspace?: ProductCreationWorkspace;
    images: ImageData[];
    llm_language: string | null;
  }) => {
    const active = activeRequestRef.current;
    if (active && creationRequestId(active) !== rowRequestId) return;
    if (submissionInFlightRef.current || creating) return;
    submissionInFlightRef.current = true;
    setCreating(true);
    void api.creationRecoveryDestination(rowRequestId)
      .then(async (destination) => {
        if (!mountedRef.current || activeRequestRef.current !== active) return;
        if (destination === 'unsupported_project') throw new Error('This Project recovery cannot be started over here. The original recovery remains available; retry or manage it from the recovery list.');
        const existing = readManagedRecoveryDraft();
        if (existing && existing.requestId !== rowRequestId) throw new Error('Another Project recovery draft is present. Resolve it before starting over.');
        const recoveryObjective = existing?.successor ? draft : creation.objective;
        writeRecoveryDraft(recoveryObjective, destination === 'managed' ? rowRequestId : null, undefined, destination === 'managed');
        await clearProductCreationRequest(rowRequestId);
        if (!mountedRef.current || activeRequestRef.current !== active) return;
        selectedRecoveryId.current = null;
        activeRequestRef.current = null;
        setObservedRequest(null);
        setCreationObservation(null);
        setCreating(false);
        setRequestId(generateUUID());
        replayIntentRef.current = null;
        setManagedProject(null);
        setManagedSelectionStale(false);
        setRecoverySelectionRequired(destination === 'managed');
        setRecoverySelectionVersion((version) => version + 1);
        setCwd(creation.cwd);
        setSelectedWorkspace('managed_worktree');
        setDraft(recoveryObjective);
        setImages(creation.images ?? []);
        setFiles([]);
        setSelectedLlmLanguage(creation.llm_language ?? 'phoenix-native');
        selectModel(creation.model);
        selectedAccessPlanRef.current = creation.access_plan ?? null;
        setSelectedAccessPlan(creation.access_plan ?? null);
        selectEffort(creation.effort);
        try {
          if (creation.llm_language) {
            localStorage.setItem(DRAFT_LLM_LANGUAGE_KEY, creation.llm_language);
          } else {
            localStorage.removeItem(DRAFT_LLM_LANGUAGE_KEY);
          }
        } catch { /* replay still retains the pinned language in memory */ }
        setError(null);
      })
      .catch((storageError: unknown) => {
        if (mountedRef.current) { setCreating(false); setError(`Start over was not applied. ${storageError instanceof Error ? storageError.message : ''}`); }
      })
      .finally(() => { submissionInFlightRef.current = false; });
  }, [creating, draft, selectEffort, selectModel, setDraft]);

  return {
    homeDir,
    cwd,
    setCwd,
    selectedLlmLanguage,
    selectManagedProject,
    hasManagedProject: managedProject !== null,
    projectCheckoutPaths: managedProject ? [managedProject.checkout_one, ...(managedProject.checkout_two ? [managedProject.checkout_two] : [])] : [],
    invalidateManagedProject: () => setManagedSelectionStale(true),
    recoverySelectionRequired,
    recoverySelectionVersion,
    freshProjectRecoveries,
    selectFreshProjectRecovery,
    setSelectedLlmLanguage: (language: string) => {
      setSelectedLlmLanguage(language);
      try { localStorage.setItem(DRAFT_LLM_LANGUAGE_KEY, language); } catch { /* selection remains in memory */ }
    },
    dirStatus,
    setDirStatus,
    isGitDir,
    setIsGitDir,
    workspace,
    setWorkspace: setSelectedWorkspace,
    models,
    selectedModel,
    setSelectedModel: selectModel,
    selectedEffort,
    setSelectedEffort: selectEffort,
    selectedAccessPlan,
    setSelectedAccessPlan,
    showAllModels,
    setShowAllModels,
    draft,
    requestId,
    readDraftRevision: () => draftRevision.current,
    setDraft,
    images,
    files,
    isDragOver,
    setIsDragOver,
    error,
    creating,
    recentManagementRootSuggestions,
    canSend,
    missingRootRecovery: activeRequestRef.current?.kind === 'paused' ? activeRequestRef.current : null,
    retryMissingRoot,
    settlePausedCreation,
    genericFilesEnabled,
    addImages,
    removeImage,
    addFiles,
    removeFile,
    updateDraft,
    handleSend,
    startOverFromCreation,
    creationObservation,
    activeCreationRequestId: activeRequestRef.current ? creationRequestId(activeRequestRef.current) : null,
    resumeCreationObservation,
    acknowledgeCreationDeletion,
    forgetCreationObservation,
  };
}
