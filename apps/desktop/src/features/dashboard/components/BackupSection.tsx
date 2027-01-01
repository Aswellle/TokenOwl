import { useEffect, useRef, useState } from "react";
import { AlertDialog } from "../../../components/AlertDialog";
import { copy } from "../../../styles/copy";
import { IconRefresh } from "../../../components/icons";
import type {
  AccountConfigExportResult,
  AccountImportEntryViewModel,
  AccountImportPreview,
  AccountViewModel,
  DashboardBridge,
  PickedImportFile,
} from "../../../types";

type RowState =
  | { status: "importing" }
  | { status: "imported" }
  | { status: "unverified" }
  | { status: "failed"; message?: string };

interface PendingLan {
  entry: AccountImportEntryViewModel;
  apiKey: string;
  token: string;
}

function apiFormatOf(entry: AccountImportEntryViewModel): "openai_compatible" | "anthropic" | "gemini" {
  if (entry.apiFormat === "anthropic") return "anthropic";
  if (entry.apiFormat === "gemini") return "gemini";
  return "openai_compatible";
}

/**
 * Secret-free account backup. Export selects account configs only; import
 * loads a backup — picked through the native dialog or pasted — previews it,
 * then each row requires a fresh API key and goes through the normal create
 * path (first-refresh verification and LAN consent included). Nothing is
 * created by the preview itself.
 */
export function BackupSection({
  bridge,
  accounts,
  onImported,
}: {
  bridge: DashboardBridge;
  accounts: AccountViewModel[];
  onImported: (account: AccountViewModel) => void;
}) {
  const [selected, setSelected] = useState<Set<string>>(
    () => new Set(accounts.map((account) => account.id)),
  );
  const [exporting, setExporting] = useState(false);
  const [exportResult, setExportResult] = useState<AccountConfigExportResult | null>(null);
  const [exportFailed, setExportFailed] = useState(false);
  const [payload, setPayload] = useState("");
  const [picking, setPicking] = useState(false);
  const [pickedName, setPickedName] = useState<string | null>(null);
  const [pickFailed, setPickFailed] = useState(false);
  const [previewing, setPreviewing] = useState(false);
  const [preview, setPreview] = useState<AccountImportPreview | null>(null);
  const [previewFailed, setPreviewFailed] = useState(false);
  const [keys, setKeys] = useState<Record<number, string>>({});
  const [rows, setRows] = useState<Record<number, RowState>>({});
  const [lanPending, setLanPending] = useState<PendingLan | null>(null);
  const lanTrigger = useRef<HTMLButtonElement | null>(null);
  const importButtons = useRef(new Map<number, HTMLButtonElement>());
  const initialized = useRef(false);

  // Select every account on the first non-empty load (the parent starts with
  // an empty list while the first IPC read is in flight), then only drop
  // selections for accounts that disappeared. A newly imported account is not
  // forced into the next export.
  useEffect(() => {
    setSelected((current) => {
      const existing = new Set(accounts.map((account) => account.id));
      if (!initialized.current && accounts.length > 0) {
        initialized.current = true;
        return existing;
      }
      const next = new Set([...current].filter((id) => existing.has(id)));
      return next.size === current.size ? current : next;
    });
  }, [accounts]);

  const toggle = (id: string, checked: boolean) => {
    setSelected((current) => {
      const next = new Set(current);
      if (checked) next.add(id);
      else next.delete(id);
      return next;
    });
  };

  const exportConfig = async () => {
    setExporting(true);
    setExportFailed(false);
    setExportResult(null);
    try {
      const result = await bridge.exportAccountConfig(
        accounts.filter((account) => selected.has(account.id)).map((account) => account.id),
      );
      setExportResult(result);
    } catch {
      setExportFailed(true);
    } finally {
      setExporting(false);
    }
  };

  const checkPayload = async (text: string = payload) => {
    setPreviewing(true);
    setPreviewFailed(false);
    setPreview(null);
    setRows({});
    setKeys({});
    try {
      const view = await bridge.previewAccountImport(text);
      setPreview(view);
    } catch {
      setPreviewFailed(true);
    } finally {
      setPreviewing(false);
    }
  };

  // The native dialog is modal, so only one pick can be in flight. Cancelling
  // leaves the form exactly as it was; a read file fills the textarea and is
  // previewed straight away, saving the user the second click.
  const pickFile = async () => {
    setPicking(true);
    setPickFailed(false);
    let file: PickedImportFile | null;
    try {
      file = await bridge.pickImportFile();
    } catch {
      setPickFailed(true);
      return;
    } finally {
      setPicking(false);
    }
    if (!file) return;
    setPayload(file.payload);
    setPickedName(file.fileName);
    await checkPayload(file.payload);
  };

  const createEntry = async (
    entry: AccountImportEntryViewModel,
    apiKey: string,
    lanConsentToken?: string,
  ) => {
    setRows((current) => ({ ...current, [entry.index]: { status: "importing" } }));
    try {
      const account = await bridge.createAccount({
        providerId: entry.providerId,
        label: entry.label,
        baseUrl: entry.baseUrl,
        quotaEndpoint: entry.quotaEndpoint ?? undefined,
        usageEndpoint: entry.usageEndpoint ?? undefined,
        balanceEndpoint: entry.balanceEndpoint ?? undefined,
        apiFormat: apiFormatOf(entry),
        apiKey,
        lanConsentToken,
      });
      onImported(account);
      setKeys((current) => {
        const next = { ...current };
        delete next[entry.index];
        return next;
      });
      setRows((current) => ({
        ...current,
        [entry.index]: {
          status: account.diagnostics?.status === "healthy" ? "imported" : "unverified",
        },
      }));
    } catch {
      setRows((current) => ({ ...current, [entry.index]: { status: "failed" } }));
    }
  };

  const importEntry = async (entry: AccountImportEntryViewModel) => {
    const apiKey = (keys[entry.index] ?? "").trim();
    if (!apiKey) {
      setRows((current) => ({
        ...current,
        [entry.index]: { status: "failed", message: copy.backup.missingKey },
      }));
      return;
    }
    setRows((current) => ({ ...current, [entry.index]: { status: "importing" } }));
    let token: string | null = null;
    try {
      token = await bridge.lanConsentBegin(entry.baseUrl);
    } catch {
      setRows((current) => ({ ...current, [entry.index]: { status: "failed" } }));
      return;
    }
    if (token) {
      setLanPending({ entry, apiKey, token });
      setRows((current) => {
        const next = { ...current };
        delete next[entry.index];
        return next;
      });
      return;
    }
    await createEntry(entry, apiKey);
  };

  return (
    <section className="section settings-card backup-section" aria-labelledby="backup-title">
      <div className="settings-card__head">
        <h2 className="settings-card__title" id="backup-title">
          {copy.backup.title}
        </h2>
        <p className="settings-card__intro">{copy.backup.intro}</p>
      </div>

      <div className="settings-group backup__block">
        <h3 className="backup__heading">{copy.backup.exportTitle}</h3>
        <p className="settings-group__intro">{copy.backup.exportIntro}</p>
        {accounts.length === 0 ? (
          <p className="history__note">{copy.backup.noAccounts}</p>
        ) : (
          <>
            <div className="backup__select-actions">
              <button
                className="btn btn--quiet"
                type="button"
                onClick={() => setSelected(new Set(accounts.map((account) => account.id)))}
              >
                {copy.backup.selectAll}
              </button>
              <button
                className="btn btn--quiet"
                type="button"
                onClick={() => setSelected(new Set())}
              >
                {copy.backup.selectNone}
              </button>
            </div>
            <ul className="backup__accounts">
              {accounts.map((account) => (
                <li key={account.id}>
                  <label>
                    <input
                      type="checkbox"
                      checked={selected.has(account.id)}
                      onChange={(event) => toggle(account.id, event.currentTarget.checked)}
                    />
                    <span>
                      <strong>{account.label}</strong> · {account.providerName}
                    </span>
                  </label>
                </li>
              ))}
            </ul>
            <button
              className="btn btn--outline"
              type="button"
              onClick={() => void exportConfig()}
              disabled={exporting || selected.size === 0}
            >
              <IconRefresh size={14} className={exporting ? "is-spinning" : undefined} />
              {exporting ? copy.backup.exporting : copy.backup.export}
            </button>
            {exportFailed && (
              <p className="form__error" role="alert">
                {copy.backup.exportFailed}
              </p>
            )}
            {exportResult && (
              <p className="history__note" role="status">
                {copy.backup.exported(exportResult.path, exportResult.accounts)}
              </p>
            )}
          </>
        )}
      </div>

      <div className="settings-group backup__block">
        <h3 className="backup__heading">
          <span className="step-badge">1</span>
          {copy.backup.stepPaste}
        </h3>
        <p className="settings-group__intro">{copy.backup.importIntro}</p>
        <div className="field">
          <div className="backup__source">
            <label className="field__label" htmlFor="backup-payload">
              {copy.backup.payloadLabel}
            </label>
            <button
              className="btn btn--quiet backup__pick"
              type="button"
              onClick={() => void pickFile()}
              disabled={picking || previewing}
            >
              {picking ? copy.backup.picking : copy.backup.pick}
            </button>
          </div>
          <textarea
            className="field__input mono backup__payload"
            id="backup-payload"
            rows={7}
            value={payload}
            placeholder={copy.backup.payloadPlaceholder}
            spellCheck={false}
            onChange={(event) => {
              setPayload(event.currentTarget.value);
              setPickedName(null);
              setPickFailed(false);
              setPreview(null);
              setPreviewFailed(false);
            }}
          />
        </div>
        {pickedName && (
          <p className="history__note" role="status">
            {copy.backup.picked(pickedName)}
          </p>
        )}
        {pickFailed && (
          <p className="form__error" role="alert">
            {copy.backup.pickFailed}
          </p>
        )}
        <div className="backup__actions">
          <button
            className="btn btn--outline"
            type="button"
            onClick={() => void checkPayload()}
            disabled={previewing || picking || payload.trim().length === 0}
          >
            {previewing ? copy.backup.previewing : copy.backup.preview}
          </button>
        </div>
        {previewFailed && (
          <p className="form__error" role="alert">
            {copy.backup.previewFailed}
          </p>
        )}
        {preview && (
          <div className="backup__preview">
            <h3 className="backup__heading">
              <span className="step-badge">2</span>
              {copy.backup.stepKeys}
            </h3>
            <p className="history__note" role="status">
              {copy.backup.previewSummary(
                preview.schemaVersion,
                preview.entries.length,
                new Date(preview.exportedAt * 1000).toLocaleString("zh-CN"),
              )}
            </p>
            {preview.entries.length === 0 && (
              <p className="history__note">{copy.backup.previewEmpty}</p>
            )}
            <ul className="backup__entries">
              {preview.entries.map((entry) => {
                const row = rows[entry.index];
                return (
                  <li key={entry.index} className="backup__entry">
                    <div className="backup__entry-head">
                      <span>
                        <strong>{entry.label}</strong> · {entry.providerName}
                      </span>
                      {entry.alreadyExists && (
                        <span className="cap-chip cap-chip--l3">{copy.backup.duplicate}</span>
                      )}
                      {!entry.importable && (
                        <span className="cap-chip cap-chip--l1">{copy.backup.unavailable}</span>
                      )}
                    </div>
                    <p className="backup__entry-detail mono">
                      {entry.providerId} · {entry.baseUrl}
                    </p>
                    {!entry.importable && entry.reason && (
                      <p className="form__error">{entry.reason}</p>
                    )}
                    {entry.importable && row?.status !== "imported" && row?.status !== "unverified" && (
                      <div className="backup__entry-import">
                        <label className="sr-only" htmlFor={`backup-key-${entry.index}`}>
                          {copy.backup.keyLabel(entry.label)}
                        </label>
                        <input
                          className="field__input secret-input"
                          id={`backup-key-${entry.index}`}
                          type="text"
                          autoComplete="off"
                          placeholder={copy.form.apiKeyPlaceholder}
                          spellCheck={false}
                          value={keys[entry.index] ?? ""}
                          onChange={(event) => {
                            const value = event.currentTarget.value;
                            setKeys((current) => ({ ...current, [entry.index]: value }));
                          }}
                        />
                        <button
                          className="btn btn--quiet"
                          type="button"
                          disabled={row?.status === "importing"}
                          ref={(node) => {
                            if (node) importButtons.current.set(entry.index, node);
                            else importButtons.current.delete(entry.index);
                          }}
                          onClick={() => {
                            lanTrigger.current = importButtons.current.get(entry.index) ?? null;
                            void importEntry(entry);
                          }}
                        >
                          {row?.status === "importing"
                            ? copy.backup.importing
                            : copy.backup.importEntry}
                        </button>
                      </div>
                    )}
                    {row?.status === "imported" && (
                      <p className="history__note" role="status">
                        {copy.backup.imported}
                      </p>
                    )}
                    {row?.status === "unverified" && (
                      <p className="form__error" role="status">
                        {copy.backup.unverified}
                      </p>
                    )}
                    {row?.status === "failed" && (
                      <p className="form__error" role="alert">
                        {row.message ?? copy.backup.importFailed}
                      </p>
                    )}
                  </li>
                );
              })}
            </ul>
          </div>
        )}
      </div>

      {lanPending && (
        <AlertDialog
          className="lan-consent"
          title={copy.backup.lanTitle}
          body={copy.backup.lanBody}
          confirmLabel={copy.backup.lanConfirm}
          cancelLabel={copy.actions.cancel}
          returnFocusTo={lanTrigger}
          onCancel={() => setLanPending(null)}
          onConfirm={() => {
            const pending = lanPending;
            setLanPending(null);
            void createEntry(pending.entry, pending.apiKey, pending.token);
          }}
        />
      )}
    </section>
  );
}
