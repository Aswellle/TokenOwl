import { useEffect, useState } from "react";
import { bridgeErrorText } from "../../../lib/tauri";
import { copy } from "../../../styles/copy";
import type { DashboardBridge, MagpieActivity, MagpieSettings } from "../../../types";

/**
 * Three distinct activity provenances, deliberately never summed:
 * provider-reported quota, local agent sessions, and the optional Magpie
 * gateway ledger. The Magpie controls are opt-in and loopback-only in Rust.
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
  const [confirmClear, setConfirmClear] = useState(false);
  const [clearing, setClearing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    void Promise.all([bridge.getMagpieSettings(), bridge.magpieActivity(30)])
      .then(([nextSettings, nextActivity]) => {
        if (!active) return;
        setSettings(nextSettings);
        setEnabled(nextSettings.enabled);
        setUrl(nextSettings.baseUrl ?? "");
        setActivity(nextActivity);
      })
      .catch((cause) => {
        if (active) setError(`${copy.requestActivity.loadFailed} ${bridgeErrorText(cause)}`);
      });
    return () => {
      active = false;
    };
  }, [bridge, reloadSignal]);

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
      setNotice(copy.requestActivity.synced(result.applied));
      setActivity(await bridge.magpieActivity(30));
    } catch (cause) {
      setError(`${copy.requestActivity.syncFailed} ${bridgeErrorText(cause)}`);
    } finally {
      setBusy(false);
    }
  };

  const clear = async () => {
    setClearing(true);
    setError(null);
    setNotice(null);
    try {
      const removed = await bridge.clearMagpie();
      setActivity(await bridge.magpieActivity(30));
      setConfirmClear(false);
      setNotice(copy.requestActivity.cleared(removed));
    } catch (cause) {
      setError(`${copy.requestActivity.clearFailed} ${bridgeErrorText(cause)}`);
    } finally {
      setClearing(false);
    }
  };

  const number = (value: number) => value.toLocaleString("zh-CN");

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
          {settings?.ledgerDetected && (
            <p className="request-activity__hint">{copy.requestActivity.ledgerDetected}</p>
          )}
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
          {!settings?.enabled && (
            <p className="request-activity__hint">{copy.requestActivity.disabledHint}</p>
          )}
          {error && (
            <p className="form__error" role="alert">
              {error}
            </p>
          )}
          {notice && (
            <p className="request-activity__notice" role="status">
              {notice}
            </p>
          )}
          {activity && (settings?.enabled || activity.requestCount > 0) && (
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
            </dl>
          )}
          {activity && activity.requestCount === 0 && settings?.enabled && (
            <p className="request-activity__hint">{copy.requestActivity.noData}</p>
          )}
        </article>
      </div>
    </section>
  );
}
