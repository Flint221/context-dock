use super::*;

struct Fixture {
    _work: TempDir,
    source: PathBuf,
    mac_root: PathBuf,
    mac: Registry,
    project: String,
    document: String,
    version: String,
    install: String,
    snapshot: String,
}
impl Fixture {
    fn new() -> Self {
        let work = tempfile::tempdir().unwrap();
        let windows = work.path().join("Windows");
        let old_root = work.path().join("Original");
        let mac_store = work.path().join("Mac");
        let mac_root = work.path().join("Projects");
        for root in [&windows, &old_root, &mac_store, &mac_root] {
            fs::create_dir(root).unwrap();
        }
        fs::create_dir(old_root.join("Reports")).unwrap();
        fs::create_dir(mac_root.join("reports")).unwrap();
        fs::write(old_root.join("Reports/Notes_v1.md"), "saved history").unwrap();
        fs::write(mac_root.join("reports/notes_v1.md"), "saved history").unwrap();
        let mut source = Registry::open_legacy_fixture(&windows.join("contextdock.db")).unwrap();
        let project = source
            .add("Cotton project", old_root.to_str().unwrap())
            .unwrap();
        source
            .configure_tracking(&project, true, false, vec![])
            .unwrap();
        crate::drive_publish::configure(&source.db, &project, "account-A", true, true).unwrap();
        let (document, version, snapshot, hash): (String, String, String, String) = source
            .db
            .query_row(
                "SELECT document_id,id,snapshot_relative,sha256 FROM document_versions",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        let install = cloud::install(&source.db).unwrap();
        source.db.execute_batch(r"
            UPDATE drive_accounts SET root_id='drive-root',root_ready=1;
            UPDATE drive_projects SET folder_id='drive-project',folder_ready=1,requested=1,recycle=1;
            UPDATE projects SET path='D:\Projects\Cotton',path_key='d:\projects\cotton';
            UPDATE source_files SET relative_path=replace(relative_path,'/',char(92)),
                path_key=lower(replace(path_key,'/',char(92)));
            UPDATE document_versions SET source_relative=replace(source_relative,'/',char(92)),
                snapshot_relative=replace(snapshot_relative,'/',char(92));
            UPDATE document_aliases SET parent_key=lower(parent_key);
        ").unwrap();
        source.db.execute(
            "INSERT INTO path_exclusions(project_id,path,kind) VALUES(?1,'reports/missing.md','file')",
            [&project],
        ).unwrap();
        source.db.execute(
            "INSERT INTO drive_documents(document_id,project_id,file_id,verified_hash,verified_name,
             pending_hash,pending_name,pending_stage,pending_relative)
             VALUES(?1,?2,'drive-file',?3,'Notes_v1.md',?3,'Notes_v1.md','staging/windows.tmp',?4)",
            params![document,project,hash,r"Reports\Notes_v1.md"],
        ).unwrap();
        drop(source);
        let mac = Registry::open(&mac_store.join("contextdock.db")).unwrap();
        Self {
            _work: work,
            source: windows,
            mac_root,
            mac,
            project,
            document,
            version,
            install,
            snapshot,
        }
    }
    fn request(&self) -> Request {
        Request {
            backup: self.source.to_string_lossy().into(),
            roots: [(
                self.project.clone(),
                Some(self.mac_root.to_string_lossy().into()),
            )]
            .into(),
        }
    }
}

#[test]
fn import_keeps_history_paths_and_drive_ids_but_stops_publication() {
    let mut f = Fixture::new();
    let request = f.request();
    let backup_db = f.source.join("contextdock.db");
    // Reproduce migrations compiled from a Windows CRLF checkout. Only the
    // disposable fixture's stored DDL text is changed.
    let fixture = Connection::open(&backup_db).unwrap();
    fixture.execute_batch(
        "PRAGMA writable_schema=ON;
         UPDATE sqlite_schema SET sql=replace(sql,char(10),char(13)||char(10)) WHERE sql IS NOT NULL;
         PRAGMA writable_schema=OFF;",
    ).unwrap();
    let windows_schema: String = fixture
        .query_row(
            "SELECT sql FROM sqlite_schema WHERE name='ai_baselines'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(windows_schema.contains("\r\n"));
    drop(fixture);
    let original = fs::read(&backup_db).unwrap();
    let before = prepare(&f.mac, &request).unwrap().review;
    assert_eq!(before.projects[0].unchanged, 1);
    assert_eq!(before.snapshots, 1);
    assert_eq!(before.drive_files, 1);
    assert!(f.mac.snapshot().unwrap().projects.is_empty());
    apply(&mut f.mac, &request, &before.token).unwrap();
    assert_eq!(fs::read(&backup_db).unwrap(), original);
    assert_eq!(cloud::install(&f.mac.db).unwrap(), f.install);
    let snapshot = f.mac.snapshot().unwrap();
    assert_eq!(snapshot.projects[0].id, f.project);
    assert_eq!(
        snapshot.projects[0].path,
        fs::canonicalize(&f.mac_root).unwrap().to_str().unwrap()
    );
    assert_eq!(snapshot.documents[0].document_id, f.document);
    assert_eq!(snapshot.documents[0].relative_path, "reports/notes_v1.md");
    assert_eq!(f.mac.versions(&f.document).unwrap()[0].id, f.version);
    let backed_up = f.mac.store.join(&f.snapshot);
    assert_eq!(fs::read(&backed_up).unwrap(), b"saved history");
    assert!(fs::metadata(&backed_up).unwrap().permissions().readonly());
    assert!(!crate::path_selection::allowed(&f.mac.db, &f.project, "reports/missing.md").unwrap());
    let saved = crate::drive_publish::publications(&f.mac.db, &f.project)
        .unwrap()
        .remove(0);
    assert_eq!(saved.file_id, "drive-file");
    assert_eq!(
        saved.pending_relative.as_deref(),
        Some("reports/notes_v1.md")
    );
    assert!(saved.pending_stage.is_none());
    assert!(saved.pending_hash.is_some());
    let (folder, enabled, automatic, recycle, requested): (String, bool, bool, bool, bool) = f
        .mac
        .db
        .query_row(
            "SELECT folder_id,enabled,automatic,recycle,requested FROM drive_projects",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(folder, "drive-project");
    assert_eq!(
        (enabled, automatic, recycle, requested),
        (false, false, false, false)
    );
    assert_eq!(
        crate::drive_publish::handoff(&f.mac.db, &f.project)
            .unwrap()
            .as_deref(),
        Some("reauthorize")
    );
    assert!(crate::desktop::uploads_paused(&f.mac.db));
    assert!(
        crate::drive_publish::configure(&f.mac.db, &f.project, "account-A", true, true).is_err()
    );
    assert!(prepare(&f.mac, &request).is_err());
}

#[test]
fn import_rejects_schema_changes_at_the_same_registry_version() {
    let f = Fixture::new();
    let fixture = Connection::open(f.source.join("contextdock.db")).unwrap();
    fixture
        .execute("ALTER TABLE projects ADD COLUMN unexpected INTEGER", [])
        .unwrap();
    drop(fixture);
    let result = open_source(&f.mac, f.source.to_str().unwrap());
    assert!(matches!(result, Err(error) if error.contains("different registry layout")));
    assert!(f.mac.snapshot().unwrap().projects.is_empty());
}

#[test]
fn import_rechecks_changed_files_and_rejects_missing_snapshot_bytes() {
    let mut f = Fixture::new();
    let request = f.request();
    let review = prepare(&f.mac, &request).unwrap().review;
    fs::write(f.mac_root.join("reports/notes_v1.md"), "changed").unwrap();
    assert!(apply(&mut f.mac, &request, &review.token)
        .unwrap_err()
        .contains("changed after review"));
    let updated = prepare(&f.mac, &request).unwrap().review;
    assert_eq!(updated.projects[0].changed, ["reports/notes_v1.md"]);
    fs::remove_file(f.source.join(&f.snapshot)).unwrap();
    assert!(apply(&mut f.mac, &request, &updated.token)
        .unwrap_err()
        .contains("missing or damaged"));
    assert!(f.mac.snapshot().unwrap().projects.is_empty());
    assert!(!f.mac.store.join("snapshots").exists());
}

#[test]
fn import_preserves_unavailable_projects_and_reads_copied_wal() {
    let mut f = Fixture::new();
    let writer = Connection::open(f.source.join("contextdock.db")).unwrap();
    writer.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    writer
        .execute("UPDATE projects SET name='Recovered from WAL'", [])
        .unwrap();
    let wal = f.source.join("contextdock.db-wal");
    let original = fs::read(&wal).unwrap();
    assert!(!original.is_empty());
    let request = Request {
        roots: [(f.project.clone(), None)].into(),
        ..f.request()
    };
    let review = prepare(&f.mac, &request).unwrap().review;
    assert_eq!(review.projects[0].name, "Recovered from WAL");
    assert!(review.projects[0].mac_path.is_none());
    apply(&mut f.mac, &request, &review.token).unwrap();
    assert_eq!(fs::read(&wal).unwrap(), original);
    let imported = f.mac.snapshot().unwrap();
    assert_eq!(imported.projects[0].folder_state, "needs_reassignment");
    assert_eq!(imported.projects[0].id, f.project);
    assert_eq!(imported.documents[0].relative_path, "Reports/Notes_v1.md");
    let folder_plan = f
        .mac
        .folder_plan(&f.project, f.mac_root.to_str().unwrap())
        .unwrap();
    assert_eq!(folder_plan.unchanged, 1);
    f.mac
        .reassign_folder(&f.project, f.mac_root.to_str().unwrap(), &folder_plan.token)
        .unwrap();
    let restored = f.mac.snapshot().unwrap();
    assert_eq!(restored.documents.len(), 1);
    assert_eq!(restored.documents[0].relative_path, "reports/notes_v1.md");
    assert_eq!(restored.documents[0].document_id, f.document);
}
