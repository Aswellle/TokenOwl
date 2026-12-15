import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { copy } from "../../../styles/copy";
import type {
  AgentImportCandidateView,
  AgentImportItemResult,
  AgentImportPreview,
  AgentImportSelectionInput,
  DashboardBridge,
} from "../../../types";
import { IconAlert, IconCheck, IconClose, IconDownload } from "../../../components/icons";
import { bridgeErrorText } from "../../../lib/tauri";

/** Read-only local-agent import: preview, explicit selection, commit. */
export function AgentImportDialog({
  bridge,
  onClose,
  onImported,
}: {
  bridge: DashboardBridge;
  onClose: () => void;
  onImported: () => void;
}) {
  const [preview, setPreview] = useState<AgentImportPreview | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [loading, setLoading] = useState(true);
  const [scanError, setScanError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [results, setResults] = useState<AgentImportItemResult[] | null>(null);
  const [commitError, setCommitError] = useState<string | null>(null);
  const [consentingId, setConsentingId] = useState<string | null>(null);
  const closeRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    bridge
      .previewAgentImport()
      .then((view) => {
        if (!active) return;
        setPreview(view);
        setSelected(
          new Set(
            view.candidates
              .filter((candidate) => candidate.selectedByDefault)
              .map((candidate) => candidate.candidateId),
          ),
        );
      })
      .catch((error) => {
        if (active) setScanError(bridgeErrorText(error));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [bridge]);

  useEffect(() => {
    closeRef.current?.focus();
  }, []);

  const candidates = preview?.candidates ?? [];
  const selectable = candidates.filter((candidate) => candidate.status === "new");
  const detectedSources = (preview?.sources ?? []).filter((source) => source.detected);
  const totalCandidates = candidates.length;

  const toggle = (candidateId: string) => {
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(candidateId)) next.delete(candidateId);
      else next.add(candidateId);
      return next;
    });
  };

  const commit = async (selections: AgentImportSelectionInput[]) => {
    if (selections.length === 0) return;
    setSubmitting(true);
    setCommitError(null);
    try {
      const outcome = await bridge.commitAgentImport(selections);
      setResults((current) => mergeResults(current, outcome));
      if (outcome.some((item) => item.outcome === "created")) onImported();
      // Successful candidates are gone from the source list; drop them from
      // the selection so a second click cannot retry a consumed handle.
      const created = new Set(
        outcome
          .filter((item) => item.outcome === "created" || item.outcome === "already_exists")
          .map((item) => item.candidateId),
      );
      setSelected((current) => new Set([...current].filter((id) => !created.has(id))));
    } catch (error) {
      setCommitError(bridgeErrorText(error));
    } finally {
      setSubmitting(false);
    }
  };

  const handleCommit = () => {
    if (submitting) return;
    const selections = candidates
      .filter((candidate) => selected.has(candidate.candidateId))
      .map((candidate) => ({ candidateId: candidate.candidateId, label: candidate.label }));
    void commit(selections);
  };

  const retryWithLan = async (result: AgentImportItemResult) => {
    setConsentingId(result.candidateId);
    setCommitError(null);
    try {
      const token = await bridge.agentImportLanConsent(result.candidateId);
      await commit([
        {
          candidateId: result.candidateId,
          label: result.label,
          ...(token ? { lanConsentToken: token } : {}),
        },
      ]);
    } catch (error) {
      setCommitError(bridgeErrorText(error));
    } finally {
      setConsentingId(null);
    }
  };

  const failureText = (result: AgentImportItemResult) =>
    result.errorCode
      ? (copy.agentImport.reasons[result.errorCode] ?? result.errorCode)
      : copy.agentImport.failed;

  return createPortal(
    <div className="agent-import" role="dialog" aria-modal="true" aria-labelledby="agent-import-title">
      <div
        className="agent-import__panel"
        onKeyDown={(event) => {
          if (event.key === "Escape" && !submitting) {
            event.preventDefault();
            event.stopPropagation();
            onClose();
            return;
          }
          if (event.key === "Tab") {
            const focusable = Array.from(
              event.currentTarget.querySelectorAll<HTMLElement>(
                'button:not(:disabled), input:not(:disabled), select:not(:disabled), [href], [tabindex]:not([tabindex="-1"])',
              ),
            );
            if (focusable.length === 0) return;
            const first = focusable[0];
            const last = focusable[focusable.length - 1];
            if (event.shiftKey && document.activeElement === first) {
              event.preventDefault();
              last.focus();
            } else if (!event.shiftKey && document.activeElement === last) {
              event.preventDefault();
              first.focus();
            }
          }
        }}
      >
        <header className="agent-import__head">
          <div>
            <h3 className="agent-import__title" id="agent-import-title">
              {copy.agentImport.title}
            </h3>
            <p className="agent-import__intro">{copy.agentImport.introBody}</p>
          </div>
          <button
            className="btn btn--quiet"
            type="button"
            aria-label={copy.agentImport.close}
            title={copy.agentImport.close}
            ref={closeRef}
            onClick={onClose}
          >
            <IconClose size={14} />
          </button>
        </header>

        {loading && (
          <p className="agent-import__status" role="status">
            {copy.agentImport.scanning}
          </p>
        )}
        {scanError && (
          <p className="form__error" role="alert">
            {copy.agentImport.scanFailed} {scanError}
          </p>
        )}

        {preview && !loading && (
          <>
            <div className="agent-import__summary">
              <span>
                {copy.agentImport.sourceSummary(detectedSources.length, totalCandidates)}
              </span>
              <span className="agent-import__summary-count">
                {copy.agentImport.selectedCount(selected.size)}
              </span>
              <span className="agent-import__summary-actions">
                <button
                  className="btn btn--quiet"
                  type="button"
                  disabled={selectable.length === 0}
                  onClick={() =>
                    setSelected(new Set(selectable.map((candidate) => candidate.candidateId)))
                  }
                >
                  {copy.agentImport.selectAll}
                </button>
                <button
                  className="btn btn--quiet"
                  type="button"
                  disabled={selected.size === 0}
                  onClick={() => setSelected(new Set())}
                >
                  {copy.agentImport.selectNone}
                </button>
              </span>
            </div>

            <details className="agent-import__sources">
              <summary>{copy.agentImport.sourcesTitle}</summary>
              <ul>
                {preview.sources.map((source) => (
                  <li key={source.id}>
                    <strong>{source.name}</strong>
                    <span>
                      {copy.agentImport.sourceStates[source.state] ?? source.state}
                      {source.detected
                        ? ` · ${copy.agentImport.candidateCount(source.candidateCount)}`
                        : ""}
                    </span>
                  </li>
                ))}
              </ul>
            </details>

            {totalCandidates === 0 ? (
              <div className="agent-import__empty">
                <p>{copy.agentImport.empty}</p>
                <p className="agent-import__hint">{copy.agentImport.emptyHint}</p>
              </div>
            ) : (
              <ul className="agent-import__list">
                {candidates.map((candidate) => (
                  <CandidateRow
                    key={candidate.candidateId}
                    candidate={candidate}
                    checked={selected.has(candidate.candidateId)}
                    onToggle={() => toggle(candidate.candidateId)}
                  />
                ))}
              </ul>
            )}
          </>
        )}

        {results && results.length > 0 && (
          <ul className="agent-import__results" aria-label={copy.agentImport.done}>
            {results.map((result) => (
              <li
                key={`${result.candidateId}-${result.outcome}-${result.errorCode ?? ""}`}
                className={`agent-import__result agent-import__result--${result.outcome}`}
              >
                <span className="agent-import__result-icon" aria-hidden="true">
                  {result.outcome === "failed" ? <IconAlert size={14} /> : <IconCheck size={14} />}
                </span>
                <span className="agent-import__result-body">
                  <strong>{result.label || result.candidateId}</strong>
                  <span>
                    {result.outcome === "created"
                      ? copy.agentImport.created
                      : result.outcome === "already_exists"
                        ? copy.agentImport.alreadyExists
                        : failureText(result)}
                  </span>
                </span>
                {result.outcome === "failed" &&
                  result.errorCode === "LAN_CONSENT_REQUIRED" && (
                    <button
                      className="btn btn--accent-outline"
                      type="button"
                      disabled={consentingId === result.candidateId || submitting}
                      onClick={() => void retryWithLan(result)}
                    >
                      {consentingId === result.candidateId
                        ? copy.agentImport.lanPending
                        : copy.agentImport.lanRetry}
                    </button>
                  )}
              </li>
            ))}
          </ul>
        )}

        {commitError && (
          <p className="form__error" role="alert">
            {copy.agentImport.importFailed} {commitError}
          </p>
        )}

        <footer className="agent-import__actions">
          <button className="btn btn--quiet" type="button" onClick={onClose}>
            {results ? copy.agentImport.done : copy.actions.cancel}
          </button>
          {!results && (
            <button
              className="btn btn--primary"
              type="button"
              disabled={submitting || selected.size === 0}
              onClick={handleCommit}
            >
              <IconDownload size={14} />
              {submitting ? copy.agentImport.importing : copy.agentImport.importSelected}
            </button>
          )}
        </footer>
      </div>
    </div>,
    document.body,
  );
}

function CandidateRow({
  candidate,
  checked,
  onToggle,
}: {
  candidate: AgentImportCandidateView;
  checked: boolean;
  onToggle: () => void;
}) {
  const selectable = candidate.status === "new";
  const reason = candidate.reasonCode
    ? (copy.agentImport.reasons[candidate.reasonCode] ?? candidate.reasonCode)
    : null;
  return (
    <li
      className={`agent-import__item${selectable ? "" : " agent-import__item--locked"}`}
    >
      <label className="agent-import__check">
        <input
          type="checkbox"
          checked={checked}
          disabled={!selectable}
          onChange={onToggle}
        />
        <span className="agent-import__body">
          <span className="agent-import__top">
            <strong>{candidate.label}</strong>
            <span className={`agent-import__badge agent-import__badge--${candidate.status}`}>
              {copy.agentImport.status[candidate.status] ?? candidate.status}
            </span>
          </span>
          <span className="agent-import__meta">
            {candidate.sourceName} · {candidate.providerName}
            {candidate.safeBaseHost ? ` · ${candidate.safeBaseHost}` : ""}
            {candidate.protocol !== "unknown" ? ` · ${candidate.protocol}` : ""}
          </span>
          <span className="agent-import__meta">
            {copy.agentImport[credentialKey(candidate.credentialState)]}
            {reason ? ` · ${reason}` : ""}
            {candidate.matchedAccountLabel
              ? ` · ${copy.agentImport.alreadyExists}：${candidate.matchedAccountLabel}`
              : ""}
          </span>
          {candidate.models.length > 0 && (
            <span className="agent-import__models mono">
              {candidate.models.slice(0, 6).join(" · ")}
            </span>
          )}
        </span>
      </label>
    </li>
  );
}

function credentialKey(
  state: AgentImportCandidateView["credentialState"],
): "credentialPresent" | "credentialMissing" | "credentialNotApplicable" | "credentialUnknown" {
  return state === "present"
    ? "credentialPresent"
    : state === "missing"
      ? "credentialMissing"
      : state === "not_applicable"
        ? "credentialNotApplicable"
        : "credentialUnknown";
}

function mergeResults(
  current: AgentImportItemResult[] | null,
  incoming: AgentImportItemResult[],
): AgentImportItemResult[] {
  const byCandidate = new Map<string, AgentImportItemResult>();
  for (const result of current ?? []) byCandidate.set(result.candidateId, result);
  for (const result of incoming) byCandidate.set(result.candidateId, result);
  return [...byCandidate.values()];
}
