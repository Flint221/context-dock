import { displayPath } from "./format";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import {
  AlertTriangle,
  Inbox,
  Check,
  Folder,
  FolderOpen,
  Plus,
  RefreshCw,
  Settings,
  ShieldCheck,
} from "lucide-react";
import { registry } from "./services/registry";
import type { Project, Snapshot } from "./types";

import { AddProject } from "./components/AddProject";
import { Projects } from "./components/Projects";
import { SettingsView } from "./components/Settings";
import { ProjectTabs, type ProjectTab } from "./components/ProjectTabs";
import { ProjectDetails } from "./components/ProjectDetails";
import { RemoveProject } from "./components/RemoveProject";
import { Modal } from "./components/Modal";
import { CurrentProcesses } from "./components/CurrentProcesses";
import { OperationStatus } from "./components/OperationStatus";
import { version } from "../package.json";
import { desktop, type DesktopStatus } from "./services/desktop";
import { PendingApprovals } from "./components/PendingApprovals";
import { UnsavedChanges } from "./UnsavedChanges";
import { useUnsavedChanges } from "./draftGuard";
type Page = "dashboard" | "projects" | "review" | "processes" | "settings";
export default function App() {
  return (
    <UnsavedChanges>
      <Workspace />
    </UnsavedChanges>
  );
}
function Workspace() {
  const guard = useUnsavedChanges();
  const [page, setPage] = useState<Page>("projects");
  const [data, setData] = useState<Snapshot>({
    projects: [],
    documents: [],
    theme: "system",
  });
  const [projectTab, setProjectTab] = useState<ProjectTab>("files");
  const [selected, setSelected] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<"rename" | "remove" | null>(null);
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [stopping, setStopping] = useState(false);
  const [desktopStatus, setDesktopStatus] = useState<DesktopStatus | null>(
    null,
  );
  const [reviewProject, setReviewProject] = useState<string | null>(null);
  useEffect(() => {
    let active = true;
    const stops: (() => void)[] = [];
    const read = () =>
      void desktop
        .read()
        .then((v) => {
          if (active) setDesktopStatus(v);
        })
        .catch((e) => {
          if (active) setError(String(e));
        });
    read();
    const keep = (s: () => void) => {
      if (active) stops.push(s);
      else s();
    };
    desktop
      .onStopping(() => setStopping(true))
      .then(keep)
      .catch((e) => {
        if (active) setError(String(e));
      });
    desktop
      .subscribe(read)
      .then(keep)
      .catch((e) => {
        if (active) setError(String(e));
      });
    desktop
      .onRoute((route) => {
        if (!active) return;
        guard.request(() => {
          if (route.page === "project" && route.project) {
            setSelected(route.project);
            setPage("projects");
            setProjectTab("cloud");
          } else {
            setPage(route.page === "settings" ? "settings" : "review");
            setReviewProject(route.project);
            setSelected(null);
          }
        });
      })
      .then(keep)
      .catch((e) => {
        if (active) setError(String(e));
      });
    return () => {
      active = false;
      stops.forEach((s) => s());
    };
  }, [guard]);
  const route = `${page}:${page === "projects" ? (selected ?? "list") : ""}`;
  useLayoutEffect(() => {
    window.scrollTo({ top: 0, left: 0, behavior: "instant" });
  }, [route]);
  const active = useRef(false);
  const readSequence = useRef(0);
  const load = useCallback(async () => {
    const sequence = ++readSequence.current;
    const snapshot = await registry.snapshot();
    if (active.current && sequence === readSequence.current) {
      setData(snapshot);
      setLoaded(true);
    }
  }, []);
  useEffect(() => {
    active.current = true;
    const refresh = () =>
      load().catch((e) => {
        if (active.current) setError(String(e));
      });
    refresh();
    let unlisten: (() => void) | undefined;
    registry
      .subscribe(refresh)
      .then((stop) => {
        if (active.current) unlisten = stop;
        else stop();
      })
      .catch((e) => {
        if (active.current) setError(String(e));
      });
    return () => {
      active.current = false;
      unlisten?.();
    };
  }, [load]);
  useEffect(() => {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const apply = () => {
      document.documentElement.dataset.theme =
        data.theme === "system"
          ? media.matches
            ? "dark"
            : "light"
          : data.theme;
    };
    apply();
    media.addEventListener("change", apply);
    return () => media.removeEventListener("change", apply);
  }, [data.theme]);
  async function run(action: () => Promise<unknown>, success?: string) {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await action();
      await load();
      if (success) setNotice(success);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const project = data.projects.find((p) => p.id === selected);
  const localOnly = data.localOnly ?? false;
  const activeTab = localOnly ? "files" : projectTab;
  async function showProject(p: Project) {
    guard.request(() => {
      setPage("projects");
      setSelected(p.id);
      setProjectTab("files");
      void run(() => registry.refresh(p.id));
    });
  }

  return (
    <>
      <div className="app-shell" inert={stopping}>
        <aside>
          <div className="brand">
            <span className="brand-icon">
              <img src="/contextdock.svg" alt="" width={37} height={37} />
            </span>
            <div>
              ContextDock<small>PROJECT WORKSPACE</small>
            </div>
          </div>
          <div className="nav-label">WORKSPACE</div>
          <nav aria-label="Main navigation">
            {(
              [
                { id: "projects", label: "Projects", Icon: Folder },
                { id: "review", label: "Pending approvals", Icon: Inbox },
                { id: "settings", label: "Settings", Icon: Settings },
              ] as const
            ).map(({ id, label, Icon }) => (
              <button
                key={id}
                aria-current={page === id ? "page" : undefined}
                className={page === id ? "active" : ""}
                onClick={() =>
                  guard.request(() => {
                    setPage(id);
                    setSelected(null);
                  })
                }
              >
                <Icon size={18} />
                {label}
                {id === "projects" && (
                  <span className="nav-count">{data.projects.length}</span>
                )}
                {id === "review" && (
                  <span className="nav-count">
                    {desktopStatus?.pending ?? 0}
                  </span>
                )}
              </button>
            ))}
          </nav>
          <div className="sidebar-footer">
            <ShieldCheck size={17} />
            <span>
              Local by design
              <small>
                {localOnly
                  ? "Latest files on this Mac."
                  : "Latest files, optional Drive publishing."}
              </small>
            </span>
          </div>
        </aside>
        <main>
          <header
            className={
              project && page === "projects" ? "project-header" : undefined
            }
          >
            {project && page === "projects" ? (
              <>
                <div className="project-header-name" title={project.name}>
                  <Folder size={20} />
                  <h1>{project.name}</h1>
                </div>
                <ProjectTabs
                  tab={activeTab}
                  localOnly={localOnly}
                  select={(tab) => {
                    if (tab !== projectTab)
                      guard.request(() => {
                        setProjectTab(tab);
                        window.scrollTo({ top: 0, behavior: "instant" });
                      });
                  }}
                />
              </>
            ) : (
              <div className="breadcrumb">
                Workspace <span>/</span>{" "}
                {page === "dashboard"
                  ? "Dashboard"
                  : page === "settings"
                    ? "Settings"
                    : page === "review"
                      ? "Pending approvals"
                      : page === "processes"
                        ? "Current processes"
                        : "Projects"}
                {project && page === "projects" && (
                  <>
                    {" "}
                    <span>/</span> {project.name}
                  </>
                )}
              </div>
            )}
            <span className="local-label">
              <span /> Offline ready
            </span>
          </header>
          <div className="content">
            {!localOnly && desktopStatus?.uploadsPaused && (
              <div role="status" className="banner warning">
                {desktopStatus.batterySaverActive &&
                desktopStatus.pauseOnBatterySaver !== false &&
                !desktopStatus.uploadsManuallyPaused
                  ? "Windows battery saver has paused new uploads. They resume automatically when battery saver turns off."
                  : "Uploads are paused. Local file monitoring continues."}
                <button
                  onClick={() =>
                    desktopStatus.batterySaverActive &&
                    desktopStatus.pauseOnBatterySaver !== false &&
                    !desktopStatus.uploadsManuallyPaused
                      ? guard.request(() => setPage("settings"))
                      : void desktop
                          .setting("uploadsPaused", false)
                          .catch((e) => setError(String(e)))
                  }
                >
                  {desktopStatus.batterySaverActive &&
                  desktopStatus.pauseOnBatterySaver !== false &&
                  !desktopStatus.uploadsManuallyPaused
                    ? "Battery saver settings"
                    : "Resume uploads"}
                </button>
              </div>
            )}
            {desktopStatus?.error && (
              <p role="alert" className="error-text">
                {desktopStatus.error}
              </p>
            )}
            {error && (
              <div role="alert" className="banner error">
                <AlertTriangle size={18} />
                <span>{error}</span>
                <button onClick={() => void run(load)}>Retry</button>
              </div>
            )}
            {notice && (
              <div role="status" className="banner">
                <Check size={16} />
                {notice}
              </div>
            )}
            <OperationStatus busy={busy} message="Reading local metadata…" />
            <div className="page-scene" key={route}>
              {!(page === "projects" && project) && (
                <div className="page-heading">
                  <div>
                    <div className="eyebrow">
                      {page === "processes"
                        ? "LOCAL ACTIVITY, AT A GLANCE"
                        : page === "settings"
                          ? "MAKE YOURSELF AT HOME"
                          : "YOUR DOCUMENTATION, CONNECTED"}
                    </div>
                    <h1>
                      {page === "dashboard"
                        ? "Workspace overview"
                        : page === "settings"
                          ? "Settings"
                          : page === "review"
                            ? "Pending approvals"
                            : page === "processes"
                              ? "Current processes"
                              : project?.name || "Projects"}
                    </h1>
                    <p>
                      {page === "dashboard"
                        ? "A clear view of your projects and the documents behind them."
                        : page === "settings"
                          ? "Make ContextDock feel at home."
                          : page === "review"
                            ? localOnly
                              ? "Review new files before they join tracking."
                              : "Review new files before they join tracking and Drive publication."
                            : page === "processes"
                              ? "See what’s running locally. Preview it, identify it, and stop it when you’re done."
                              : project
                                ? localOnly
                                  ? "Track the latest documents in your project folder."
                                  : "Track the latest documents and their verified Drive copies."
                                : "Existing folders. Independent documents. One place to find them."}
                    </p>
                  </div>
                  {(page === "dashboard" || page === "projects") && (
                    <div className="toolbar-actions">
                      <button
                        disabled={busy || !loaded}
                        onClick={() =>
                          guard.request(
                            () =>
                              void run(
                                () => registry.refreshFolders(),
                                "Saved project folders checked. Reconnected folders resume their saved settings.",
                              ),
                          )
                        }
                      >
                        <RefreshCw size={17} /> Refresh folders
                      </button>
                      <button
                        className="primary"
                        disabled={busy || !loaded}
                        onClick={() => guard.request(() => setAdding(true))}
                      >
                        <Plus size={17} /> Add project
                      </button>
                    </div>
                  )}
                </div>
              )}
              {page === "processes" ? (
                <CurrentProcesses />
              ) : !loaded ? (
                <section className="panel empty">
                  <h2>
                    {error
                      ? "Unable to load your workspace"
                      : "Opening your local workspace…"}
                  </h2>
                  <p>
                    {error
                      ? "Use Retry above to reconnect to the application."
                      : "Loading saved project registrations."}
                  </p>
                </section>
              ) : page === "review" ? (
                <PendingApprovals
                  localOnly={localOnly}
                  project={reviewProject}
                  openProject={(id) => {
                    setSelected(id);
                    setPage("projects");
                    setProjectTab("files");
                  }}
                />
              ) : page === "settings" ? (
                <SettingsView
                  localOnly={localOnly}
                  openTools={() => guard.request(() => setPage("processes"))}
                  theme={data.theme}
                  busy={busy}
                  changeTheme={(theme) => void run(() => registry.theme(theme))}
                />
              ) : page === "projects" && project ? (
                <ProjectDetails
                  key={project.id}
                  tab={activeTab}
                  localOnly={localOnly}
                  project={project}
                  changed={load}
                  documents={data.documents.filter(
                    (d) => d.projectId === project.id,
                  )}
                  busy={busy}
                  back={() => guard.request(() => setSelected(null))}
                  copy={() =>
                    void run(
                      () =>
                        navigator.clipboard.writeText(
                          displayPath(project.path),
                        ),
                      "Folder path copied.",
                    )
                  }
                  open={() => void run(() => registry.open(project.id))}
                  rename={() => {
                    setName(project.name);
                    setEditing("rename");
                  }}
                  remove={() => guard.request(() => setEditing("remove"))}
                  refresh={() =>
                    void run(
                      () => registry.refresh(project.id),
                      "Document metadata refreshed.",
                    )
                  }
                />
              ) : data.projects.length === 0 ? (
                <section className="panel empty welcome">
                  <span className="welcome-icon">
                    <FolderOpen size={36} />
                  </span>
                  <h2>A home for your project documentation</h2>
                  <p>
                    Register an existing folder with a name you recognize.
                    <br />
                    ContextDock finds its Markdown and Word documents, while
                    your files stay exactly where they are.
                  </p>
                  <button className="primary" onClick={() => setAdding(true)}>
                    <Plus size={17} />
                    Add your first project
                  </button>
                  <small>
                    Read-only discovery · Local storage · No account needed
                  </small>
                </section>
              ) : page === "projects" ? (
                <Projects
                  projects={data.projects}
                  busy={busy}
                  showProject={showProject}
                />
              ) : (
                <Projects
                  projects={data.projects}
                  busy={busy}
                  showProject={showProject}
                />
              )}
            </div>
          </div>
          <footer>
            <span>ContextDock {version}</span>
            <span>
              {localOnly
                ? "Apple Silicon · Local tracking"
                : "Latest files · Optional verified Drive publication"}
            </span>
          </footer>
        </main>
        {adding && (
          <AddProject
            close={() => setAdding(false)}
            save={async (n, p) => {
              setBusy(true);
              try {
                const id = await registry.add(n, p);
                await load();
                setSelected(id);
                setProjectTab("files");
                setPage("projects");
              } finally {
                setBusy(false);
              }
            }}
          />
        )}
        {editing === "remove" && project && (
          <RemoveProject
            localOnly={localOnly}
            project={project}
            close={() => setEditing(null)}
            removed={(snapshot) => {
              // Reuse the verified removal readback; an older read must not restore it.
              readSequence.current += 1;
              setData(snapshot);
              setLoaded(true);
              setPage("projects");
              setSelected(null);
              setEditing(null);
              setError("");
              setNotice(
                "Project removed. Local files and captured history retained.",
              );
            }}
          />
        )}
        {editing === "rename" && project && (
          <Modal
            title="Rename project"
            close={() => {
              if (!busy) setEditing(null);
            }}
          >
            <form
              onSubmit={(e) => {
                e.preventDefault();
                void run(async () => {
                  await registry.rename(project.id, name);
                  setEditing(null);
                });
              }}
            >
              <label>
                Project name
                <input
                  autoFocus
                  data-autofocus
                  required
                  maxLength={120}
                  value={name}
                  disabled={busy}
                  onChange={(e) => setName(e.target.value)}
                />
              </label>
              {error && (
                <p role="alert" className="error">
                  {error}
                </p>
              )}
              <div className="actions">
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => setEditing(null)}
                >
                  Cancel
                </button>
                <button disabled={busy || !name.trim()} className="primary">
                  {busy ? "Saving…" : "Save name"}
                </button>
              </div>
            </form>
          </Modal>
        )}
      </div>
      {stopping && (
        <div className="shutdown-overlay" role="status" aria-live="polite">
          <section className="panel">
            <h2>Finishing background work…</h2>
            <p>
              Waiting for the current operation to finish safely before exiting.
              Pending work will resume next time.
            </p>
            <progress aria-label="Finishing background work" />
          </section>
        </div>
      )}
    </>
  );
}
