import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { FolderOpen } from "lucide-react";
import { beginOperation } from "../operations";
import { displayPath } from "../format";
import { Modal } from "./Modal";

interface BackupInfo {
  projects: Array<{
    id: string;
    name: string;
    windowsPath: string;
    drive: boolean;
    history: number;
  }>;
  archivedRegistrations: number;
  driveFiles: number;
}

interface ImportReview {
  projects: Array<{
    id: string;
    name: string;
    macPath: string | null;
    unchanged: number;
    changed: string[];
    unverified: string[];
    missing: string[];
    extra: number;
  }>;
  snapshots: number;
  driveFiles: number;
  token: string;
}

type Roots = Record<string, string | null>;

export function WindowsImport() {
  const [visible, setVisible] = useState(false);
  const [backup, setBackup] = useState("");
  const [source, setSource] = useState<BackupInfo | null>(null);
  const [roots, setRoots] = useState<Roots>({});
  const [review, setReview] = useState<ImportReview | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [complete, setComplete] = useState(false);

  function close() {
    if (busy) return;
    setVisible(false);
    setSource(null);
    setBackup("");
    setRoots({});
    setReview(null);
    setError("");
  }

  async function run(task: () => Promise<void>) {
    const release = beginOperation("windows-workspace-import");
    if (!release) return;
    setBusy(true);
    setError("");
    try {
      await task();
    } catch (failure) {
      setError(String(failure));
    } finally {
      release();
      setBusy(false);
    }
  }

  async function chooseBackup() {
    const path = await open({
      directory: true,
      title: "Choose the copied Windows ContextDock profile",
    });
    if (typeof path !== "string") return;
    await run(async () => {
      const inspected = await invoke<BackupInfo>("windows_import_inspect", {
        backup: path,
      });
      setBackup(path);
      setSource(inspected);
      setRoots({});
      setReview(null);
    });
  }

  async function chooseRoot(project: string, name: string) {
    const path = await open({
      directory: true,
      title: `Choose the Mac folder for ${name}`,
    });
    if (typeof path === "string") {
      setRoots((previous) => ({ ...previous, [project]: path }));
      setReview(null);
    }
  }

  async function importWorkspace() {
    if (!review) return;
    await run(async () => {
      await invoke<void>("windows_import_apply", {
        request: { backup, roots },
        token: review.token,
      });
      setVisible(false);
      setComplete(true);
      setReview(null);
      setSource(null);
      setBackup("");
      setRoots({});
    });
  }

  return (
    <section
      className="panel settings"
      aria-labelledby="windows-import-heading"
    >
      <FolderOpen size={23} />
      <div>
        <h2 id="windows-import-heading">Import Windows workspace</h2>
        <p>
          Bring project registrations, saved history and existing Drive links
          into an empty Mac workspace.
        </p>
        <button
          onClick={() => {
            setComplete(false);
            setVisible(true);
          }}
        >
          Start Windows import
        </button>
        {complete && (
          <p role="status">
            Workspace imported. Drive is paused. Sign in using the original
            Desktop OAuth client and Google account, then complete the handoff
            in each project's Drive tab.
          </p>
        )}
      </div>
      {visible && (
        <Modal title="Import Windows workspace" close={close}>
          <p>
            On Windows, quit ContextDock from its tray menu. Copy{" "}
            <code>%LOCALAPPDATA%\com.contextdock.desktop</code> to the Mac,
            including its database and snapshots.
          </p>
          {!review && (
            <>
              <button
                disabled={busy}
                onClick={() =>
                  void chooseBackup().catch((e) => setError(String(e)))
                }
              >
                {source
                  ? "Choose another backup"
                  : "Choose Windows backup folder"}
              </button>
              {backup && <p className="full-path">{backup}</p>}
              {source && (
                <>
                  <p>
                    {source.projects.length} projects ·{" "}
                    {source.archivedRegistrations} removed registrations ·{" "}
                    {source.driveFiles} saved Drive file mappings
                  </p>
                  <ul className="drive-documents">
                    {source.projects.map((project) => (
                      <li key={project.id}>
                        <strong>{project.name}</strong>
                        <p className="full-path">
                          {displayPath(project.windowsPath)}
                        </p>
                        <p>
                          {project.history} history entries
                          {project.drive ? " · Saved Drive settings" : ""}
                        </p>
                        {typeof roots[project.id] === "string" && (
                          <p className="full-path">{roots[project.id]}</p>
                        )}
                        <div className="toolbar-actions">
                          <button
                            disabled={busy}
                            onClick={() =>
                              void chooseRoot(project.id, project.name).catch(
                                (e) => setError(String(e)),
                              )
                            }
                          >
                            Choose Mac folder
                          </button>
                          <label>
                            <input
                              type="checkbox"
                              checked={roots[project.id] === null}
                              disabled={busy}
                              onChange={(event) => {
                                const leaveUnavailable = event.target.checked;
                                setRoots((previous) => {
                                  const next = { ...previous };
                                  if (leaveUnavailable) next[project.id] = null;
                                  else delete next[project.id];
                                  return next;
                                });
                              }}
                            />{" "}
                            Leave unavailable
                          </label>
                        </div>
                      </li>
                    ))}
                  </ul>
                  <button
                    className="primary"
                    disabled={
                      busy ||
                      source.projects.some((project) => !(project.id in roots))
                    }
                    onClick={() =>
                      void run(async () => {
                        setReview(
                          await invoke<ImportReview>("windows_import_review", {
                            request: { backup, roots },
                          }),
                        );
                      })
                    }
                  >
                    Review import
                  </button>
                </>
              )}
            </>
          )}
          {review && (
            <>
              <p>
                {review.snapshots} saved snapshots · {review.driveFiles} Drive
                file mappings. Publishing is paused until the handoff is
                completed for each project.
              </p>
              <ul className="drive-documents">
                {review.projects.map((project) => (
                  <li key={project.id}>
                    <strong>{project.name}</strong>
                    {project.macPath ? (
                      <>
                        <p className="full-path">{project.macPath}</p>
                        <p>
                          {project.unchanged} verified matches ·{" "}
                          {project.changed.length} changed ·{" "}
                          {project.unverified.length} without prior hashes ·{" "}
                          {project.missing.length} missing · {project.extra}{" "}
                          additional
                        </p>
                        {project.changed.length +
                          project.unverified.length +
                          project.missing.length >
                          0 && (
                          <details>
                            <summary>Review file differences</summary>
                            <ul>
                              {project.changed.map((path) => (
                                <li key={`changed:${path}`}>
                                  Changed · {path}
                                </li>
                              ))}
                              {project.unverified.map((path) => (
                                <li key={`unverified:${path}`}>
                                  No prior hash · {path}
                                </li>
                              ))}
                              {project.missing.map((path) => (
                                <li key={`missing:${path}`}>
                                  Missing · {path}
                                </li>
                              ))}
                            </ul>
                          </details>
                        )}
                      </>
                    ) : (
                      <p>Unavailable until you reassign its project folder.</p>
                    )}
                  </li>
                ))}
              </ul>
              <div className="toolbar-actions">
                <button disabled={busy} onClick={() => setReview(null)}>
                  Edit folder mappings
                </button>
                <button
                  className="primary"
                  disabled={busy}
                  onClick={() => void importWorkspace()}
                >
                  Import reviewed workspace
                </button>
              </div>
            </>
          )}
          {busy && (
            <p role="status">Checking the Windows backup and Mac folders…</p>
          )}
          {error && <p role="alert">{error}</p>}
        </Modal>
      )}
    </section>
  );
}
