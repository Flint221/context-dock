import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  ChevronDown,
  ChevronRight,
  FileText,
  Folder,
  Save,
  Trash2,
} from "lucide-react";
import { registry } from "../services/registry";
import type { ForgetPlan, PathRule, PathSelectionView } from "../types";
import { useUnsavedChanges } from "../draftGuard";
import { beginOperation } from "../operations";
import { OperationStatus } from "./OperationStatus";
import { Modal } from "./Modal";
import { selectionPathKey } from "../format";
const ruleSignature = (rules: PathRule[], literalPaths: boolean) =>
  JSON.stringify(
    rules
      .map((r) => ({
        path: selectionPathKey(r.path, literalPaths),
        kind: r.kind,
      }))
      .sort(
        (a, b) => a.path.localeCompare(b.path) || a.kind.localeCompare(b.kind),
      ),
  );
const pathIncluded = (
  rules: PathRule[],
  path: string,
  key: (path: string) => string,
) =>
  !rules.some(
    (r) =>
      key(r.path) === key(path) ||
      (r.kind === "folder" &&
        (!r.path || key(path).startsWith(`${key(r.path)}/`))),
  );
interface Node {
  path: string;
  name: string;
  kind: "folder" | "file";
  children: Node[];
  status: string;
  isNew: boolean;
}
function nodes(view: PathSelectionView): Node {
  const root: Node = {
    path: "",
    name: "Project folder",
    kind: "folder",
    children: [],
    status: "available",
    isNew: false,
  };
  const map = new Map<string, Node>([["", root]]);
  const add = (
    path: string,
    kind: "folder" | "file",
    status: string,
    isNew = false,
  ): Node => {
    path = view.literalPaths ? path : path.replaceAll("\\", "/");
    const id = selectionPathKey(path, view.literalPaths);
    const existing = map.get(id);
    if (existing) return existing;
    const split = path.lastIndexOf("/");
    const parent = add(
      split < 0 ? "" : path.slice(0, split),
      "folder",
      "available",
    );
    const node: Node = {
      path,
      name: path.slice(split + 1),
      kind,
      children: [],
      status,
      isNew,
    };
    map.set(id, node);
    parent.children.push(node);
    return node;
  };
  view.entries.forEach((e) => add(e.path, e.kind, e.status, e.new));
  for (const node of map.values())
    node.children.sort(
      (a, b) =>
        (a.kind === b.kind ? 0 : a.kind === "folder" ? -1 : 1) ||
        a.name.localeCompare(b.name),
    );
  return root;
}
function TreeRow({
  node,
  rules,
  toggle,
  disabled,
  forget,
  forgetDisabled,
  literalPaths,
  ancestorExcluded = false,
}: {
  node: Node;
  rules: PathRule[];
  toggle: (node: Node, include: boolean) => void;
  disabled: boolean;
  forget: (path: string) => void;
  forgetDisabled: boolean;
  literalPaths: boolean;
  ancestorExcluded?: boolean;
}) {
  const [open, setOpen] = useState(node.path === "");
  const [limit, setLimit] = useState(100);
  const key = (path: string) => selectionPathKey(path, literalPaths);
  const included = pathIncluded(rules, node.path, key);
  const mixed =
    included &&
    node.kind === "folder" &&
    rules.some((r) =>
      node.path === ""
        ? !!r.path
        : key(r.path).startsWith(`${key(node.path)}/`),
    );
  const checkbox = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    if (checkbox.current) checkbox.current.indeterminate = mixed;
  }, [mixed]);
  return (
    <li className="folder-tree-node">
      <div className={`folder-tree-row ${included ? "" : "excluded"}`}>
        {node.kind === "folder" ? (
          <button
            className="tree-expander"
            aria-label={`${open ? "Collapse" : "Expand"} ${node.name}`}
            aria-expanded={open}
            onClick={() => setOpen(!open)}
          >
            {open ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
          </button>
        ) : (
          <span className="tree-expander" />
        )}
        <label>
          <input
            ref={checkbox}
            type="checkbox"
            aria-label={`Include ${node.path || "project folder"}`}
            aria-checked={mixed ? "mixed" : included}
            checked={included}
            disabled={disabled || ancestorExcluded}
            onChange={(e) => toggle(node, mixed || e.target.checked)}
          />
          {node.kind === "folder" ? (
            <Folder size={18} />
          ) : (
            <FileText size={17} />
          )}
          <span title={node.path}>{node.name}</span>
        </label>
        {!included && <span className="badge paused">Excluded</span>}
        {node.isNew && <span className="badge warning">New</span>}
        {node.status !== "available" && node.path && (
          <span className="badge missing">{node.status}</span>
        )}
        {node.kind === "file" && node.status === "missing" && (
          <button
            className="danger"
            aria-label={`Forget missing ${node.path}`}
            title="Stop tracking this missing path while keeping its saved material"
            disabled={disabled || forgetDisabled}
            onClick={() => forget(node.path)}
          >
            <Trash2 size={15} /> Forget…
          </button>
        )}
      </div>
      {node.kind === "folder" && open && (
        <ul>
          {node.children.length ? (
            node.children
              .slice(0, limit)
              .map((child) => (
                <TreeRow
                  key={key(child.path)}
                  literalPaths={literalPaths}
                  node={child}
                  rules={rules}
                  toggle={toggle}
                  disabled={disabled}
                  forget={forget}
                  forgetDisabled={forgetDisabled}
                  ancestorExcluded={ancestorExcluded || !included}
                />
              ))
          ) : (
            <li className="tree-empty">
              Empty folder · saved rules also cover future files
            </li>
          )}
          {node.children.length > limit && (
            <li>
              <button onClick={() => setLimit((n) => n + 100)}>
                Show 100 more in {node.name}
              </button>
            </li>
          )}
        </ul>
      )}
    </li>
  );
}
export function FolderTree({
  project,
  changed,
  unavailable = false,
  onSelection,
  refreshKey,
  localOnly = false,
}: {
  project: string;
  changed: () => Promise<void>;
  unavailable?: boolean;
  refreshKey?: string | null;
  onSelection?: (view: PathSelectionView | null) => void;
  localOnly?: boolean;
}) {
  const [view, setView] = useState<PathSelectionView | null>(null);
  const [draft, setDraft] = useState<PathRule[]>([]);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  const [forgetPlan, setForgetPlan] = useState<ForgetPlan | null>(null);
  const [operationMessage, setOperationMessage] = useState(
    "Saving and verifying folder selection…",
  );
  const mounted = useRef(false);
  const guard = useUnsavedChanges();
  const literalPaths = view?.literalPaths ?? false;
  const dirty =
    !!view &&
    ruleSignature(draft, literalPaths) !==
      ruleSignature(view.exclusions, literalPaths);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const dirtyRef = useRef(false);
  useLayoutEffect(() => {
    dirtyRef.current = dirty;
  }, [dirty]);
  useEffect(() => {
    let current = true;
    if (dirtyRef.current) return;
    void registry
      .paths(project)
      .then((v) => {
        if (current && !dirtyRef.current) {
          setView(v);
          setDraft(v.exclusions);
          setError("");
        }
      })
      .catch((e) => {
        if (current) setError(String(e));
      })
      .finally(() => {
        if (current) setLoading(false);
      });
    return () => {
      current = false;
    };
  }, [project, reload, refreshKey]);
  useEffect(() => {
    onSelection?.(view);
  }, [view, onSelection]);
  const discard = useCallback(() => {
    if (view) {
      setDraft(view.exclusions);
      setError("");
      setNotice("");
    }
  }, [view]);
  const save = useCallback(async () => {
    if (!view) return false;
    if (unavailable) {
      setError(
        "Reassign the missing project folder before saving. The draft is retained.",
      );
      return false;
    }
    const release = beginOperation(`cloud:${project}`);
    if (!release) {
      setError(
        "Another folder action is running. Wait for it to finish, then save again.",
      );
      return false;
    }
    setBusy(true);
    setOperationMessage("Saving and verifying folder selection…");
    setError("");
    setNotice("");
    try {
      const current = await registry.paths(project);
      const signature = ruleSignature(draft, literalPaths);
      if (ruleSignature(current.exclusions, literalPaths) !== signature) {
        if (current.revision !== view.revision)
          throw new Error(
            "Saved folder choices changed. Discard this draft and reload before editing again.",
          );
        let commandError: unknown;
        try {
          await registry.savePaths(project, view.revision, draft);
        } catch (e) {
          commandError = e;
        }
        const saved = await registry.paths(project);
        if (ruleSignature(saved.exclusions, literalPaths) !== signature)
          throw (
            commandError ??
            new Error(
              "The backend did not confirm your folder selection. Your draft is retained.",
            )
          );
        setView(saved);
        setDraft(saved.exclusions);
      } else {
        setView(current);
        setDraft(current.exclusions);
      }
      setNotice(
        localOnly
          ? "Folder selection saved. Excluded folders also cover future files."
          : "Folder selection saved. Selected files are monitored and published when enabled. Excluded folders also cover future files.",
      );
      try {
        await changed();
      } catch (e) {
        setError(`Selection saved, but workspace refresh failed. ${String(e)}`);
      }
      return true;
    } catch (e) {
      if (mounted.current) setError(String(e));
      return false;
    } finally {
      release();
      if (mounted.current) setBusy(false);
    }
  }, [view, draft, project, changed, unavailable, literalPaths, localOnly]);
  useLayoutEffect(
    () =>
      guard.register(`paths:${project}`, {
        dirty,
        saving: busy,
        save,
        discard,
      }),
    [guard, project, dirty, busy, save, discard],
  );
  const root = useMemo(() => (view ? nodes(view) : null), [view]);
  const toggle = (node: Node, include: boolean) => {
    setNotice("");
    setError("");
    setDraft((previous) => {
      const key = (path: string) => selectionPathKey(path, literalPaths);
      const path = key(node.path);
      const remaining = previous.filter(
        (r) =>
          !(
            key(r.path) === path ||
            (node.kind === "folder" &&
              (path === "" || key(r.path).startsWith(`${path}/`)))
          ),
      );
      return include ? remaining : [...remaining, { path, kind: node.kind }];
    });
  };
  async function previewForget(path: string) {
    setBusy(true);
    setOperationMessage("Checking the missing file…");
    setError("");
    setNotice("");
    try {
      setForgetPlan(await registry.previewForget(project, path));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  async function forgetMissing() {
    if (!forgetPlan || dirty) return;
    const release = beginOperation(`cloud:${project}`);
    if (!release) {
      setError("Another folder action is running. Wait for it to finish.");
      return;
    }
    setBusy(true);
    setOperationMessage("Stopping tracking for the missing file…");
    setError("");
    try {
      const warnings = await registry.forgetMissing(
        project,
        forgetPlan.path,
        forgetPlan.token,
      );
      setForgetPlan(null);
      setNotice(
        localOnly
          ? "Missing path excluded from tracking. Existing files and history are kept."
          : "Missing path excluded from tracking. Existing files, archives and cloud copies are kept.",
      );
      if (warnings.length) setError(warnings.join(" "));
      try {
        const saved = await registry.paths(project);
        setView(saved);
        setDraft(saved.exclusions);
        await changed();
      } catch (e) {
        setError(`Removal saved, but workspace refresh failed. ${String(e)}`);
      }
    } catch (e) {
      setError(String(e));
    } finally {
      release();
      setBusy(false);
    }
  }
  return (
    <section className="panel folder-selection" aria-label="Folder selection">
      <div className="section-heading">
        <div>
          <h2>
            <Folder size={18} /> Folder structure and selection
          </h2>
          <p>
            {localOnly
              ? "Checkboxes control monitoring."
              : "Checkboxes control monitoring and Drive publication."}{" "}
            Changes take effect only after Save changes.
          </p>
        </div>
        {dirty && <span className="badge warning">Unsaved changes</span>}
      </div>
      <p>
        Unchecking a folder excludes everything inside it, including future
        files.{" "}
        {localOnly
          ? "Local files stay in place."
          : "Local files and existing cloud copies stay in place."}
      </p>
      <p>
        New documents are excluded until selected and saved. Checked paths
        follow your{" "}
        {localOnly ? "monitoring" : "monitoring and Drive publication"}{" "}
        settings.
      </p>
      <p>
        Deleted a file intentionally? Use Forget beside its Missing badge to
        stop tracking that missing path.{" "}
        {localOnly
          ? "Its saved history is kept."
          : "Its saved material and cloud copy are kept."}{" "}
        Save or discard checkbox changes first.
      </p>
      {error && <p role="alert">{error}</p>}
      {unavailable && (
        <p role="alert">
          Reassign the missing project folder before saving. Your draft remains
          here; you can discard it to leave without applying changes.
        </p>
      )}
      {!view && !error && <p role="status">Reading folder structure…</p>}
      {view?.warnings.map((warning, i) => (
        <p
          className={
            warning.startsWith("Local snapshot cleanup")
              ? "error-text"
              : "warning"
          }
          key={i}
        >
          {warning}
        </p>
      ))}
      {root && (
        <ul className="folder-tree" aria-label="Project folder structure">
          <TreeRow
            literalPaths={literalPaths}
            node={root}
            rules={draft}
            toggle={toggle}
            disabled={busy || loading || unavailable || !guard.ready}
            forget={(path) => void previewForget(path)}
            forgetDisabled={dirty}
          />
        </ul>
      )}
      <OperationStatus
        busy={busy}
        message={operationMessage}
        success={notice}
      />
      <div className="toolbar-actions">
        <button
          className="primary"
          disabled={!dirty || busy || loading || unavailable || !guard.ready}
          onClick={() => void save()}
        >
          <Save size={16} /> Save changes
        </button>
        <button disabled={!dirty || busy} onClick={discard}>
          Discard changes
        </button>
        <button
          disabled={dirty || busy || loading}
          onClick={() => {
            setLoading(true);
            setReload((r) => r + 1);
          }}
        >
          Reload folder tree
        </button>
      </div>
      {forgetPlan && (
        <Modal
          title="Forget missing file?"
          close={() => {
            if (!busy) setForgetPlan(null);
          }}
        >
          <p>
            <strong>{forgetPlan.path}</strong>
          </p>
          <p>
            Stop tracking this missing path?{" "}
            {localOnly
              ? "Its saved history is kept."
              : "Its existing files, archives, saved chats and cloud copies are kept."}{" "}
            If it reappears, include it in the folder selection to resume with
            the same document identity.
          </p>
          {forgetPlan.blockers.map((message) => (
            <p role="alert" className="error-text" key={message}>
              {message}
            </p>
          ))}
          {error && (
            <p role="alert" className="error-text">
              {error}
            </p>
          )}
          <div className="actions">
            <button
              disabled={busy}
              data-autofocus
              onClick={() => setForgetPlan(null)}
            >
              Cancel
            </button>
            <button
              className="danger"
              disabled={busy || dirty || forgetPlan.blockers.length > 0}
              onClick={() => void forgetMissing()}
            >
              {busy ? "Removing…" : "Stop tracking missing file"}
            </button>
          </div>
        </Modal>
      )}
    </section>
  );
}
