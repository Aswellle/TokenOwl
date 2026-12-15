import { useEffect, useRef, useState } from "react";
import { bridgeErrorCode, bridgeErrorText } from "../../../lib/tauri";
import { copy } from "../../../styles/copy";
import type {
  DashboardBridge,
  MagpieActivity,
  MagpieSettings,
} from "../../../types";

const RANGES = [7, 30, 90] as const;

/** HTTP status as a chip: 2xx/3xx read as success, everything else as an
 * error. An unknown status stays plain text. */
function StatusChip({ status }: { status: string | null }) {
  if (!status) return <>—</>;
  const numeric = Number(status);
  if (!Number.isFinite(numeric)) return <>{status}</>;
  const error = numeric >= 400;
  return (
    <span
      className={`request-activity__state${error ? " request-activity__state--error" : ""}`}
    >
      {status}
    </span>
  );
}
const AUTO_SYNC_MS = 20_000;

/**
 * Three distinct activity provenances, deliberately never summed:
 * provider-reported quota, local agent sessions, and the optional Magpie
 * gateway ledger. Magpie's official aggregate and per-request cursor feed
 * stay separate from the local agent totals.
 */
export function RequestActivitySection({
  bridge,
  reloadSignal,
}: {
  bridge: DashboardBridge;
  reloadSignal: number;
}) {
  const [settings, setSettings] = useState<MagpieSettings | null>(null);
  const [activity, setActivity] = useState<MagpieActivity | null>(null);
  const [enabled, setEnabled] = useState(false);
  const [url, setUrl] = useState("");
  const [busy, setBusy] = useState(false);
  const [backfilling, setBackfilling] = useState(false);
  const [resetting, setResetting] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [feedReset, setFeedReset] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [days, setDays] = useState<number>(30);
  const [agent, setAgent] = useState("");
  const [provider, setProvider] = useState("");
  const [model, setModel] = useState("");
  const syncing = useRef(false);

  useEffect(() => {
    let active = true;
    bridge
      .getMagpieSettings()
      .then((next) => {
        if (!active) return;
        setSettings(next);
        setEnabled(next.enabled);
        setUrl(next.baseUrl ?? "");
      })
      .catch((cause) => {
        if (active) setError(`${copy.requestActivity.loadFailed} ${bridgeErrorText(cause)}`);
      });
    return () => {
      active = false;
    };
  }, [bridge, reloadSignal]);

  useEffect(() => {
    let active = true;
    bridge
      .magpieActivity(days, {
        agent: agent || null,
        provider: provider || null,
        model: model || null,
      })
      .then((next) => {
        if (active) setActivity(next);
      })
      .catch((cause) => {
        if (active) setError(`${copy.requestActivity.loadFailed} ${bridgeErrorText(cause)}`);
      });
    return () => {
      active = false;
    };
  }, [bridge, reloadSignal, days, agent, provider, model]);

  // Low-frequency incremental sync while the window is visible. Hidden
  // windows skip the tick entirely; no busy polling.
  useEffect(() => {
    if (!settings?.enabled) return;
    const tick = async () => {
      if (document.visibilityState !== "visible" || syncing.current) return;
      syncing.current = true;
      try {
        const result = await bridge.syncMagpie();
        setFeedReset(false);
        if (result.applied > 0 || result.baseline) {
          const next = await bridge.magpieActivity(days, {
            agent: agent || null,
            provider: provider || null,
            model: model || null,
          });
          setActivity(next);
        }
      } catch (cause) {
        if (bridgeErrorCode(cause) === "MAGPIE_FEED_RESET_REQUIRED") setFeedReset(true);
      } finally {
        syncing.current = false;
      }
    };
    const timer = window.setInterval(() => void tick(), AUTO_SYNC_MS);
    return () => window.clearInterval(timer);
  }, [bridge, settings?.enabled, days, agent, provider, model]);

  const reload = async () => {
    const next = await bridge.magpieActivity(days, {
      agent: agent || null,
      provider: provider || null,
      model: model || null,
    });
    setActivity(next);
  };

  const save = async () => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await bridge.setMagpieSettings(enabled, url.trim() || null);
      setSettings(next);
      setEnabled(next.enabled);
      setUrl(next.baseUrl ?? "");
      setNotice(copy.requestActivity.saved);
    } catch (cause) {
      setError(bridgeErrorText(cause));
    } finally {
      setBusy(false);
    }
  };

  const sync = async () => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const result = await bridge.syncMagpie();
      setFeedReset(false);
      setNotice(
        result.baseline
          ? copy.requestActivity.baseline
          : copy.requestActivity.synced(result.applied),
      );
      await reload();
    } catch (cause) {
      if (bridgeErrorCode(cause) === "MAGPIE_FEED_RESET_REQUIRED") {
        setFeedReset(true);
        setError(copy.requestActivity.feedReset);
      } else {
        setError(`${copy.requestActivity.syncFailed} ${bridgeErrorText(cause)}`);
      }
    } finally {
      setBusy(false);
    }
  };

  const backfill = async () => {
    setBackfilling(true);
    setError(null);
    setNotice(null);
    try {
      const result = await bridge.backfillMagpie("30d");
      setFeedReset(false);
      setNotice(copy.requestActivity.backfilled(result.applied));
      await reload();
    } catch (cause) {
      setError(`${copy.requestActivity.backfillFailed} ${bridgeErrorText(cause)}`);
    } finally {
      setBackfilling(false);
    }
  };

  const resetCursor = async () => {
    setResetting(true);
    setError(null);
    setNotice(null);
    try {
      await bridge.resetMagpieCursor();
      setFeedReset(false);
      setNotice(copy.requestActivity.cursorReset);
      await reload();
    } catch (cause) {
      setError(`${copy.requestActivity.cursorResetFailed} ${bridgeErrorText(cause)}`);
    } finally {
      setResetting(false);
    }
  };

  const clear = async () => {
    setClearing(true);
    setError(null);
    setNotice(null);
    try {
      const removed = await bridge.clearMagpie();
      setConfirmClear(false);
      setFeedReset(false);
      setNotice(copy.requestActivity.cleared(removed));
      await reload();
    } catch (cause) {
      setError(`${copy.requestActivity.clearFailed} ${bridgeErrorText(cause)}`);
    } finally {
      setClearing(false);
    }
  };

  const number = (value: number) => value.toLocaleString("zh-CN");
  const optional = (value: number | null | undefined) =>
    value === null || value === undefined ? "—" : number(value);
  const average = (total: number, count: number) =>
    count > 0 ? number(Math.round(total / count)) : "—";
  const time = (value: string) => {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : date.toLocaleString("zh-CN");
  };
  const aggregate = activity?.aggregate ?? null;
  const avgAggregateTtft =
    aggregate?.ttftMs != null && aggregate.timed != null && aggregate.timed > 0
      ? number(Math.round(aggregate.ttftMs / aggregate.timed))
      : "—";

  return (
    <section className="request-activity" aria-label={copy.requestActivity.title}>
      <header className="request-activity__head">
        <h2 className="request-activity__title">{copy.requestActivity.title}</h2>
        <p className="request-activity__intro">{copy.requestActivity.intro}</p>
      </header>
      <div className="request-activity__grid">
        <article className="request-activity__card">
          <h3>{copy.requestActivity.providerTitle}</h3>
          <p>{copy.requestActivity.providerBody}</p>
        </article>
        <article className="request-activity__card">
          <h3>{copy.requestActivity.localTitle}</h3>
          <p>{copy.requestActivity.localBody}</p>
        </article>
        <article className="request-activity__card request-activity__card--magpie">
          <h3>{copy.requestActivity.magpieTitle}</h3>
          <p>{copy.requestActivity.magpieIntro}</p>
          <label className="request-activity__toggle">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(event) => setEnabled(event.currentTarget.checked)}
            />
            <span>{copy.requestActivity.enable}</span>
          </label>
          <label className="request-activity__field">
            <span>{copy.requestActivity.addressLabel}</span>
            <input
              className="mono"
              type="url"
              value={url}
              disabled={!enabled}
              placeholder={copy.requestActivity.addressPlaceholder}
              onChange={(event) => setUrl(event.currentTarget.value)}
            />
            <small>{copy.requestActivity.addressHelp}</small>
          </label>
          <div className="request-activity__actions">
            <button
              className="btn btn--accent-outline"
              type="button"
              disabled={busy}
              onClick={() => void save()}
            >
              {busy ? copy.requestActivity.saving : copy.requestActivity.save}
            </button>
            <button
              className="btn btn--quiet"
              type="button"
              disabled={busy || !settings?.enabled}
              onClick={() => void sync()}
            >
              {busy ? copy.requestActivity.syncing : copy.requestActivity.sync}
            </button>
            <button
              className="btn btn--quiet"
              type="button"
              disabled={busy || backfilling || !settings?.enabled}
              onClick={() => void backfill()}
            >
              {backfilling ? copy.requestActivity.backfilling : copy.requestActivity.backfill}
            </button>
            <button
              className="btn btn--quiet"
              type="button"
              disabled={busy || resetting || !settings?.enabled}
              onClick={() => void resetCursor()}
            >
              {resetting ? copy.requestActivity.resetting : copy.requestActivity.resetCursor}
            </button>
            <button
              className="btn btn--quiet"
              type="button"
              disabled={
                busy ||
                clearing ||
                !activity ||
                (activity.requestCount === 0 && !activity.cursor)
              }
              onClick={() => setConfirmClear(true)}
            >
              {copy.requestActivity.clearButton}
            </button>
          </div>
          {!settings?.enabled && (
            <p className="request-activity__hint">{copy.requestActivity.disabledHint}</p>
          )}
          {feedReset && (
            <p className="form__error" role="alert">
              {copy.requestActivity.feedReset}
            </p>
          )}
          {error && !feedReset && (
            <p className="form__error" role="alert">
              {error}
            </p>
          )}
          {notice && (
            <p className="request-activity__notice" role="status">
              {notice}
            </p>
          )}
          {confirmClear && (
            <div
              className="request-activity__confirm"
              role="alertdialog"
              aria-label={copy.requestActivity.clearTitle}
            >
              <p>{copy.requestActivity.clearBody}</p>
              <div className="request-activity__confirm-actions">
                <button
                  className="btn btn--quiet"
                  type="button"
                  disabled={clearing}
                  onClick={() => setConfirmClear(false)}
                >
                  {copy.actions.cancel}
                </button>
                <button
                  className="btn btn--danger"
                  type="button"
                  disabled={clearing}
                  onClick={() => void clear()}
                >
                  {clearing ? copy.requestActivity.clearing : copy.requestActivity.clearConfirm}
                </button>
              </div>
            </div>
          )}
          {settings?.enabled && (
            <div className="request-activity__status">
              <span className="request-activity__badge">{copy.requestActivity.sourceBadge}</span>
              <span>
                {activity?.cursorState === "ok"
                  ? copy.requestActivity.cursorOk
                  : activity?.cursorState === "file"
                    ? copy.requestActivity.cursorFile
                    : copy.requestActivity.cursorUninitialized}
              </span>
              <span>
                {copy.requestActivity.lastSync}：
                {activity?.lastSyncAt
                  ? new Date(activity.lastSyncAt * 1000).toLocaleString("zh-CN")
                  : copy.requestActivity.never}
              </span>
              <span className="request-activity__hint">{copy.requestActivity.autoSync}</span>
            </div>
          )}
        </article>
      </div>

      {aggregate && (
        <article className="request-activity__card request-activity__aggregate">
          <div className="request-activity__card-head">
            <h3>{copy.requestActivity.aggregateTitle}</h3>
            <span className="request-activity__badge">{aggregate.period ?? "30d"}</span>
          </div>
          <p>{copy.requestActivity.aggregateNote}</p>
          <dl className="request-activity__totals">
            <div>
              <dt>{copy.requestActivity.calls}</dt>
              <dd>{optional(aggregate.calls)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.errors}</dt>
              <dd>{optional(aggregate.errors)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.retried}</dt>
              <dd>{optional(aggregate.retried)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.canceled}</dt>
              <dd>{optional(aggregate.canceled)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsInput}</dt>
              <dd>{optional(aggregate.inputTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsOutput}</dt>
              <dd>{optional(aggregate.outputTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsCacheRead}</dt>
              <dd>{optional(aggregate.cacheReadTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsCacheWrite}</dt>
              <dd>{optional(aggregate.cacheWriteTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.reasoning}</dt>
              <dd>{optional(aggregate.reasoningTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.avgTtft}</dt>
              <dd>{avgAggregateTtft}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.cost}</dt>
              <dd>
                {aggregate.costEstimate === null ? "—" : aggregate.costEstimate.toFixed(4)}
              </dd>
            </div>
            <div>
              <dt>{copy.requestActivity.credits}</dt>
              <dd>{aggregate.credits === null ? "—" : aggregate.credits.toFixed(2)}</dd>
            </div>
          </dl>
        </article>
      )}

      <div className="request-activity__filters" role="group" aria-label={copy.requestActivity.filtersTitle}>
        <label>
          <span>{copy.requestActivity.range}</span>
          <select value={days} onChange={(event) => setDays(Number(event.currentTarget.value))}>
            {RANGES.map((range) => (
              <option key={range} value={range}>
                {range === 7
                  ? copy.requestActivity.range7
                  : range === 30
                    ? copy.requestActivity.range30
                    : copy.requestActivity.range90}
              </option>
            ))}
          </select>
        </label>
        <label>
          <span>{copy.requestActivity.filterAgent}</span>
          <select value={agent} onChange={(event) => setAgent(event.currentTarget.value)}>
            <option value="">{copy.requestActivity.all}</option>
            {(activity?.facets.agents ?? []).map((value) => (
              <option key={value} value={value}>
                {value}
              </option>
            ))}
          </select>
        </label>
        <label>
          <span>{copy.requestActivity.filterProvider}</span>
          <select value={provider} onChange={(event) => setProvider(event.currentTarget.value)}>
            <option value="">{copy.requestActivity.all}</option>
            {(activity?.facets.providers ?? []).map((value) => (
              <option key={value} value={value}>
                {value}
              </option>
            ))}
          </select>
        </label>
        <label>
          <span>{copy.requestActivity.filterModel}</span>
          <select value={model} onChange={(event) => setModel(event.currentTarget.value)}>
            <option value="">{copy.requestActivity.all}</option>
            {(activity?.facets.models ?? []).map((value) => (
              <option key={value} value={value}>
                {value}
              </option>
            ))}
          </select>
        </label>
      </div>

      {activity && (
        <article className="request-activity__card">
          <div className="request-activity__card-head">
            <h3>{copy.requestActivity.requestListTitle}</h3>
            <span className="request-activity__hint">
              {copy.requestActivity.requestListNote(
                activity.requests.length,
                activity.requestCount,
              )}
            </span>
          </div>
          <dl className="request-activity__totals">
            <div>
              <dt>{copy.requestActivity.totalsRequests}</dt>
              <dd>{number(activity.requestCount)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsInput}</dt>
              <dd>{number(activity.inputTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsOutput}</dt>
              <dd>{number(activity.outputTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsCacheRead}</dt>
              <dd>{number(activity.cacheReadTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.totalsCacheWrite}</dt>
              <dd>{number(activity.cacheWriteTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.reasoning}</dt>
              <dd>{number(activity.reasoningTokens)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.avgLatency}</dt>
              <dd>{average(activity.latencyMsTotal, activity.latencyCount)}</dd>
            </div>
            <div>
              <dt>{copy.requestActivity.avgTtft}</dt>
              <dd>{average(activity.ttftMsTotal, activity.ttftCount)}</dd>
            </div>
          </dl>
          {activity.requests.length === 0 ? (
            <p className="request-activity__empty">{copy.requestActivity.requestListEmpty}</p>
          ) : (
            <div className="request-activity__table-wrap">
              <table className="request-activity__table">
                <thead>
                  <tr>
                    <th scope="col">{copy.requestActivity.colTime}</th>
                    <th scope="col">{copy.requestActivity.colAgent}</th>
                    <th scope="col">{copy.requestActivity.colProvider}</th>
                    <th scope="col">{copy.requestActivity.colModel}</th>
                    <th scope="col">{copy.requestActivity.colInput}</th>
                    <th scope="col">{copy.requestActivity.colOutput}</th>
                    <th scope="col">{copy.requestActivity.colCache}</th>
                    <th scope="col">{copy.requestActivity.colReasoning}</th>
                    <th scope="col">{copy.requestActivity.colLatency}</th>
                    <th scope="col">{copy.requestActivity.colTtft}</th>
                    <th scope="col">{copy.requestActivity.colStatus}</th>
                  </tr>
                </thead>
                <tbody>
                  {activity.requests.map((row, index) => (
                    <tr key={`${row.occurredAt}-${row.model ?? "m"}-${index}`}>
                      <td className="mono" data-label={copy.requestActivity.colTime}>
                        {time(row.occurredAt)}
                      </td>
                      <td data-label={copy.requestActivity.colAgent}>{row.agent ?? "—"}</td>
                      <td data-label={copy.requestActivity.colProvider}>{row.provider ?? "—"}</td>
                      <td data-label={copy.requestActivity.colModel} title={row.requestedModel ?? undefined}>
                        {row.model ?? row.servedModel ?? "—"}
                      </td>
                      <td className="num" data-label={copy.requestActivity.colInput}>
                        {optional(row.inputTokens)}
                      </td>
                      <td className="num" data-label={copy.requestActivity.colOutput}>
                        {optional(row.outputTokens)}
                      </td>
                      <td className="num" data-label={copy.requestActivity.colCache}>
                        {row.cacheReadTokens === null && row.cacheWriteTokens === null
                          ? "—"
                          : `${optional(row.cacheReadTokens)} / ${optional(row.cacheWriteTokens)}`}
                      </td>
                      <td className="num" data-label={copy.requestActivity.colReasoning}>
                        {optional(row.reasoningTokens)}
                      </td>
                      <td className="num" data-label={copy.requestActivity.colLatency}>
                        {optional(row.latencyMs)}
                      </td>
                      <td className="num" data-label={copy.requestActivity.colTtft}>
                        {optional(row.ttftMs)}
                      </td>
                      <td data-label={copy.requestActivity.colStatus}>
                        <StatusChip status={row.status} />
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </article>
      )}
    </section>
  );
}
