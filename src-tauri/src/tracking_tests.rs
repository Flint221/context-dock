use crate::{
    models,
    operations::{ArchivePlan, CapturePlan},
    registry::Registry,
    storage,
};
use rusqlite::params;
use std::{collections::HashSet, fs, path::PathBuf};
use tempfile::{tempdir, TempDir};
#[test]
fn tracking_toggle_verifies_saved_flags_before_reporting_success() {
    let mut f = Fixture::new(&[("Master.md", "# Preserve history")]);
    f.enable(false);
    f.r.db.execute_batch("CREATE TRIGGER ignore_tracking_toggle BEFORE UPDATE OF tracking_enabled,archive_enabled ON projects BEGIN SELECT RAISE(IGNORE); END;").unwrap();
    let error =
        f.r.configure_tracking(&f.project, false, false, vec![])
            .unwrap_err();
    assert!(error.contains("verification failed"));
    assert!(f.r.tracking_view(&f.project).unwrap().enabled);
    assert_eq!(f.count(&f.document("Master.md")), 1);
}
struct Fixture {
    root: PathBuf,
    r: Registry,
    project: String,
    // SQLite handles must close before Windows removes the temporary directory.
    _temp: TempDir,
}
#[test]
fn numbered_batches_join_existing_family_in_numeric_order_and_sync_latest_head() {
    let mut f = Fixture::new(&[("Audit_Report_v1.md", "one")]);
    f.enable(false);
    let family = f.document("Audit_Report_v1.md");
    for (name, text) in [
        ("Audit_Report_v10.md", "ten"),
        ("Audit_Report_v2.md", "two"),
        ("Audit_Report_v3.md", "three"),
    ] {
        fs::write(f.root.join(name), text).unwrap();
    }
    f.scan();
    let state = f.r.tracking_view(&f.project).unwrap();
    assert!(state.reviews.is_empty());
    assert!(state.error.is_none(), "{:?}", state.error);
    assert_eq!(f.count(&family), 4);
    assert_eq!(
        state
            .families
            .iter()
            .find(|d| d.id == family)
            .unwrap()
            .active_filename
            .as_deref(),
        Some("Audit_Report_v10.md")
    );
    assert!(f
        .r
        .path_selection(&f.project)
        .unwrap()
        .entries
        .iter()
        .all(|e| !e.new));
    f.scan();
    assert_eq!(f.count(&family), 4);
}
#[test]
fn unrelated_numbered_batch_waits_for_selection_then_forms_one_family() {
    let mut f = Fixture::new(&[("Existing.md", "existing")]);
    f.enable(false);
    fs::write(f.root.join("Audit_Report_v1.md"), "one").unwrap();
    fs::write(f.root.join("Audit_Report_v2.md"), "two").unwrap();
    f.scan();
    assert_eq!(f.count(&f.document("Audit_Report_v1.md")), 0);
    let revision = crate::path_selection::revision(&f.r.db, &f.project).unwrap();
    f.r.save_path_selection(&f.project, revision, vec![])
        .unwrap();
    f.scan();
    let family = f.document("Audit_Report_v1.md");
    assert_eq!(family, f.document("Audit_Report_v2.md"));
    assert_eq!(f.count(&family), 2);
    assert!(f.r.tracking_view(&f.project).unwrap().reviews.is_empty());
}
#[test]
fn equivalent_numbered_batch_stays_excluded_until_reviewed() {
    let mut f = Fixture::new(&[("Audit_Report_v1.md", "one")]);
    f.enable(false);
    fs::write(f.root.join("Audit_Report_v2.md"), "two").unwrap();
    fs::write(f.root.join("Audit_Report_v2.0.md"), "conflict").unwrap();
    f.scan();
    assert_eq!(f.count(&f.document("Audit_Report_v1.md")), 1);
    assert!(!crate::path_selection::allowed(&f.r.db, &f.project, "Audit_Report_v2.md").unwrap());
    let revision = crate::path_selection::revision(&f.r.db, &f.project).unwrap();
    f.r.save_path_selection(&f.project, revision, vec![])
        .unwrap();
    f.scan();
    assert_eq!(f.r.tracking_view(&f.project).unwrap().reviews.len(), 2);
}
#[test]
fn identical_bytes_in_explicit_new_export_still_form_a_distinct_filename_version() {
    let mut f = Fixture::new(&[("Audit_Report_v1.md", "same")]);
    f.enable(false);
    let family = f.document("Audit_Report_v1.md");
    fs::write(f.root.join("Audit_Report_v2.md"), "same").unwrap();
    f.scan();
    assert_eq!(f.document("Audit_Report_v2.md"), family);
    assert_eq!(f.count(&family), 2);
    assert!(f.r.tracking_view(&f.project).unwrap().reviews.is_empty());
}
#[test]
fn moved_numbered_folder_preserves_source_uuids_and_history_without_missing_ghosts() {
    let mut f = Fixture::new(&[
        ("Before/Audit_Report_v1.md", "same"),
        ("Before/Audit_Report_v2.md", "same"),
    ]);
    f.enable(false);
    let before = f.r.snapshot().unwrap().documents;
    let family = f.document("Audit_Report_v2.md");
    fs::rename(f.root.join("Before"), f.root.join("After")).unwrap();
    f.scan();
    let after = f.r.snapshot().unwrap().documents;
    assert_eq!(after.len(), before.len());
    for old in before {
        let moved = after.iter().find(|s| s.id == old.id).unwrap();
        assert_eq!(moved.document_id, old.document_id);
        assert_eq!(moved.status, "available");
        assert!(moved.relative_path.replace('\\', "/").starts_with("After/"));
    }
    assert_eq!(f.count(&family), 2);
    assert_eq!(
        f.r.tracking_view(&f.project)
            .unwrap()
            .families
            .iter()
            .find(|d| d.id == family)
            .unwrap()
            .active_filename
            .as_deref(),
        Some("Audit_Report_v2.md")
    );
    assert!(f.r.tracking_view(&f.project).unwrap().reviews.is_empty());
}
#[test]
fn moved_file_cannot_inherit_selection_into_an_excluded_folder() {
    let mut f = Fixture::new(&[("Audit_Report_v1.md", "same")]);
    f.enable(false);
    let revision = crate::path_selection::revision(&f.r.db, &f.project).unwrap();
    f.r.save_path_selection(
        &f.project,
        revision,
        vec![crate::path_selection::Rule {
            path: "private".into(),
            kind: "folder".into(),
        }],
    )
    .unwrap();
    fs::create_dir(f.root.join("private")).unwrap();
    fs::rename(
        f.root.join("Audit_Report_v1.md"),
        f.root.join("private/Audit_Report_v1.md"),
    )
    .unwrap();
    f.scan();
    assert_eq!(
        f.r.snapshot()
            .unwrap()
            .documents
            .iter()
            .filter(|s| s.status == "missing")
            .count(),
        1
    );
    assert!(
        !crate::path_selection::allowed(&f.r.db, &f.project, "private/Audit_Report_v1.md").unwrap()
    );
}
#[test]
fn directory_dirty_event_rechecks_same_metadata_children() {
    let mut f = Fixture::new(&[("docs/Audit_Report_v1.md", "before")]);
    f.enable(false);
    let path = f.root.join("docs/Audit_Report_v1.md");
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "after!").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    f.r.reconcile(
        &f.project,
        "watcher",
        &HashSet::from(["docs".into()]),
        false,
    )
    .unwrap();
    let versions = f.r.versions(&f.document("Audit_Report_v1.md")).unwrap();
    assert_eq!(
        fs::read_to_string(&versions[0].snapshot_path).unwrap(),
        "after!"
    );
}
#[test]
fn numeric_order_agrees_with_labels_for_parentheses_and_trailing_dates() {
    for name in [
        "Audit_Report_(v2).md",
        "Audit_Report_v2_2026-11-08.md",
        "Audit_Report_v02.0.md",
    ] {
        assert_eq!(
            crate::matching::version_order(name),
            Some(vec![2]),
            "{name}"
        );
    }
}
impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        let temp = tempdir().unwrap();
        let root = temp.path().join("Project Ω");
        let store = temp.path().join("app");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(&store).unwrap();
        for (name, bytes) in files {
            let p = root.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, bytes).unwrap();
        }
        let mut r = Registry::open_legacy_fixture(&store.join("registry.db")).unwrap();
        let project = r.add("Test", root.to_str().unwrap()).unwrap();
        Self {
            _temp: temp,
            root,
            r,
            project,
        }
    }
    fn enable(&mut self, archive: bool) {
        let ids = self.r.source_ids(&self.project).unwrap();
        self.r
            .configure_tracking(&self.project, true, archive, ids)
            .unwrap();
        let state = self.r.tracking_view(&self.project).unwrap();
        assert!(state.error.is_none(), "{:?}", state.error);
    }
    fn scan(&mut self) {
        self.r
            .reconcile(&self.project, "manual_refresh", &HashSet::new(), true)
            .unwrap();
    }
    fn select_new(&mut self, path: &str) {
        assert!(!crate::path_selection::allowed(&self.r.db, &self.project, path).unwrap());
        let revision = crate::path_selection::revision(&self.r.db, &self.project).unwrap();
        let path = crate::path_selection::normalized(path);
        let mut rules = crate::path_selection::rules(&self.r.db, &self.project).unwrap();
        rules.retain(|rule| rule.kind != "file" || rule.path != path);
        self.r
            .save_path_selection(&self.project, revision, rules)
            .unwrap();
        self.scan();
    }
    fn document(&self, name: &str) -> String {
        self.r
            .snapshot()
            .unwrap()
            .documents
            .iter()
            .find(|s| s.name == name)
            .unwrap()
            .document_id
            .clone()
    }
    fn count(&self, document: &str) -> usize {
        self.r.versions(document).unwrap().len()
    }
    fn pending_archive(&self) -> (String, ArchivePlan) {
        let(id,json):(String,String)=self.r.db.query_row("SELECT id,payload FROM operations WHERE kind='archive' AND state!='done' ORDER BY rowid DESC LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        (id, serde_json::from_str(&json).unwrap())
    }
    fn prepare_replacement(&mut self, old: &str, new: &str, bytes: &str) -> String {
        let document = self.document(old);
        fs::write(self.root.join(new), bytes).unwrap();
        self.r.refresh(&self.project).unwrap();
        // Newly discovered paths require explicit folder selection before this
        // fixture can exercise the lower-level capture and recovery journal.
        let revision = crate::path_selection::revision(&self.r.db, &self.project).unwrap();
        let mut rules = crate::path_selection::rules(&self.r.db, &self.project).unwrap();
        let new_path = crate::path_selection::normalized(new);
        rules.retain(|rule| !(rule.kind == "file" && rule.path == new_path));
        self.r
            .save_path_selection(&self.project, revision, rules)
            .unwrap();
        let sid = self
            .r
            .snapshot()
            .unwrap()
            .documents
            .iter()
            .find(|s| s.name == new)
            .unwrap()
            .id
            .clone();
        self.r
            .db
            .execute(
                "UPDATE source_files SET document_id=?1,disposition='tracked' WHERE id=?2",
                rusqlite::params![document, sid],
            )
            .unwrap();
        let source = self.r.source(&sid).unwrap();
        let root = PathBuf::from(self.r.path(&self.project).unwrap());
        let stage = storage::stage(&root, &source.relative, &self.r.store).unwrap();
        self.r
            .capture(&source, stage, "new_replacement", true)
            .unwrap();
        document
    }
}
#[test]
fn v1_migration_preserves_ids_preferences_and_does_not_capture_or_move() {
    let temp = tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("Master_v1.md"), "original").unwrap();
    let db = temp.path().join("registry.db");
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(include_str!("../migrations/001_registry.sql"))
            .unwrap();
        c.execute("INSERT INTO projects(id,name,path,path_key,created_at) VALUES('project-id','Custom',?1,?1,'2026-01-01T00:00:00Z')",[crate::scanner::canonical(root.to_str().unwrap()).unwrap()]).unwrap();
        c.execute_batch("INSERT INTO documents(id,project_id,name,relative_path,path_key,kind,size,modified_at,last_observed,status) VALUES('document-id','project-id','Master_v1.md','Master_v1.md','master_v1.md','markdown',8,NULL,'2026-01-01T00:00:00Z','available'); INSERT INTO preferences VALUES('theme','dark'); PRAGMA user_version=1;").unwrap();
    }
    let r = Registry::open_legacy_fixture(&db).unwrap();
    let s = r.snapshot().unwrap();
    assert_eq!(s.projects[0].id, "project-id");
    assert_eq!(s.documents[0].id, "document-id");
    assert_eq!(s.documents[0].document_id, "document-id");
    assert_eq!(s.theme, "dark");
    assert!(!s.projects[0].tracking_enabled);
    assert!(!s.projects[0].archive_enabled);
    assert!(r.versions("document-id").unwrap().is_empty());
    assert!(!root.join("Old Context Files").exists());
    assert_eq!(
        fs::read_to_string(root.join("Master_v1.md")).unwrap(),
        "original"
    );
    drop(r);
    Registry::open_legacy_fixture(&db).unwrap();
}
#[test]
fn matching_only_normalizes_explicit_trailing_versions_and_dates() {
    use crate::matching::stem;
    for name in [
        "Boyd_Master_Context_2026-09-28_v4.md",
        "Boyd_Master_Context_20261019_version_3.markdown",
        "Boyd_Master_Context_v2.1.docx",
    ] {
        assert_eq!(stem(name).normalized, "boyd master context");
        assert!(stem(name).versioned);
    }
    assert_ne!(
        stem("Boyd_Master_Context.md").normalized,
        stem("Boyd_Technical_Documentation.md").normalized
    );
    assert_eq!(
        stem("v2_Workstream_2026_Draft.md").normalized,
        "v2 workstream 2026 draft"
    );
}
#[test]
fn independent_initial_versions_same_path_archival_and_duplicate_hashes() {
    let mut f = Fixture::new(&[
        ("Master_Context_v1.md", "master one"),
        ("Technical_Documentation_v1.md", "technical one"),
    ]);
    f.enable(true);
    let master = f.document("Master_Context_v1.md");
    let technical = f.document("Technical_Documentation_v1.md");
    assert_ne!(master, technical);
    assert_eq!(f.count(&master), 1);
    assert_eq!(f.count(&technical), 1);
    assert!(!f.root.join("Old Context Files").exists());
    fs::write(f.root.join("Master_Context_v1.md"), "master two").unwrap();
    f.scan();
    assert_eq!(f.count(&master), 2);
    assert_eq!(f.count(&technical), 1);
    let v = f.r.versions(&master).unwrap();
    assert_eq!(
        fs::read_to_string(&v[1].snapshot_path).unwrap(),
        "master one"
    );
    assert_eq!(
        fs::read_to_string(v[1].archive_path.as_ref().unwrap()).unwrap(),
        "master one"
    );
    assert!(v[0].current);
    assert_eq!(
        fs::read_to_string(f.root.join("Master_Context_v1.md")).unwrap(),
        "master two"
    );
    for _ in 0..3 {
        f.scan()
    }
    assert_eq!(f.count(&master), 2);
    assert!(f.r.tracking_view(&f.project).unwrap().operations.is_empty());
    fs::write(f.root.join("Master_Context_v1.md"), "master one").unwrap();
    f.scan();
    assert_eq!(f.count(&master), 2);
    assert_eq!(
        f.r.versions(&master)
            .unwrap()
            .iter()
            .find(|v| v.current)
            .unwrap()
            .number,
        1
    );
}

#[test]
fn current_filename_label_is_independent_of_snapshot_count_and_cloud_sequence() {
    let mut f = Fixture::new(&[
        ("RAP_Master_Context_v2.md", "two"),
        ("RAP_Master_Context_v4.md", "four"),
        ("RAP_Master_Context_v6.md", "six"),
    ]);
    f.enable(false);
    let id = f.document("RAP_Master_Context_v6.md");
    let view = f.r.tracking_view(&f.project).unwrap();
    let family = view.families.iter().find(|x| x.id == id).unwrap();
    assert_eq!(family.current_label.as_deref(), Some("v6"));
    assert_eq!(family.current_number, Some(3));
    assert_eq!(family.version_count, 3);
    assert_eq!(
        crate::cloud::families(&f.r.db, &f.project)
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap()["currentNumber"],
        3
    );
    let before =
        f.r.versions(&id)
            .unwrap()
            .iter()
            .map(|v| (v.id.clone(), v.number, v.sha256.clone()))
            .collect::<Vec<_>>();
    f.scan();
    assert_eq!(
        f.r.versions(&id)
            .unwrap()
            .iter()
            .map(|v| (v.id.clone(), v.number, v.sha256.clone()))
            .collect::<Vec<_>>(),
        before
    );
    fs::write(f.root.join("RAP_Master_Context_v6.md"), "edited six").unwrap();
    f.scan();
    let view = f.r.tracking_view(&f.project).unwrap();
    let family = view.families.iter().find(|x| x.id == id).unwrap();
    assert_eq!(family.current_label.as_deref(), Some("v6"));
    assert_eq!(family.current_number, Some(4));
    assert_eq!(family.version_count, 3);
    assert_eq!(f.r.published_versions(&id).unwrap().len(), 3);
}

#[test]
fn filename_version_labels_preserve_decimal_labels_and_do_not_guess_unversioned_names() {
    for (name, label) in [
        ("RAP_Master_Context_v6.md", Some("v6")),
        ("Spec (V2.10).docx", Some("v2.10")),
        ("Report_version_6_2026-10-22.md", Some("v6")),
        ("Report_v06.md", Some("v06")),
        ("Report_2026-10-22.md", None),
        ("Report_v6_draft.md", None),
        ("Readme.md", None),
    ] {
        assert_eq!(
            crate::matching::version_label(name).as_deref(),
            label,
            "{name}"
        );
    }
}

#[test]
fn initial_numbered_exports_group_in_numeric_order_without_moving_sources() {
    let mut f = Fixture::new(&[
        ("CottonTrax_Architecture_v10.md", "ten"),
        ("CottonTrax_Architecture_v2.md", "two"),
        ("CottonTrax_Architecture_v1.md", "one"),
        ("CottonTrax_Architecture_Audit_v1.md", "audit"),
        ("nested/CottonTrax_Architecture_v3.md", "other"),
        ("CottonTrax_Architecture_v4.docx", "word"),
    ]);
    f.enable(false);
    let id = f.document("CottonTrax_Architecture_v1.md");
    assert_eq!(f.document("CottonTrax_Architecture_v2.md"), id);
    assert_eq!(f.document("CottonTrax_Architecture_v10.md"), id);
    let versions = f.r.versions(&id).unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| v.source_name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "CottonTrax_Architecture_v10.md",
            "CottonTrax_Architecture_v2.md",
            "CottonTrax_Architecture_v1.md"
        ]
    );
    assert!(versions[0].current);
    assert_eq!(versions[0].number, 3);
    assert_eq!(
        fs::read_to_string(&versions[2].snapshot_path).unwrap(),
        "one"
    );
    assert!(!f.root.join("Old Context Files").exists());
    assert_eq!(
        f.r.tracking_view(&f.project)
            .unwrap()
            .families
            .iter()
            .filter(|f| f.version_count > 0)
            .count(),
        4
    );
    for (name, bytes) in [
        ("CottonTrax_Architecture_v1.md", "one"),
        ("CottonTrax_Architecture_v2.md", "two"),
        ("CottonTrax_Architecture_v10.md", "ten"),
    ] {
        assert_eq!(fs::read_to_string(f.root.join(name)).unwrap(), bytes);
    }
    f.scan();
    f.scan();
    assert_eq!(f.count(&id), 3);
    fs::write(f.root.join("CottonTrax_Architecture_v11.md"), "eleven").unwrap();
    f.scan();
    assert_eq!(f.document("CottonTrax_Architecture_v11.md"), id);
    assert_eq!(f.count(&id), 4);
}

#[test]
fn initial_grouping_respects_selection_ambiguity_and_identical_bytes() {
    let mut f = Fixture::new(&[
        ("Report_v1.md", "same"),
        ("Report_v2.md", "same"),
        ("Report_v3.md", "excluded"),
        ("Notes_v1.md", "a"),
        ("Notes_v01.md", "b"),
        ("Dated_2026-10-01.md", "c"),
        ("Dated_2026-10-02.md", "d"),
        ("Decimal_v1.10.md", "ten"),
        ("Decimal_v1.2.md", "two"),
    ]);
    let revision = crate::path_selection::revision(&f.r.db, &f.project).unwrap();
    f.r.save_path_selection(
        &f.project,
        revision,
        vec![crate::path_selection::Rule {
            path: "Report_v3.md".into(),
            kind: "file".into(),
        }],
    )
    .unwrap();
    let ids =
        f.r.snapshot()
            .unwrap()
            .documents
            .iter()
            .filter(|s| s.name != "Report_v3.md")
            .map(|s| s.id.clone())
            .collect();
    f.r.configure_tracking(&f.project, true, false, ids)
        .unwrap();
    assert_eq!(f.document("Report_v1.md"), f.document("Report_v2.md"));
    assert_eq!(f.count(&f.document("Report_v1.md")), 2);
    assert_eq!(
        f.r.tracking_view(&f.project)
            .unwrap()
            .families
            .iter()
            .find(|x| x.id == f.document("Report_v1.md"))
            .unwrap()
            .active_filename
            .as_deref(),
        Some("Report_v2.md")
    );
    assert_eq!(f.count(&f.document("Report_v3.md")), 0);
    assert_ne!(f.document("Notes_v1.md"), f.document("Notes_v01.md"));
    assert_ne!(
        f.document("Dated_2026-10-01.md"),
        f.document("Dated_2026-10-02.md")
    );
    let decimal = f.document("Decimal_v1.2.md");
    assert_eq!(f.document("Decimal_v1.10.md"), decimal);
    assert_eq!(
        f.r.versions(&decimal).unwrap()[0].source_name,
        "Decimal_v1.10.md"
    );
}

#[test]
#[cfg_attr(
    not(windows),
    ignore = "Requires Windows guarded archive and restore moves"
)]
fn interrupted_numbered_import_recovers_order_after_restart_without_duplicate_captures() {
    let mut f = Fixture::new(&[
        ("Report_v1.md", "one"),
        ("Report_v2.md", "two"),
        ("Report_v3.md", "three"),
        ("Other.md", "other"),
    ]);
    f.r.db.execute_batch("CREATE TRIGGER fail_import BEFORE INSERT ON document_versions WHEN NEW.number=2 BEGIN SELECT RAISE(FAIL,'injected import failure'); END;").unwrap();
    let ids = f.r.source_ids(&f.project).unwrap();
    f.r.configure_tracking(&f.project, true, true, ids).unwrap();
    let id = f.document("Report_v1.md");
    assert_eq!(f.count(&id), 1);
    assert_eq!(f.count(&f.document("Other.md")), 1);
    let view = f.r.tracking_view(&f.project).unwrap();
    assert!(view.error.is_some());
    assert!(view.operations.iter().any(|o| o.kind == "initial_import"));
    assert_eq!(
        crate::cloud::families(&f.r.db, &f.project)
            .unwrap()
            .iter()
            .find(|x| x["id"] == id)
            .unwrap()["eligible"],
        0
    );
    f.r.db.execute_batch("DROP TRIGGER fail_import;").unwrap();
    let db = f.r.store.join("registry.db");
    f.r = Registry::open_legacy_fixture(&db).unwrap();
    f.scan();
    f.scan();
    let versions = f.r.versions(&id).unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| v.source_name.as_str())
            .collect::<Vec<_>>(),
        vec!["Report_v3.md", "Report_v2.md", "Report_v1.md"]
    );
    assert!(f.r.tracking_view(&f.project).unwrap().operations.is_empty());
    assert!(f.root.join("Old Context Files").exists());
    assert!(f.root.join("Report_v3.md").exists());
    assert!(!f.root.join("Report_v1.md").exists());
}

fn initialize_legacy_separate(f: &mut Fixture) {
    f.r.db
        .execute(
            "UPDATE projects SET tracking_enabled=1,tracking_initialized=1",
            [],
        )
        .unwrap();
    f.r.db
        .execute("UPDATE source_files SET disposition='tracked'", [])
        .unwrap();
    let ids = f.r.source_ids(&f.project).unwrap();
    for id in ids {
        let source = f.r.source(&id).unwrap();
        let root = PathBuf::from(f.r.path(&f.project).unwrap());
        let stage = crate::storage::stage(&root, &source.relative, &f.r.store).unwrap();
        f.r.capture(&source, stage, "initial_tracking", false)
            .unwrap();
    }
}

#[test]
fn restart_between_tracking_consent_and_import_planning_still_groups_in_order() {
    let mut f = Fixture::new(&[
        ("Report_v1.md", "one"),
        ("Report_v2.md", "two"),
        ("Other.md", "other"),
    ]);
    f.r.db
        .execute(
            "UPDATE projects SET tracking_enabled=1,tracking_initialized=2",
            [],
        )
        .unwrap();
    f.r.db.execute("UPDATE source_files SET disposition=CASE WHEN name='Other.md' THEN 'ignored' ELSE 'tracked' END",[]).unwrap();
    let db = f.r.store.join("registry.db");
    f.r = Registry::open_legacy_fixture(&db).unwrap();
    f.scan();
    let id = f.document("Report_v1.md");
    assert_eq!(f.document("Report_v2.md"), id);
    assert_eq!(f.count(&id), 2);
    assert_eq!(f.r.versions(&id).unwrap()[0].source_name, "Report_v2.md");
    assert_eq!(f.count(&f.document("Other.md")), 0);
}

#[test]
fn readded_legacy_project_regroups_simple_exports_but_retains_original_history_ids_and_bytes() {
    let mut f = Fixture::new(&[("Report_v1.md", "one"), ("Report_v2.md", "two")]);
    initialize_legacy_separate(&mut f);
    let old = f.document("Report_v2.md");
    let old_version = f.r.versions(&old).unwrap().remove(0);
    f.r.db
        .execute(
            "INSERT INTO cloud_documents(project_id,document_id) VALUES(?1,?2)",
            params![f.project, old],
        )
        .unwrap();
    f.r.remove_with_cloud_choice(&f.project, false).unwrap();
    assert_eq!(
        f.r.add("Restored", f.root.to_str().unwrap()).unwrap(),
        f.project
    );
    f.enable(false);
    let target = f.document("Report_v1.md");
    assert_eq!(f.document("Report_v2.md"), target);
    assert_eq!(f.count(&target), 2);
    let retained = f.r.versions(&old).unwrap().remove(0);
    assert_eq!(retained.id, old_version.id);
    assert_eq!(retained.sha256, old_version.sha256);
    assert_eq!(retained.number, old_version.number);
    assert_eq!(fs::read_to_string(retained.snapshot_path).unwrap(), "two");
    let view = f.r.tracking_view(&f.project).unwrap();
    assert_eq!(
        view.families
            .iter()
            .filter(|f| f.state == "grouped_history")
            .count(),
        1
    );
    assert_eq!(
        view.families
            .iter()
            .filter(|f| f.state != "grouped_history" && f.version_count > 0)
            .count(),
        1
    );
    assert_eq!(
        f.r.db
            .query_row(
                "SELECT COUNT(*) FROM cloud_documents WHERE project_id=?1",
                [&f.project],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert!(!f.root.join("Old Context Files").exists());
    f.scan();
    assert_eq!(f.count(&target), 2);
}

#[test]
fn retained_cloud_or_complex_histories_are_not_silently_regrouped() {
    for cloud in [false, true] {
        let mut f = Fixture::new(&[("Report_v1.md", "one"), ("Report_v2.md", "two")]);
        initialize_legacy_separate(&mut f);
        if cloud {
            f.r.db
                .execute(
                    "UPDATE cloud_projects SET store_id='vs_retained',store_state='linked'",
                    [],
                )
                .unwrap();
        } else {
            fs::write(f.root.join("Report_v1.md"), "edited").unwrap();
            f.scan();
        }
        let first = f.document("Report_v1.md");
        let second = f.document("Report_v2.md");
        f.r.configure_tracking(&f.project, false, false, vec![])
            .unwrap();
        f.enable(false);
        assert_eq!(f.document("Report_v1.md"), first);
        assert_eq!(f.document("Report_v2.md"), second);
        assert_ne!(first, second);
        assert!(f
            .r
            .tracking_view(&f.project)
            .unwrap()
            .activity
            .iter()
            .any(|a| a.kind == "import_review"));
        assert!(f
            .r
            .tracking_view(&f.project)
            .unwrap()
            .import_notice
            .is_some());
    }
}
#[test]
#[cfg_attr(
    not(windows),
    ignore = "Requires Windows guarded archive and restore moves"
)]
fn confident_new_filename_archives_previous_source_and_retains_family_id() {
    let mut f = Fixture::new(&[("Master_Context_2026-10-08_v1.md", "one")]);
    f.enable(true);
    let id = f.document("Master_Context_2026-10-08_v1.md");
    fs::write(f.root.join("Master_Context_2026-10-19_v2.md"), "two").unwrap();
    f.scan();
    let state = f.r.tracking_view(&f.project).unwrap();
    assert!(state.error.is_none(), "{:?}", state.error);
    assert!(state.reviews.is_empty());
    assert_eq!(f.document("Master_Context_2026-10-19_v2.md"), id);
    assert_eq!(f.count(&id), 2);
    assert!(!f.root.join("Master_Context_2026-10-08_v1.md").exists());
    assert!(f.root.join("Master_Context_2026-10-19_v2.md").exists());
    let v = f.r.versions(&id).unwrap();
    assert_eq!(
        fs::read_to_string(v[1].archive_path.as_ref().unwrap()).unwrap(),
        "one"
    );
    let before = f.r.snapshot().unwrap().documents.len();
    f.scan();
    assert_eq!(f.r.snapshot().unwrap().documents.len(), before);
    assert_eq!(f.count(&id), 2);
}
#[test]
fn ambiguous_families_and_other_directories_require_review_and_manual_associations_persist() {
    let mut f = Fixture::new(&[
        ("Design_Notes_v1.md", "first"),
        ("Design_Notes_2026-10-01_v1.md", "second"),
    ]);
    f.enable(true);
    let id = f.document("Design_Notes_v1.md");
    fs::write(f.root.join("Design_Notes_v3.md"), "third").unwrap();
    f.scan();
    assert!(!crate::path_selection::allowed(&f.r.db, &f.project, "Design_Notes_v3.md").unwrap());
    assert!(f
        .r
        .path_selection(&f.project)
        .unwrap()
        .entries
        .iter()
        .any(|entry| entry.path == "Design_Notes_v3.md" && entry.new));
    assert_eq!(f.count(&id), 1);
    f.select_new("Design_Notes_v3.md");
    let review = f.r.tracking_view(&f.project).unwrap().reviews.remove(0);
    assert_eq!(review.candidate_ids.len(), 2);
    assert!(f.root.join("Design_Notes_v1.md").exists());
    f.r.resolve_match(&f.project, &review.source_id, "assign", Some(id.clone()))
        .unwrap();
    assert_eq!(f.count(&id), 2);
    fs::write(f.root.join("Design_Notes_v4.md"), "fourth").unwrap();
    f.scan();
    assert!(f.r.tracking_view(&f.project).unwrap().reviews.is_empty());
    assert_eq!(f.count(&id), 3);
    fs::create_dir(f.root.join("other")).unwrap();
    fs::write(f.root.join("other/Design_Notes_v5.md"), "other workstream").unwrap();
    f.scan();
    f.select_new("other/Design_Notes_v5.md");
    let review = f.r.tracking_view(&f.project).unwrap().reviews.remove(0);
    f.r.resolve_match(&f.project, &review.source_id, "new", None)
        .unwrap();
    assert_eq!(f.count(&id), 3);
    assert_ne!(f.r.source(&review.source_id).unwrap().document_id, id);
}
#[test]
fn identical_content_copy_needs_review_but_rename_preserves_identity_without_new_version() {
    let mut f = Fixture::new(&[("Master_Context_v1.md", "same")]);
    f.enable(false);
    let id = f.document("Master_Context_v1.md");
    fs::rename(
        f.root.join("Master_Context_v1.md"),
        f.root.join("Renamed.md"),
    )
    .unwrap();
    f.scan();
    assert_eq!(f.document("Renamed.md"), id);
    assert_eq!(f.count(&id), 1);
    assert!(f.r.tracking_view(&f.project).unwrap().reviews.is_empty());
    fs::copy(f.root.join("Renamed.md"), f.root.join("Copy.md")).unwrap();
    f.scan();
    f.select_new("Copy.md");
    let review = f.r.tracking_view(&f.project).unwrap().reviews.remove(0);
    assert!(review.explanation.contains("Identical"));
    f.r.resolve_match(&f.project, &review.source_id, "assign", Some(id.clone()))
        .unwrap();
    assert_eq!(f.count(&id), 1);
    assert!(f.root.join("Renamed.md").exists());
    assert!(f.root.join("Copy.md").exists());
}
#[test]
fn tracking_without_archival_disable_reenable_and_unregistration_retain_history() {
    let mut f = Fixture::new(&[("Master_Context_v1.md", "one")]);
    f.enable(false);
    let id = f.document("Master_Context_v1.md");
    fs::write(f.root.join("Master_Context_v2.md"), "two").unwrap();
    f.scan();
    assert!(f.root.join("Master_Context_v1.md").exists());
    assert_eq!(f.count(&id), 2);
    f.scan();
    assert_eq!(
        f.r.tracking_view(&f.project)
            .unwrap()
            .families
            .iter()
            .find(|d| d.id == id)
            .unwrap()
            .active_filename
            .as_deref(),
        Some("Master_Context_v2.md")
    );
    f.r.configure_tracking(&f.project, false, false, vec![])
        .unwrap();
    fs::write(f.root.join("Master_Context_v2.md"), "three").unwrap();
    f.scan();
    assert_eq!(f.count(&id), 2);
    f.r.configure_tracking(&f.project, true, false, vec![])
        .unwrap();
    assert_eq!(f.count(&id), 3);
    let snapshot = f.r.versions(&id).unwrap()[0].snapshot_path.clone();
    f.r.remove(&f.project).unwrap();
    assert!(f.r.snapshot().unwrap().projects.is_empty());
    assert!(PathBuf::from(&snapshot).exists());
    let restored = f.r.add("Restored", f.root.to_str().unwrap()).unwrap();
    assert_eq!(restored, f.project);
    assert!(!f.r.tracking_flags(&restored).unwrap().0);
    assert_eq!(f.count(&id), 3);
}
#[test]
#[cfg_attr(
    not(windows),
    ignore = "Requires Windows guarded archive and restore moves"
)]
fn changed_old_source_and_destination_collisions_never_move_or_overwrite() {
    let mut f = Fixture::new(&[("Master_v1.md", "one")]);
    f.enable(true);
    let document = f.prepare_replacement("Master_v1.md", "Master_v2.md", "two");
    let (_, plan) = f.pending_archive();
    fs::write(f.root.join("Master_v1.md"), "unexpected new work").unwrap();
    let errors = f.r.recover_operations(&f.project, true).unwrap();
    assert!(!errors.is_empty());
    assert!(f.root.join("Master_v1.md").exists());
    assert!(!f.root.join(&plan.destination).exists());
    assert_eq!(f.count(&document), 2);
    fs::write(f.root.join("Master_v1.md"), "one").unwrap();
    let dest = f.root.join(&plan.destination);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(&dest, "unrelated existing archive").unwrap();
    assert!(!f.r.recover_operations(&f.project, true).unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(&dest).unwrap(),
        "unrelated existing archive"
    );
    assert!(f.root.join("Master_v1.md").exists());
    fs::remove_file(&dest).unwrap();
    assert!(f.r.recover_operations(&f.project, true).unwrap().is_empty());
    assert!(!f.root.join("Master_v1.md").exists());
    assert_eq!(fs::read_to_string(dest).unwrap(), "one");
}
#[test]
fn capture_recovers_before_and_after_finalization_without_duplicate_versions() {
    for phase in 0..3 {
        let f = Fixture::new(&[("Master.md", "durable bytes")]);
        let sid = f.r.source_ids(&f.project).unwrap().remove(0);
        let source = f.r.source(&sid).unwrap();
        let root = PathBuf::from(f.r.path(&f.project).unwrap());
        let stage = storage::stage(&root, &source.relative, &f.r.store).unwrap();
        f.r.db
            .execute(
                "UPDATE projects SET tracking_enabled=1,tracking_initialized=1 WHERE id=?1",
                [&f.project],
            )
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let vid = uuid::Uuid::new_v4().to_string();
        let plan = CapturePlan {
            project: f.project.clone(),
            document: source.document_id.clone(),
            source: sid,
            version: vid.clone(),
            number: 1,
            name: source.name,
            relative: source.relative,
            modified: stage.modified,
            size: stage.size,
            hash: stage.hash,
            temporary: stage.temporary,
            snapshot: format!("snapshots/{}/{}/{vid}.md", f.project, source.document_id),
            reason: "initial_tracking".into(),
            captured_at: models::now(),
            previous_version: None,
            previous_source: None,
            may_archive: false,
            version_key: None,
        };
        f.r.db.execute("INSERT INTO operations(id,project_id,document_id,dedupe_key,kind,payload,created_at,updated_at) VALUES(?1,?2,?3,?1,'capture',?4,?5,?5)",rusqlite::params![id,f.project,plan.document,serde_json::to_string(&plan).unwrap(),models::now()]).unwrap();
        if phase > 0 {
            storage::snapshot_finalize(
                &f.r.store,
                &plan.temporary,
                &plan.snapshot,
                &plan.hash,
                false,
            )
            .unwrap();
        }
        if phase == 2 {
            f.r.db
                .execute("UPDATE operations SET state='finalized' WHERE id=?1", [&id])
                .unwrap();
            storage::snapshot_seal(&f.r.store, &plan.temporary, &plan.snapshot).unwrap();
        }
        let db = f.r.store.join("registry.db");
        drop(f.r);
        let mut r = Registry::open_legacy_fixture(&db).unwrap();
        let errors = r.recover_operations(&f.project, true).unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert!(r.recover_operations(&f.project, true).unwrap().is_empty());
        assert_eq!(r.versions(&plan.document).unwrap().len(), 1);
        assert_eq!(
            fs::read_to_string(r.store.join(&plan.snapshot)).unwrap(),
            "durable bytes"
        );
    }
}
#[test]
#[cfg_attr(
    not(windows),
    ignore = "Requires Windows guarded archive and restore moves"
)]
fn archive_recovers_after_source_rename_before_database_commit() {
    let mut f = Fixture::new(&[("Master_v1.md", "one")]);
    f.enable(true);
    let document = f.prepare_replacement("Master_v1.md", "Master_v2.md", "two");
    let (operation, mut plan) = f.pending_archive();
    let root = PathBuf::from(f.r.path(&f.project).unwrap());
    let source = storage::checked(&root, "Master_v1.md", false).unwrap();
    let dest = storage::checked(&root, &plan.destination, true).unwrap();
    let old = storage::locked_read(&source.path, true).unwrap();
    plan.old_identity = Some(storage::file_identity(&old).unwrap());
    f.r.db
        .execute(
            "UPDATE operations SET payload=?1 WHERE id=?2",
            rusqlite::params![serde_json::to_string(&plan).unwrap(), operation],
        )
        .unwrap();
    storage::rename_verified(&old, &dest.path).unwrap();
    drop(old);
    assert!(f.r.recover_operations(&f.project, true).unwrap().is_empty());
    assert_eq!(
        f.r.versions(&document).unwrap()[1].archive_path.as_deref(),
        Some(dest.path.to_str().unwrap())
    );
    assert_eq!(fs::read_to_string(dest.path).unwrap(), "one");
    assert!(f.r.recover_operations(&f.project, true).unwrap().is_empty());
}
#[test]
fn preexisting_archive_contents_are_excluded_case_insensitively() {
    let mut f = Fixture::new(&[
        ("Master_v1.md", "one"),
        ("OLD CONTEXT FILES/unrelated.md", "user owned"),
        ("nested/Old Context Files/history.md", "old"),
    ]);
    assert_eq!(f.r.snapshot().unwrap().documents.len(), 1);
    f.enable(cfg!(windows));
    fs::write(f.root.join("Master_v2.md"), "two").unwrap();
    f.scan();
    assert_eq!(
        fs::read_to_string(f.root.join("OLD CONTEXT FILES/unrelated.md")).unwrap(),
        "user owned"
    );
    assert_eq!(
        f.r.snapshot().unwrap().documents.len(),
        if cfg!(windows) { 1 } else { 2 }
    );
}
#[cfg(windows)]
#[test]
fn locked_writes_are_retried_and_archive_junctions_are_refused() {
    use std::os::windows::fs::OpenOptionsExt;
    let mut f = Fixture::new(&[("Master_v1.md", "one")]);
    f.enable(true);
    let document = f.document("Master_v1.md");
    let writer = fs::OpenOptions::new()
        .write(true)
        .share_mode(1)
        .open(f.root.join("Master_v1.md"))
        .unwrap();
    assert!(f
        .r
        .reconcile(
            &f.project,
            "watcher",
            &HashSet::from([models::key("Master_v1.md")]),
            false
        )
        .unwrap());
    assert_eq!(f.count(&document), 1);
    assert!(f.r.current_location(&document).is_ok());
    drop(writer);
    let outside = f._temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(f.root.join("Old Context Files"))
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success());
    fs::write(f.root.join("Master_v2.md"), "two").unwrap();
    f.scan();
    assert!(f.root.join("Master_v1.md").exists());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    assert!(!f.r.tracking_view(&f.project).unwrap().operations.is_empty());
    fs::remove_dir(f.root.join("Old Context Files")).unwrap();
}
#[cfg(windows)]
#[test]
fn native_watcher_captures_changes_stops_when_disabled_and_reconciles_after_restart() {
    use std::{
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };
    fn wait_until(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "Native watcher did not reconcile within its test deadline"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }
    let mut f = Fixture::new(&[("Master.md", "one")]);
    f.enable(false);
    let document = f.document("Master.md");
    let root = f.root.clone();
    let project = f.project.clone();
    let db = f.r.store.join("registry.db");
    let shared = Arc::new(Mutex::new(f.r));
    let watcher = crate::monitor::Monitor::start(shared.clone(), |_| {}).unwrap();
    wait_until(|| {
        shared
            .lock()
            .unwrap()
            .tracking_view(&project)
            .unwrap()
            .watch_status
            == "watching"
    });
    fs::write(root.join("Master.md"), "two").unwrap();
    wait_until(|| shared.lock().unwrap().versions(&document).unwrap().len() == 2);
    fs::write(root.join("Master.md"), "two").unwrap();
    thread::sleep(Duration::from_secs(2));
    assert_eq!(shared.lock().unwrap().versions(&document).unwrap().len(), 2);
    shared
        .lock()
        .unwrap()
        .configure_tracking(&project, false, false, vec![])
        .unwrap();
    fs::write(root.join("Master.md"), "three while paused").unwrap();
    thread::sleep(Duration::from_secs(2));
    assert_eq!(shared.lock().unwrap().versions(&document).unwrap().len(), 2);
    shared
        .lock()
        .unwrap()
        .configure_tracking(&project, true, false, vec![])
        .unwrap();
    assert_eq!(shared.lock().unwrap().versions(&document).unwrap().len(), 3);
    watcher.shutdown();
    drop(shared);
    fs::write(root.join("Master.md"), "four while closed").unwrap();
    let shared = Arc::new(Mutex::new(Registry::open_legacy_fixture(&db).unwrap()));
    let watcher = crate::monitor::Monitor::start(shared.clone(), |_| {}).unwrap();
    wait_until(|| shared.lock().unwrap().versions(&document).unwrap().len() == 4);
    watcher.shutdown();
}
#[test]
fn archive_edits_do_not_change_snapshots_and_snapshot_collisions_are_non_destructive() {
    let mut f = Fixture::new(&[("説明_設計_v1.md", "original Ω")]);
    f.enable(true);
    let document = f.document("説明_設計_v1.md");
    fs::write(f.root.join("説明_設計_v1.md"), "new content").unwrap();
    f.scan();
    let versions = f.r.versions(&document).unwrap();
    assert!(fs::metadata(&versions[1].snapshot_path)
        .unwrap()
        .permissions()
        .readonly());
    let archive = versions[1].archive_path.as_ref().unwrap();
    fs::write(archive, "manually edited archive").unwrap();
    assert_eq!(
        fs::read_to_string(&versions[1].snapshot_path).unwrap(),
        "original Ω"
    );
    assert!(f.r.version_location(&versions[1].id, true).is_err());
    assert!(f.r.version_location(&versions[1].id, false).is_ok());
    f.scan();
    assert_eq!(f.count(&document), 2);
    let root = PathBuf::from(f.r.path(&f.project).unwrap());
    let stage = storage::stage(&root, "説明_設計_v1.md", &f.r.store).unwrap();
    let relative = PathBuf::from(&versions[1].snapshot_path)
        .strip_prefix(&f.r.store)
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(storage::snapshot_finalize(
        &f.r.store,
        &stage.temporary,
        &relative,
        &stage.hash,
        false
    )
    .is_err());
    assert_eq!(
        fs::read_to_string(&versions[1].snapshot_path).unwrap(),
        "original Ω"
    );
}
#[test]
#[cfg_attr(
    not(windows),
    ignore = "Requires Windows guarded archive and restore moves"
)]
fn pending_archives_resume_only_after_explicit_permission_and_recovery_rejects_unowned_bytes() {
    let mut f = Fixture::new(&[("Master_v1.md", "one")]);
    f.enable(true);
    f.prepare_replacement("Master_v1.md", "Master_v2.md", "two");
    let (_, plan) = f.pending_archive();
    f.r.configure_tracking(&f.project, true, false, vec![])
        .unwrap();
    assert!(f.r.recover_operations(&f.project, true).unwrap().is_empty());
    assert!(f.root.join("Master_v1.md").exists());
    // A matching hash alone at an unexpected destination is not ownership evidence.
    let dest = f.root.join(&plan.destination);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(&dest, "one").unwrap();
    fs::rename(
        f.root.join("Master_v1.md"),
        f.root.join("externally-moved.md"),
    )
    .unwrap();
    f.r.configure_tracking(&f.project, true, true, vec![])
        .unwrap();
    assert!(!f.r.tracking_view(&f.project).unwrap().operations.is_empty());
    assert_eq!(fs::read_to_string(&dest).unwrap(), "one");
    assert!(f.root.join("externally-moved.md").exists());
    fs::remove_file(&dest).unwrap();
    fs::rename(
        f.root.join("externally-moved.md"),
        f.root.join("Master_v1.md"),
    )
    .unwrap();
    f.r.configure_tracking(&f.project, true, true, vec![])
        .unwrap();
    assert!(f.r.tracking_view(&f.project).unwrap().operations.is_empty());
    assert!(!f.root.join("Master_v1.md").exists());
}
#[test]
fn initialization_can_ignore_existing_files_and_word_lock_files_are_not_documents() {
    let mut f = Fixture::new(&[
        ("Master_v1.md", "one"),
        ("Ignored.md", "ignore"),
        ("~$Locked.docx", "temporary lock"),
    ]);
    assert_eq!(f.r.snapshot().unwrap().documents.len(), 2);
    let selected =
        f.r.snapshot()
            .unwrap()
            .documents
            .iter()
            .find(|s| s.name == "Master_v1.md")
            .unwrap()
            .id
            .clone();
    let revision = crate::path_selection::revision(&f.r.db, &f.project).unwrap();
    f.r.save_path_selection(
        &f.project,
        revision,
        vec![crate::path_selection::Rule {
            path: "Ignored.md".into(),
            kind: "file".into(),
        }],
    )
    .unwrap();
    // The legacy argument cannot override the saved folder selection.
    f.r.configure_tracking(&f.project, true, false, vec![selected])
        .unwrap();
    let ignored = f.document("Ignored.md");
    assert_eq!(f.count(&ignored), 0);
    fs::write(f.root.join("Ignored.md"), "still ignored").unwrap();
    f.scan();
    assert_eq!(f.count(&ignored), 0);
    let source =
        f.r.snapshot()
            .unwrap()
            .documents
            .iter()
            .find(|s| s.name == "Ignored.md")
            .unwrap()
            .id
            .clone();
    assert!(f.r.resolve_match(&f.project, &source, "new", None).is_err());
    let revision = crate::path_selection::revision(&f.r.db, &f.project).unwrap();
    f.r.save_path_selection(&f.project, revision, vec![])
        .unwrap();
    f.r.resolve_match(&f.project, &source, "new", None).unwrap();
    assert_eq!(f.count(&ignored), 1);
}
#[test]
fn nested_binary_word_sources_with_identical_names_have_independent_byte_exact_histories() {
    let mut f = Fixture::new(&[
        ("a/Spec.docx", "placeholder"),
        ("b/Spec.docx", "placeholder"),
    ]);
    let bytes = [0x50u8, 0x4b, 3, 4, 0, 0xff, 0x80, 0x0a];
    fs::write(f.root.join("a/Spec.docx"), bytes).unwrap();
    fs::write(f.root.join("b/Spec.docx"), bytes).unwrap();
    f.enable(true);
    let sources = f.r.snapshot().unwrap().documents;
    let first = sources
        .iter()
        .find(|s| s.relative_path.replace('\\', "/") == "a/Spec.docx")
        .unwrap();
    let second = sources
        .iter()
        .find(|s| s.relative_path.replace('\\', "/") == "b/Spec.docx")
        .unwrap();
    assert_ne!(first.document_id, second.document_id);
    assert_eq!(f.count(&first.document_id), 1);
    assert_eq!(f.count(&second.document_id), 1);
    let snapshot = f.r.versions(&first.document_id).unwrap()[0]
        .snapshot_path
        .clone();
    assert_eq!(fs::read(snapshot).unwrap(), bytes);
    let updated = [0x50u8, 0x4b, 3, 4, 0, 0xfe, 0x81, 0x0a];
    fs::write(f.root.join("a/Spec.docx"), updated).unwrap();
    f.scan();
    assert_eq!(f.count(&first.document_id), 2);
    assert_eq!(f.count(&second.document_id), 1);
    let versions = f.r.versions(&first.document_id).unwrap();
    assert_eq!(fs::read(&versions[0].snapshot_path).unwrap(), updated);
    assert_eq!(
        fs::read(versions[1].archive_path.as_ref().unwrap()).unwrap(),
        bytes
    );
}
#[test]
fn archive_copy_recovers_partial_staging_and_final_link_without_touching_current_source() {
    for phase in 0..2 {
        let mut f = Fixture::new(&[("Master.md", "one")]);
        f.enable(true);
        let document = f.prepare_replacement("Master.md", "Master.md", "two");
        let (operation, plan) = f.pending_archive();
        assert_eq!(plan.mode, "copy");
        let root = PathBuf::from(f.r.path(&f.project).unwrap());
        let original_temp = f.root.join(&plan.temporary);
        fs::create_dir_all(original_temp.parent().unwrap()).unwrap();
        if phase == 0 {
            fs::write(&original_temp, "incomplete").unwrap();
        } else {
            let old = f.r.version_location(&plan.old_version, false).unwrap();
            storage::archive_copy(
                std::path::Path::new(&old),
                &root,
                &plan.temporary,
                &plan.destination,
                "7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed",
                false,
                (None, |identity| {
                    let mut receipt = plan.clone();
                    receipt.old_identity = Some(identity.into());
                    f.r.db
                        .execute(
                            "UPDATE operations SET payload=?1 WHERE id=?2",
                            params![serde_json::to_string(&receipt).unwrap(), operation],
                        )
                        .unwrap();
                    Ok(())
                }),
            )
            .unwrap();
        }
        let errors = f.r.recover_operations(&f.project, true).unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(f.count(&document), 2);
        assert_eq!(fs::read_to_string(f.root.join("Master.md")).unwrap(), "two");
        assert_eq!(
            fs::read_to_string(f.root.join(&plan.destination)).unwrap(),
            "one"
        );
        if phase == 0 {
            assert_eq!(fs::read_to_string(original_temp).unwrap(), "incomplete");
        }
        assert!(f.r.recover_operations(&f.project, true).unwrap().is_empty());
    }
}

#[test]
fn repeated_markdown_and_word_saves_are_revisions_until_filename_version_increases() {
    let mut f = Fixture::new(&[
        ("Notes_v4.md", "Original"),
        ("Spec_v4.docx", "original docx bytes"),
    ]);
    f.enable(false);
    let ids = [f.document("Notes_v4.md"), f.document("Spec_v4.docx")];
    let first = ids
        .iter()
        .map(|id| f.r.versions(id).unwrap()[0].snapshot_path.clone())
        .collect::<Vec<_>>();
    for n in 0..12 {
        fs::write(
            f.root.join("Notes_v4.md"),
            format!("Capitalization edit {n}"),
        )
        .unwrap();
        fs::write(
            f.root.join("Spec_v4.docx"),
            format!("Picture position and package metadata {n}"),
        )
        .unwrap();
        f.scan();
        for id in &ids {
            assert_eq!(f.r.published_versions(id).unwrap().len(), 1);
            let view = f.r.tracking_view(&f.project).unwrap();
            let family = view
                .families
                .iter()
                .find(|family| &family.id == id)
                .unwrap();
            assert_eq!(family.version_count, 1);
            assert_eq!(family.current_label.as_deref(), Some("v4"));
        }
    }
    assert_eq!(fs::read_to_string(&first[0]).unwrap(), "Original");
    assert_eq!(
        fs::read_to_string(&first[1]).unwrap(),
        "original docx bytes"
    );
    let count = f.r.versions(&ids[0]).unwrap().len();
    fs::OpenOptions::new()
        .write(true)
        .open(f.root.join("Notes_v4.md"))
        .unwrap()
        .set_modified(std::time::SystemTime::now())
        .unwrap();
    f.scan();
    assert_eq!(f.r.versions(&ids[0]).unwrap().len(), count);
    let db = f.r.store.join("registry.db");
    f.r = Registry::open_legacy_fixture(&db).unwrap();
    f.scan();
    for id in &ids {
        assert_eq!(f.r.published_versions(id).unwrap().len(), 1);
    }
    // A filename bump counts even when the exported bytes are unchanged.
    fs::rename(f.root.join("Notes_v4.md"), f.root.join("Notes_v5.md")).unwrap();
    f.scan();
    assert_eq!(f.r.published_versions(&ids[0]).unwrap().len(), 2);
    let latest = f.r.published_versions(&ids[0]).unwrap();
    assert_eq!(latest[0].source_name, "Notes_v5.md");
    assert_eq!(latest[0].sha256, latest[1].sha256);
    // Reverting v5 to v4 bytes still updates v5, rather than reusing v4's identity.
    fs::write(f.root.join("Notes_v5.md"), "Original").unwrap();
    f.scan();
    let versions = f.r.published_versions(&ids[0]).unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(
        versions.iter().find(|v| v.current).unwrap().source_name,
        "Notes_v5.md"
    );
}
#[test]
fn unnumbered_saves_and_equivalent_numeric_labels_do_not_inflate_versions() {
    assert_eq!(
        crate::versioning::key("Notes_v04.0.md"),
        crate::versioning::key("Notes_v4.md")
    );
    assert_ne!(
        crate::versioning::key("Notes_v4.1.md"),
        crate::versioning::key("Notes_v4.md")
    );
    let mut f = Fixture::new(&[("Working.md", "first")]);
    f.enable(false);
    let id = f.document("Working.md");
    fs::write(f.root.join("Working.md"), "second").unwrap();
    f.scan();
    fs::write(f.root.join("Working.md"), "first").unwrap();
    f.scan();
    assert_eq!(f.r.published_versions(&id).unwrap().len(), 1);
    let saved = f.r.published_versions(&id).unwrap();
    assert_eq!(
        fs::read_to_string(&saved[0].snapshot_path).unwrap(),
        "first"
    );
    assert!(saved[0].current);
}

#[test]
fn lowering_a_filename_version_requires_review_without_inflating_its_history() {
    let mut f = Fixture::new(&[("Notes_v4.md", "four")]);
    f.enable(false);
    let id = f.document("Notes_v4.md");
    fs::rename(f.root.join("Notes_v4.md"), f.root.join("Notes_v3.md")).unwrap();
    fs::write(f.root.join("Notes_v3.md"), "older content").unwrap();
    f.scan();
    assert_eq!(f.r.published_versions(&id).unwrap().len(), 1);
    let view = f.r.tracking_view(&f.project).unwrap();
    assert_eq!(view.reviews.len(), 1);
    assert!(view.reviews[0].explanation.contains("decreased"));
    assert_eq!(
        fs::read_to_string(&f.r.versions(&id).unwrap()[0].snapshot_path).unwrap(),
        "four"
    );
}

#[cfg(windows)]
#[test]
#[ignore = "explicit external-drive acceptance in a disposable directory"]
fn windows_exfat_archive_copy_publishes_and_recovers_without_hard_links() {
    let drive = std::env::var("CONTEXTDOCK_ARCHIVE_TEST_DRIVE").expect("Set an exFAT drive root");
    let root_dir = tempfile::Builder::new()
        .prefix("ContextDock_Archive_Test_v1_")
        .tempdir_in(drive)
        .unwrap();
    let root = fs::canonicalize(root_dir.path()).unwrap();
    let snapshot_dir = tempdir().unwrap();
    let snapshot = snapshot_dir.path().join("ContextDock_Snapshot_v1.md");
    fs::write(&snapshot, "one").unwrap();
    let hash = storage::hash(&mut storage::locked_read(&snapshot, false).unwrap()).unwrap();
    let destination = "Old Context Files/ContextDock_Test_v1.md";
    let temporary = "Old Context Files/.ContextDock_Staging_v1.tmp";
    let mut receipt = None;
    storage::archive_copy(
        &snapshot,
        &root,
        temporary,
        destination,
        &hash,
        false,
        (None, |id| {
            receipt = Some(id.to_string());
            Ok(())
        }),
    )
    .unwrap();
    assert!(!root.join(temporary).exists());
    assert_eq!(fs::read_to_string(root.join(destination)).unwrap(), "one");
    storage::archive_copy(
        &snapshot,
        &root,
        temporary,
        destination,
        &hash,
        false,
        (receipt.as_deref(), |_| panic!("must reuse receipt")),
    )
    .unwrap();
    assert!(storage::archive_copy(
        &snapshot,
        &root,
        temporary,
        destination,
        &hash,
        false,
        (None, |_| Ok(()))
    )
    .unwrap_err()
    .contains("collision"));
    assert_eq!(fs::read_to_string(snapshot).unwrap(), "one");
}

#[cfg(windows)]
#[test]
fn archive_copy_cannot_publish_without_durable_receipt() {
    let temp = tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let snapshot = root.join("ContextDock_Snapshot_v1.md");
    fs::write(&snapshot, "one").unwrap();
    let hash = storage::hash(&mut storage::locked_read(&snapshot, false).unwrap()).unwrap();
    let error = storage::archive_copy(
        &snapshot,
        &root,
        "Archive/.stage.tmp",
        "Archive/ContextDock_Test_v1.md",
        &hash,
        false,
        (None, |_| Err("journal unavailable".into())),
    )
    .unwrap_err();
    assert!(error.contains("journal unavailable"));
    assert!(!root.join("Archive/ContextDock_Test_v1.md").exists());
    assert_eq!(fs::read_to_string(snapshot).unwrap(), "one");
    assert_eq!(
        fs::read_to_string(root.join("Archive/.stage.tmp")).unwrap(),
        "one"
    );
}
