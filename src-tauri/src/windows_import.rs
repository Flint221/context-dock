//! Restore a closed Windows profile while retaining its local and Drive identities.
use crate::{
    cloud, models,
    registry::{error, Registry, Result},
    scanner, storage, Store,
};
use rusqlite::{
    backup::{Backup, StepResult},
    functions::FunctionFlags,
    params, Connection,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tauri::Emitter;
use tempfile::TempDir;

type Roots = BTreeMap<String, Option<String>>;
pub(crate) type Spellings = BTreeMap<String, String>;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: String,
    name: String,
    windows_path: String,
    drive: bool,
    history: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    projects: Vec<Project>,
    archived_registrations: i64,
    drive_files: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectReview {
    id: String,
    name: String,
    mac_path: Option<String>,
    unchanged: usize,
    changed: Vec<String>,
    unverified: Vec<String>,
    missing: Vec<String>,
    extra: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    projects: Vec<ProjectReview>,
    snapshots: usize,
    drive_files: i64,
    token: String,
}

struct Source {
    db: Connection,
    scratch: TempDir,
    root: PathBuf,
    fingerprint: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    backup: String,
    roots: Roots,
}

#[derive(Serialize)]
struct SnapshotCopy {
    original: String,
    relative: String,
    sha256: String,
}

struct Prepared {
    source: Source,
    review: Review,
    snapshots: Vec<SnapshotCopy>,
}

fn failure(e: impl std::fmt::Display) -> String {
    format!("Windows backup could not be imported: {e}")
}

fn empty(registry: &Registry) -> Result<()> {
    let used: bool = registry
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projects) OR EXISTS(SELECT 1 FROM drive_accounts)",
            [],
            |row| row.get(0),
        )
        .map_err(error)?;
    if used {
        return Err("Import restores the Windows workspace and its Drive ownership. Choose an empty Mac workspace so existing registrations and Drive mappings are kept.".into());
    }
    Ok(())
}

fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn copy_into(input: &mut File, destination: &Path) -> Result<String> {
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(failure)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0; 65_536];
    loop {
        let count = input.read(&mut buffer).map_err(failure)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count]).map_err(failure)?;
        hasher.update(&buffer[..count]);
    }
    output.sync_all().map_err(failure)?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn profile_schema(db: &Connection) -> Result<Vec<(String, String, String)>> {
    let mut statement = db.prepare(
        "SELECT type,name,sql FROM sqlite_schema WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY type,name",
    ).map_err(error)?;
    let schema = statement
        .query_map([], |row| {
            // Bit-for-bit SQL differs when Windows checks out migrations with CRLF.
            let sql: String = row.get(2)?;
            Ok((row.get(0)?, row.get(1)?, sql.replace("\r\n", "\n")))
        })
        .map_err(error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(error)?;
    Ok(schema)
}

fn integrity(db: &Connection) -> Result<()> {
    let check: String = db
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(error)?;
    if check != "ok"
        || db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(error)?
    {
        return Err("The Windows backup contains damaged data or broken history references. Make a new backup from Windows.".into());
    }
    Ok(())
}

fn open_source(registry: &Registry, backup: &str) -> Result<Source> {
    empty(registry)?;
    let root = PathBuf::from(scanner::canonical(backup)?);
    if overlap(&root, &registry.store) {
        return Err(
            "Choose the copied Windows profile outside this Mac's ContextDock storage.".into(),
        );
    }
    let scratch = tempfile::tempdir_in(&registry.store).map_err(failure)?;
    let path = scratch.path().join("contextdock.db");
    let source = storage::checked(&root, "contextdock.db", false)?;
    let mut file = storage::locked_read(&source.path, false)?;
    let main = copy_into(&mut file, &path)?;
    // SQLite consumes the copied WAL in private scratch space. Its shared-memory
    // sidecar is recreated from the WAL, and is never copied from Windows.
    let wal_path = root.join("contextdock.db-wal");
    let wal = match fs::symlink_metadata(&wal_path) {
        Ok(_) => {
            let wal = storage::checked(&root, "contextdock.db-wal", false)?;
            let mut file = storage::locked_read(&wal.path, false)?;
            Some(copy_into(
                &mut file,
                &scratch.path().join("contextdock.db-wal"),
            )?)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(failure(e)),
    };
    let db = cloud::connect(&path)?;
    db.pragma_update(None, "trusted_schema", false)
        .map_err(error)?;
    let version = |db: &Connection| -> Result<i64> {
        db.query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(error)
    };
    if version(&db)? != version(&registry.db)?
        || profile_schema(&db)? != profile_schema(&registry.db)?
    {
        return Err("The Windows backup uses a different registry layout. Open it with the matching Windows build, quit ContextDock, and make a new backup.".into());
    }
    integrity(&db)?;
    Ok(Source {
        db,
        scratch,
        root,
        fingerprint: cloud::scope(&json!([main, wal]).to_string()),
    })
}

pub(crate) fn windows_root(path: &str) -> bool {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = path.as_bytes();
    path.starts_with(r"\\")
        || path.starts_with(r"UNC\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

fn info(source: &Source) -> Result<BackupInfo> {
    let mut statement = source.db.prepare(
        "SELECT p.id,p.name,p.path,EXISTS(SELECT 1 FROM drive_projects m WHERE m.project_id=p.id),
         (SELECT count(*) FROM document_versions v JOIN documents d ON d.id=v.document_id WHERE d.project_id=p.id)
         FROM projects p WHERE p.removed_at IS NULL ORDER BY p.name,p.id",
    ).map_err(error)?;
    let projects = statement
        .query_map([], |row| {
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                windows_path: row.get(2)?,
                drive: row.get(3)?,
                history: row.get(4)?,
            })
        })
        .map_err(error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(error)?;
    if projects.is_empty() || projects.iter().any(|p| !windows_root(&p.windows_path)) {
        return Err("Choose a Windows profile with registered projects.".into());
    }
    let archived_registrations = source
        .db
        .query_row(
            "SELECT count(*) FROM projects WHERE removed_at IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .map_err(error)?;
    let drive_files = source
        .db
        .query_row("SELECT count(*) FROM drive_documents", [], |row| row.get(0))
        .map_err(error)?;
    Ok(BackupInfo {
        projects,
        archived_registrations,
        drive_files,
    })
}

fn relative(value: &str) -> Result<String> {
    let normalized = value.replace('\\', "/");
    if !normalized.is_empty()
        && normalized
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | "..") || part.contains([':', '\0']))
    {
        return Err("The Windows registry contains an unsafe relative path.".into());
    }
    Ok(normalized)
}

pub(crate) fn map_path(mappings: Option<&Spellings>, value: &str) -> Result<String> {
    let path = relative(value)?;
    if let Some(mappings) = mappings {
        // Reuse known ancestor spelling even when a child has gone missing.
        for end in std::iter::once(path.len()).chain(path.rmatch_indices('/').map(|(i, _)| i)) {
            if let Some(actual) = mappings.get(&path[..end].to_lowercase()) {
                return Ok(format!("{}{}", actual, &path[end..]));
            }
        }
    }
    Ok(path)
}

pub(crate) fn mappings_for(
    db: &Connection,
    project: &str,
    root: &Path,
    files: &[scanner::Observed],
) -> Result<Spellings> {
    let (folders, errors) = scanner::folders(root)?;
    if !errors.is_empty() {
        return Err(format!(
            "The Mac folder could not be fully checked. {}",
            errors[0]
        ));
    }
    let mut spellings = Spellings::new();
    for observed in folders
        .iter()
        .map(String::as_str)
        .chain(files.iter().map(|f| f.relative.as_str()))
    {
        // A literal backslash on macOS cannot name a Windows relative path.
        if observed.contains('\\') {
            continue;
        }
        if spellings
            .insert(observed.to_lowercase(), observed.to_owned())
            .is_some_and(|existing| existing != observed)
        {
            return Err(format!("This Mac folder has names Windows treats as identical: {observed}. Choose a folder with unambiguous paths."));
        }
    }
    for row in cloud::rows(
        db,
        "SELECT relative_path FROM source_files WHERE project_id=?1 ORDER BY relative_path",
        &[&project],
    )? {
        let path = relative(cloud::s(&row, "relative_path"))?;
        for ancestor in Path::new(&path).ancestors() {
            let value = ancestor
                .to_str()
                .ok_or("A saved path is not valid Unicode.")?;
            spellings
                .entry(value.to_lowercase())
                .or_insert_with(|| value.to_owned());
        }
    }
    Ok(spellings)
}

fn review_project(
    source: &Source,
    project: &Project,
    root: Option<&Path>,
) -> Result<(ProjectReview, Spellings, serde_json::Value)> {
    let mut review = ProjectReview {
        id: project.id.clone(),
        name: project.name.clone(),
        mac_path: root.map(|root| root.to_string_lossy().into()),
        unchanged: 0,
        changed: vec![],
        unverified: vec![],
        missing: vec![],
        extra: 0,
    };
    let Some(root) = root else {
        return Ok((review, Spellings::new(), json!(null)));
    };
    let root_text = root
        .to_str()
        .ok_or("A project folder is not valid Unicode.")?;
    let (_guard, identity) = crate::folder_recovery::root_guard(root_text)?;
    let mut scan = scanner::scan(root)?;
    if !scan.errors.is_empty() {
        return Err(format!(
            "The Mac folder could not be fully checked. {}",
            scan.errors[0]
        ));
    }
    scan.files
        .sort_by(|left, right| left.relative.cmp(&right.relative));
    let spellings = mappings_for(&source.db, &project.id, root, &scan.files)?;
    let inventory = scan
        .files
        .iter()
        .map(|item| (item.relative.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let mut evidence = Vec::new();
    let mut matched = BTreeSet::new();
    for row in cloud::rows(&source.db,
        "SELECT relative_path,last_hash,disposition FROM source_files WHERE project_id=?1 AND disposition!='archived' ORDER BY relative_path",
        &[&project.id],
    )? {
        let path = map_path(Some(&spellings), cloud::s(&row, "relative_path"))?;
        if inventory.contains_key(path.as_str()) {
            let checked = storage::checked(root, &path, false)?;
            let hash = storage::hash(&mut storage::locked_read(&checked.path, false)?)?;
            let expected = cloud::s(&row, "last_hash");
            if expected.is_empty() {
                review.unverified.push(path.clone());
            } else if expected == hash {
                review.unchanged += 1;
            } else {
                review.changed.push(path.clone());
            }
            evidence.push(json!([path, hash]));
            matched.insert(path);
        } else if cloud::s(&row, "disposition") != "superseded" {
            review.missing.push(path);
        }
    }
    review.extra = inventory.len().saturating_sub(matched.len());
    let files = scan
        .files
        .iter()
        .map(|f| json!([f.relative, f.size, f.modified]))
        .collect::<Vec<_>>();
    Ok((review, spellings, json!([identity, files, evidence])))
}

fn snapshots(source: &Source) -> Result<Vec<SnapshotCopy>> {
    let mut files = Vec::new();
    for row in cloud::rows(
        &source.db,
        "SELECT snapshot_relative,sha256 FROM document_versions ORDER BY snapshot_relative",
        &[],
    )? {
        let original = cloud::s(&row, "snapshot_relative");
        let relative = relative(original)?;
        if relative.starts_with("metadata/") {
            continue;
        }
        if !relative.starts_with("snapshots/") {
            return Err(
                "A saved snapshot path is outside the Windows profile's snapshots folder.".into(),
            );
        }
        let checked = storage::checked(&source.root, &relative, false)?;
        let sha256 = cloud::s(&row, "sha256");
        storage::verify(&checked.path, sha256).map_err(|_| {
            format!("Saved history is missing or damaged at {relative}. Include the Windows snapshots folder in the backup.")
        })?;
        files.push(SnapshotCopy {
            original: original.into(),
            relative,
            sha256: sha256.into(),
        });
    }
    Ok(files)
}

fn prepare(registry: &Registry, request: &Request) -> Result<Prepared> {
    let source = open_source(registry, &request.backup)?;
    let info = info(&source)?;
    if request.roots.len() != info.projects.len()
        || info
            .projects
            .iter()
            .any(|p| !request.roots.contains_key(&p.id))
    {
        return Err(
            "Choose a Mac folder for each project, or explicitly leave it unavailable.".into(),
        );
    }
    let mut chosen: BTreeMap<String, Option<PathBuf>> = BTreeMap::new();
    for (id, input) in &request.roots {
        let Some(path) = input else {
            chosen.insert(id.clone(), None);
            continue;
        };
        if scanner::is_link(Path::new(path)) {
            return Err("Choose the actual project folder on this Mac.".into());
        }
        let root = PathBuf::from(scanner::canonical(path)?);
        if overlap(&root, &source.root)
            || overlap(&root, &registry.store)
            || chosen.values().flatten().any(|other| overlap(other, &root))
        {
            return Err("The Mac project folders must be distinct and outside the backup and application storage.".into());
        }
        chosen.insert(id.clone(), Some(root));
    }
    let mut reviews = Vec::new();
    let mut mappings = BTreeMap::new();
    let mut evidence = Vec::new();
    for project in info.projects {
        let (review, spelling, proof) =
            review_project(&source, &project, chosen[&project.id].as_deref())?;
        mappings.insert(project.id, spelling);
        evidence.push(proof);
        reviews.push(review);
    }
    let snapshots = snapshots(&source)?;
    let token = cloud::scope(
        &json!([source.fingerprint, reviews, evidence, mappings, snapshots]).to_string(),
    );
    let review = Review {
        projects: reviews,
        snapshots: snapshots.len(),
        drive_files: info.drive_files,
        token,
    };
    remap(&source.db, &review, mappings)?;
    Ok(Prepared {
        source,
        review,
        snapshots,
    })
}

pub(crate) fn remap_paths(
    db: &Connection,
    project: Option<&str>,
    mappings: BTreeMap<String, Spellings>,
) -> Result<()> {
    db.create_scalar_function(
        "import_relative",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        move |row| {
            let project = row.get::<String>(0)?;
            let path = row.get::<Option<String>>(1)?;
            path.map(|path| map_path(mappings.get(&project), &path))
                .transpose()
                .map_err(|e| rusqlite::Error::UserFunctionError(Box::new(io::Error::other(e))))
        },
    )
    .map_err(error)?;
    for sql in [
        "UPDATE source_files SET relative_path=import_relative(project_id,relative_path),
            path_key=import_relative(project_id,relative_path) WHERE ?1 IS NULL OR project_id=?1",
        "UPDATE document_versions SET
            source_relative=import_relative((SELECT project_id FROM documents WHERE id=document_versions.document_id),source_relative),
            archive_relative=import_relative((SELECT project_id FROM documents WHERE id=document_versions.document_id),archive_relative)
            WHERE ?1 IS NULL OR document_id IN (SELECT id FROM documents WHERE project_id=?1)",
        "UPDATE document_aliases SET parent_key=import_relative(project_id,parent_key) WHERE ?1 IS NULL OR project_id=?1",
        "UPDATE path_exclusions SET path=import_relative(project_id,path) WHERE ?1 IS NULL OR project_id=?1",
        "UPDATE new_paths SET path=import_relative(project_id,path) WHERE ?1 IS NULL OR project_id=?1",
        "UPDATE review_decisions SET path=import_relative(project_id,path) WHERE ?1 IS NULL OR project_id=?1",
        "UPDATE drive_documents SET pending_relative=import_relative(project_id,pending_relative) WHERE ?1 IS NULL OR project_id=?1",
    ] {
        db.execute(sql, [project]).map_err(error)?;
    }
    db.remove_function("import_relative", 2).map_err(error)
}

fn remap(db: &Connection, review: &Review, mappings: BTreeMap<String, Spellings>) -> Result<()> {
    let tx = db.unchecked_transaction().map_err(error)?;
    tx.execute_batch(r"
        UPDATE projects SET archive_enabled=0,folder_state='needs_reassignment',
            folder_identity=NULL,status='unavailable',watch_status='needs_folder',scan_error=NULL,tracking_error=NULL,
            folder_revision=folder_revision+1;
        UPDATE source_files SET hashed_stamp=NULL,hashed_size=NULL,
            status=CASE WHEN status='archived' THEN status ELSE 'unavailable' END;
        UPDATE document_versions SET snapshot_relative=replace(snapshot_relative,char(92),'/');
        UPDATE archive_intents SET enabled=0,pending=0;
        UPDATE operations SET state='legacy_paused'
            WHERE kind IN ('archive','restore','capture') AND state NOT IN ('done','cancelled','restored');
        UPDATE cloud_projects SET enabled=0,paused=1,sync_requested=0,reconcile_requested=0;
        DELETE FROM desktop_notices;
        DELETE FROM drive_schedule;
        DELETE FROM drive_cleanup;
        UPDATE drive_accounts SET create_root=0;
        UPDATE drive_folder_choices SET may_create=0;
        UPDATE drive_projects SET enabled=0,automatic=0,recycle=0,requested=0,attempts=0,next_at=0,error=NULL;
        UPDATE drive_documents SET pending_stage=NULL,
            state='queued',attempts=0,next_at=0,error=NULL;
        DELETE FROM preferences WHERE key LIKE 'drive.handoff.%';
        INSERT INTO preferences(key,value) SELECT 'drive.handoff.' || d.project_id,'reauthorize'
            FROM drive_projects d JOIN projects p ON p.id=d.project_id WHERE p.removed_at IS NULL;
        INSERT INTO preferences(key,value) VALUES('workflow.latest_only','true')
            ON CONFLICT(key) DO UPDATE SET value=excluded.value;
        INSERT INTO preferences(key,value) VALUES('desktop.uploads_paused','true')
            ON CONFLICT(key) DO UPDATE SET value=excluded.value;
    ").map_err(error)?;
    remap_paths(&tx, None, mappings)?;
    for project in &review.projects {
        let Some(path) = project.mac_path.as_deref() else {
            continue;
        };
        let (_guard, identity) = crate::folder_recovery::root_guard(path)?;
        tx.execute(
            "UPDATE projects SET path=?2,path_key=?3,folder_identity=?4,folder_state='ready',status='available',
             watch_status=CASE WHEN tracking_enabled=1 THEN 'starting' ELSE 'off' END WHERE id=?1",
            params![project.id, path, models::key(path), identity],
        ).map_err(error)?;
    }
    tx.commit().map_err(error)?;
    integrity(db)
}

fn apply(registry: &mut Registry, request: &Request, token: &str) -> Result<()> {
    let prepared = prepare(registry, request)?;
    if prepared.review.token != token {
        return Err("The backup or a mapped project changed after review. Review it again before importing.".into());
    }
    // Stage every snapshot before exposing a new database. A retry can reuse
    // verified bytes already linked into local storage after an interruption.
    for snapshot in &prepared.snapshots {
        let source =
            storage::checked(&prepared.source.root, &relative(&snapshot.original)?, false)?;
        let staged = storage::checked(prepared.source.scratch.path(), &snapshot.relative, true)?;
        let hash = copy_into(
            &mut storage::locked_read(&source.path, false)?,
            &staged.path,
        )?;
        if hash != snapshot.sha256 {
            return Err(
                "A saved snapshot changed after review. Import a new Windows backup.".into(),
            );
        }
        let mut permissions = fs::metadata(&staged.path).map_err(failure)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&staged.path, permissions).map_err(failure)?;
        let destination = storage::checked(&registry.store, &snapshot.relative, true)?;
        match fs::hard_link(&staged.path, &destination.path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                storage::verify(&destination.path, &hash)?
            }
            Err(e) => return Err(failure(e)),
        }
    }
    let keep_running = crate::review::preference(&registry.db, "desktop.keep_running", true);
    crate::review::set_preference(&prepared.source.db, "desktop.keep_running", keep_running)?;
    let theme = registry.snapshot()?.theme;
    prepared.source.db.execute(
        "INSERT INTO preferences(key,value) VALUES('theme',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [theme],
    ).map_err(error)?;
    let mut imported = Registry {
        db: prepared.source.db,
        store: registry.store.clone(),
    };
    for project in &prepared.review.projects {
        if project.mac_path.is_some() {
            imported.refresh(&project.id)?;
        }
    }
    let backup = Backup::new(&imported.db, &mut registry.db).map_err(error)?;
    if !matches!(backup.step(-1).map_err(error)?, StepResult::Done) {
        return Err("The local registry was busy. Retry the reviewed import.".into());
    }
    Ok(())
}

#[tauri::command]
pub async fn windows_import_inspect(
    state: tauri::State<'_, Store>,
    backup: String,
) -> Result<BackupInfo> {
    crate::work(state.inner().clone(), move |registry| {
        info(&open_source(registry, &backup)?)
    })
    .await
}

#[tauri::command]
pub async fn windows_import_review(
    state: tauri::State<'_, Store>,
    request: Request,
) -> Result<Review> {
    crate::work(state.inner().clone(), move |registry| {
        Ok(prepare(registry, &request)?.review)
    })
    .await
}

#[tauri::command]
pub async fn windows_import_apply(
    state: tauri::State<'_, Store>,
    publisher: tauri::State<'_, crate::drive_publication_commands::Publisher>,
    auth: tauri::State<'_, crate::drive_commands::DriveRuntime>,
    app: tauri::AppHandle,
    request: Request,
    token: String,
) -> Result<()> {
    let gate = publisher.gate.clone();
    let auth_gate = auth.gate.clone();
    crate::work(state.inner().clone(), move |registry| {
        let _publisher = gate
            .try_lock()
            .map_err(|_| "Wait for the current publication to finish.")?;
        let _auth = auth_gate
            .try_lock()
            .map_err(|_| "Finish the Google sign-in or close it before importing.")?;
        apply(registry, &request, &token)
    })
    .await?;
    let _ = app.emit("registry-changed", "");
    let _ = app.emit("desktop-changed", ());
    let _ = app.emit("drive-changed", "");
    publisher.wake();
    Ok(())
}

#[cfg(test)]
#[path = "windows_import_tests.rs"]
mod tests;
