import { useCallback, useEffect, useRef, useState } from "react";
import { drive, type DriveProject } from "../drive";
import { beginOperation } from "../operations";
import { date } from "../format";
import { registry } from "../services/registry";

export function DrivePanel({
  project,
  isMac = false,
}: {
  project: string;
  isMac?: boolean;
}) {
  const [view, setView] = useState<DriveProject | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("");
  const [pausing, setPausing] = useState(false);
  const [cleanupBusy, setCleanupBusy] = useState(false);
  const [windowsStopped, setWindowsStopped] = useState(false);
  const alive = useRef(true);
  const sequence = useRef(0);
  const refresh = useCallback(async () => {
    const request = ++sequence.current;
    const next = await drive.project(project);
    if (alive.current && request === sequence.current) setView(next);
    return next;
  }, [project]);
  useEffect(() => {
    alive.current = true;
    let disposed = false;
    const stops: (() => void)[] = [];
    const keep = (stop: () => void) => {
      if (!disposed) stops.push(stop);
      else stop();
    };
    void refresh().catch((e) => {
      if (alive.current) setError(String(e));
    });
    void drive
      .subscribe(project, async () => {
        await refresh();
      })
      .then(keep)
      .catch((e) => {
        if (alive.current) setError(String(e));
      });
    void registry
      .subscribe(async () => {
        await refresh();
      })
      .then(keep)
      .catch((e) => {
        if (alive.current) setError(String(e));
      });
    return () => {
      alive.current = false;
      disposed = true;
      stops.forEach((stop) => stop());
    };
  }, [project, refresh]);
  async function run(
    task: () => Promise<void>,
    success: string,
    verify?: (next: DriveProject) => boolean,
  ) {
    const release = beginOperation(`drive-publication:${project}`);
    if (!release) return;
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await task();
      const next = await refresh();
      if (verify && !verify(next))
        throw new Error(
          "Drive did not confirm the requested publication state. Review status and retry.",
        );
      if (alive.current) setMessage(success);
    } catch (e) {
      const reason = e instanceof Error ? e.message : String(e);
      if (alive.current) setError(reason);
      try {
        const next = await refresh();
        const persisted = [
          next.error,
          ...next.documents.map((d) => d.error),
        ].filter((value): value is string => !!value);
        // Render journaled failures from live state so a successful background
        // retry can retire them. Keep unsaved operation failures actionable.
        if (
          alive.current &&
          (persisted.includes(reason) || persisted.join(" ") === reason)
        )
          setError("");
      } catch {
        /* Preserve the actionable failure. */
      }
    } finally {
      release();
      if (alive.current) setBusy(false);
    }
  }
  async function pause() {
    const release = beginOperation(`drive-pause:${project}`);
    if (!release) return;
    setPausing(true);
    setError("");
    setMessage("");
    try {
      await drive.configure(project, false, view?.automatic ?? true);
      const next = await refresh();
      if (next.enabled)
        throw new Error("The publication pause did not save. Retry pausing.");
      if (alive.current)
        setMessage(
          "Drive publication paused. Any in-flight request will finish safely; no new upload will start.",
        );
    } catch (e) {
      if (alive.current) setError(String(e));
    } finally {
      release();
      if (alive.current) setPausing(false);
    }
  }
  async function setRecycling(recycle: boolean) {
    const release = beginOperation(`drive-recycling:${project}`);
    if (!release) return;
    setCleanupBusy(true);
    setError("");
    setMessage("");
    try {
      await drive.recycling(project, recycle);
      const next = await refresh();
      if (next.recycle !== recycle)
        throw new Error(
          "The recycling preference did not save. Refresh and retry.",
        );
      if (alive.current)
        setMessage(
          recycle
            ? "Older-file recycling enabled. A fresh verified publication is required before cleanup."
            : "Older-file recycling disabled. Your files are kept.",
        );
    } catch (e) {
      if (alive.current) setError(String(e));
    } finally {
      release();
      if (alive.current) setCleanupBusy(false);
    }
  }
  return (
    <section
      className="panel cloud-panel"
      aria-labelledby="drive-publication-heading"
    >
      <h2 id="drive-publication-heading">Google Drive publication</h2>
      <p>
        Keep one cloud file for each selected document. New versions replace its
        contents and filename while keeping its Drive link.
      </p>
      {view && (
        <>
          {view.enabled &&
            (!view.rootReady || !(view.folderReady ?? !!view.folderId)) && (
              <div className="banner warning">
                <p>
                  Choose your existing ContextDock root in Settings, then select
                  this project's existing folder below. Create folders here only
                  when this project has no existing Drive destination.
                </p>
                <button
                  disabled={busy || !view.connected || !view.rootReady}
                  onClick={() =>
                    void run(
                      () => drive.chooseProjectFolder(project),
                      "Existing project folder selected. Its Drive identity is saved.",
                      (next) => !!next.folderId && (next.folderReady ?? true),
                    )
                  }
                >
                  Choose existing Drive project folder
                </button>
                <button
                  disabled={busy || !view.connected}
                  onClick={() =>
                    void run(
                      () => drive.createFolders(project),
                      "Drive folders are ready. No documents were uploaded.",
                      (next) => next.rootReady && !!next.folderId,
                    )
                  }
                >
                  Create Drive folders
                </button>
              </div>
            )}
          {!view.connected && (
            <p>
              Connect the project's Google Drive account in Settings to publish.
              Your local files remain available.
            </p>
          )}
          {view.handoff && (
            <section
              className="banner warning"
              aria-label="Windows publishing handoff"
            >
              {view.handoff === "reauthorize" ? (
                <p>
                  Sign in again in Settings using the original Desktop OAuth
                  client and Google account from Windows.
                </p>
              ) : (
                <>
                  <p>
                    Pause publication for this project on Windows and wait for
                    any active upload to finish. ContextDock will check the
                    saved Drive folders and files before you can enable
                    publication here.
                  </p>
                  <label>
                    <input
                      type="checkbox"
                      checked={windowsStopped}
                      disabled={busy}
                      onChange={(event) =>
                        setWindowsStopped(event.target.checked)
                      }
                    />
                    Windows has stopped publishing this project
                  </label>
                  <button
                    disabled={busy || !view.connected || !windowsStopped}
                    onClick={() =>
                      void run(
                        () => drive.verifyHandoff(project),
                        "Saved Drive links verified. Enable publication here when you are ready.",
                        (next) => !next.handoff,
                      )
                    }
                  >
                    Verify imported Drive links
                  </button>
                </>
              )}
            </section>
          )}
          <label className="check-row">
            <input
              type="checkbox"
              checked={view.enabled}
              disabled={
                busy || !!view.handoff || (!view.connected && !view.enabled)
              }
              onChange={(e) => {
                const enabled = e.target.checked;
                void run(
                  () => drive.configure(project, enabled, true),
                  enabled
                    ? "Drive publication enabled. Stable saves will publish automatically once the Drive folders are ready."
                    : "Drive publication paused. Cloud files are kept.",
                  (next) => next.enabled === enabled,
                );
              }}
            />
            Publish this project to Google Drive
          </label>
          <div className="cloud-actions">
            {view.enabled && !view.automatic && (
              <button
                disabled={busy || !view.connected}
                onClick={() =>
                  void run(
                    () => drive.configure(project, true, true),
                    "Automatic publication enabled. Stable saves will publish after settling.",
                    (next) => next.enabled && next.automatic,
                  )
                }
              >
                Enable automatic publication
              </button>
            )}
            {view.enabled && (
              <button disabled={pausing} onClick={() => void pause()}>
                Pause publication
              </button>
            )}
            <button
              className="primary"
              disabled={
                busy ||
                !view.enabled ||
                !view.connected ||
                !view.rootReady ||
                !(view.folderReady ?? !!view.folderId)
              }
              onClick={() =>
                void run(
                  () => drive.publish(project),
                  "Latest files published and verified.",
                  (next) =>
                    next.documents.length > 0 &&
                    next.documents.every((d) => d.state === "synced"),
                )
              }
            >
              Publish latest
            </button>
            <button
              disabled={busy}
              onClick={() =>
                void run(async () => {
                  await refresh();
                }, "Drive status refreshed.")
              }
            >
              Refresh publication status
            </button>
          </div>
          {view.documents.length > 0 && (
            <ul>
              {view.documents.map((document) => (
                <li key={document.documentId}>
                  <strong>
                    {document.pendingName ||
                      document.verifiedName ||
                      "Waiting for file"}
                  </strong>{" "}
                  · {document.state}
                  {document.verifiedAt && (
                    <> · Verified {date(document.verifiedAt)}</>
                  )}
                  {document.error && <p role="alert">{document.error}</p>}
                </li>
              ))}
            </ul>
          )}
          {view.error && !error && <p role="alert">{view.error}</p>}
          {view.cleanupError && (
            <p role="alert">
              Older-file cleanup needs attention: {view.cleanupError}
            </p>
          )}
          <details>
            <summary>Optional local cleanup</summary>
            <label className="check-row">
              <input
                type="checkbox"
                checked={view.recycle}
                disabled={
                  cleanupBusy ||
                  (!view.recycle && (busy || !view.connected || !view.enabled))
                }
                onChange={(e) => {
                  void setRecycling(e.target.checked);
                }}
              />
              {isMac
                ? "Move unchanged older local versions to Trash"
                : "Recycle unchanged older local versions"}
            </label>
            <p>
              Off by default. After ContextDock checks the latest copy on Drive,
              eligible numbered older versions go to the{" "}
              {isMac ? "macOS Trash" : "Windows Recycle Bin"}. The newest
              working file, changed files, and ambiguous versions stay in place.{" "}
              {isMac
                ? "Trash cleanup requires a writable local APFS volume."
                : "Automatic recycling supports local fixed NTFS and exFAT drives."}
            </p>
            <p>
              ContextDock restores interrupted moves when the original path is
              free.{" "}
              {isMac
                ? "For a completed move, look for the document name in Trash with an added ContextDock suffix. Drag it back to the original project folder and restore its original filename."
                : "Restoring from the Windows Recycle Bin returns the file to .contextdock/recycle. Move it back to its original project location when needed."}
            </p>
            {view.cleanupError && (
              <button
                disabled={busy}
                onClick={() =>
                  void run(
                    () => drive.recoverCleanup(project),
                    "Interrupted cleanup checked. Available safety files were restored where their original paths were free.",
                    (next) => !next.cleanupError,
                  )
                }
              >
                Retry interrupted cleanup
              </button>
            )}
          </details>
        </>
      )}
      {busy && (
        <p role="status">Publishing and checking the exact cloud contents…</p>
      )}
      {message && <p role="status">{message}</p>}
      {error && <p role="alert">{error}</p>}
      <p>
        Local files are the source of truth. This publishes to Drive without
        importing cloud edits. Older local files stay in place unless you enable
        optional recycling.
      </p>
    </section>
  );
}
