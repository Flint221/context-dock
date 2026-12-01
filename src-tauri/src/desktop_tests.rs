//! Desktop tests never use live credentials, project sources or the app database.
use crate::{
    cloud, desktop,
    path_selection::{self, Rule},
    registry::Registry,
    review::{self, ReviewRequest},
};
use std::{collections::HashSet, fs};
use tempfile::{tempdir, TempDir};
struct Fixture {
    root: std::path::PathBuf,
    r: Registry,
    id: String,
    // SQLite handles must close before Windows removes the temporary directory.
    _temp: TempDir,
}
#[test]
fn latest_approval_uses_drive_policy_and_rejects_changed_publication_settings() {
    let mut f = Fixture::new();
    review::set_preference(&f.r.db, "workflow.latest_only", true).unwrap();
    f.add("ContextDock_New_v1.md");
    let req = f.request("ContextDock_New_v1.md", "approve");
    let disabled = review::preview(&f.r, &req).unwrap();
    assert_eq!(cloud::n(&disabled, "cloudEnabled"), 0);
    crate::drive_publish::configure(&f.r.db, &f.id, "pilot-account", true, true).unwrap();
    assert!(review::apply(&mut f.r, &req, cloud::s(&disabled, "token")).is_err());
    assert!(!path_selection::allowed(&f.r.db, &f.id, "ContextDock_New_v1.md").unwrap());
    let enabled = review::preview(&f.r, &req).unwrap();
    assert_eq!(cloud::n(&enabled, "cloudEnabled"), 1);
    assert_eq!(cloud::n(&enabled, "automatic"), 1);
    assert_eq!(
        cloud::n(&cloud::project(&f.r.db, &f.id).unwrap(), "enabled"),
        0
    );
    crate::drive_publish::configure(&f.r.db, &f.id, "pilot-account", true, false).unwrap();
    assert!(review::apply(&mut f.r, &req, cloud::s(&enabled, "token")).is_err());
    let manual = review::preview(&f.r, &req).unwrap();
    review::apply(&mut f.r, &req, cloud::s(&manual, "token")).unwrap();
    assert!(path_selection::allowed(&f.r.db, &f.id, "ContextDock_New_v1.md").unwrap());
    let saved: (bool, bool, bool) =
        f.r.db
            .query_row(
                "SELECT enabled,automatic,recycle FROM drive_projects WHERE project_id=?1",
                [&f.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
    assert_eq!(saved, (true, false, false));
}

#[test]
fn latest_desktop_problems_ignore_retired_index_errors_and_show_drive_and_cleanup_failures() {
    let f = Fixture::new();
    review::set_preference(&f.r.db, "workflow.latest_only", true).unwrap();
    let retired =
        f.r.db
            .execute(
                "UPDATE cloud_projects SET error='Retired OpenAI failure' WHERE project_id=?1",
                [&f.id],
            )
            .unwrap();
    assert_eq!(retired, 1);
    assert!(desktop::problem_signature(&desktop::project_problems(&f.r.db).unwrap()[0]).is_none());
    crate::drive_publish::configure(&f.r.db, &f.id, "pilot-account", true, true).unwrap();
    let doc: String =
        f.r.db
            .query_row(
                "SELECT id FROM documents WHERE project_id=?1 AND merged_into IS NULL",
                [&f.id],
                |r| r.get(0),
            )
            .unwrap();
    f.r.db.execute("INSERT INTO drive_documents(document_id,project_id,file_id,state,error) VALUES(?1,?2,'fixture-cloud-file','offline','Drive is offline')",rusqlite::params![doc,f.id]).unwrap();
    f.r.db
        .execute(
            "UPDATE drive_projects SET error='Drive is offline' WHERE project_id=?1",
            [&f.id],
        )
        .unwrap();
    let problems = desktop::project_problems(&f.r.db).unwrap();
    assert_eq!(cloud::n(&problems[0], "failed"), 1);
    assert!(desktop::problem_signature(&problems[0])
        .unwrap()
        .contains("Drive is offline"));
    f.r.db
        .execute(
            "UPDATE source_files SET disposition='ignored' WHERE document_id=?1",
            [&doc],
        )
        .unwrap();
    f.r.db
        .execute(
            "UPDATE documents SET tracking_state='ignored' WHERE id=?1",
            [&doc],
        )
        .unwrap();
    assert!(desktop::problem_signature(&desktop::project_problems(&f.r.db).unwrap()[0]).is_none());
    f.r.db
        .execute(
            "UPDATE drive_projects SET enabled=0 WHERE project_id=?1",
            [&f.id],
        )
        .unwrap();
    f.r.db
        .execute(
            "INSERT INTO drive_cleanup(project_id,error) VALUES(?1,'A safety file needs recovery')",
            [&f.id],
        )
        .unwrap();
    assert!(
        desktop::problem_signature(&desktop::project_problems(&f.r.db).unwrap()[0])
            .unwrap()
            .contains("safety file needs recovery")
    );
}
#[test]
fn battery_saver_pauses_only_uploads_and_respects_persisted_override_and_manual_pause() {
    let f = Fixture::new();
    assert!(!desktop::uploads_paused_for_power(&f.r.db, false));
    assert!(desktop::uploads_paused_for_power(&f.r.db, true));
    review::set_preference(&f.r.db, "desktop.pause_on_battery_saver", false).unwrap();
    assert!(!desktop::uploads_paused_for_power(&f.r.db, true));
    review::set_preference(&f.r.db, "desktop.uploads_paused", true).unwrap();
    assert!(desktop::uploads_paused_for_power(&f.r.db, false));
    assert!(desktop::uploads_paused_for_power(&f.r.db, true));
    let flags = f.r.tracking_flags(&f.id).unwrap();
    assert!(flags.0);
    assert_eq!(cloud::jobs(&f.r.db, &f.id).unwrap().len(), 0);
}
#[test]
fn unchanged_notification_probe_does_not_write_or_invalidate_idle_cloud_checks() {
    let f = Fixture::new();
    let other = cloud::connect(&f.r.store.join("test.db")).unwrap();
    review::notice_due(&f.r.db, "test", "same", 100, 30).unwrap();
    let version = || {
        other
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    assert!(review::notice_due(&f.r.db, "test", "same", 150, 30).unwrap());
    assert_eq!(before, version());
    review::notice_due(&f.r.db, "test", "changed", 160, 30).unwrap();
    assert_ne!(before, version());
}
impl Fixture {
    fn new() -> Self {
        let t = tempdir().unwrap();
        let root = t.path().join("project");
        fs::create_dir(&root).unwrap();
        fs::create_dir(t.path().join("app")).unwrap();
        fs::write(root.join("Existing_v1.md"), "original").unwrap();
        let mut r = Registry::open_legacy_fixture(&t.path().join("app/test.db")).unwrap();
        let id = r.add("Disposable", root.to_str().unwrap()).unwrap();
        r.configure_tracking(&id, true, false, r.source_ids(&id).unwrap())
            .unwrap();
        Self {
            _temp: t,
            root,
            r,
            id,
        }
    }
    fn add(&mut self, path: &str) {
        if let Some(parent) = self.root.join(path).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(self.root.join(path), "new document").unwrap();
        self.r
            .reconcile(&self.id, "test", &HashSet::new(), true)
            .unwrap();
    }
    fn request(&self, path: &str, action: &str) -> ReviewRequest {
        ReviewRequest {
            project: self.id.clone(),
            paths: vec![path.into()],
            action: action.into(),
        }
    }
}
#[test]
fn approval_preview_does_not_capture_or_upload_and_apply_only_admits_selected_paths() {
    let mut f = Fixture::new();
    f.add("New.md");
    f.add("Other.docx");
    let before =
        f.r.versions(&f.r.snapshot().unwrap().documents[0].document_id)
            .unwrap()
            .len();
    let req = f.request("New.md", "approve");
    let p = review::preview(&f.r, &req).unwrap();
    assert!(!path_selection::allowed(&f.r.db, &f.id, "New.md").unwrap());
    assert_eq!(review::pending(&f.r.db).unwrap().len(), 2);
    let settings = cloud::project(&f.r.db, &f.id).unwrap();
    review::apply(&mut f.r, &req, p["token"].as_str().unwrap()).unwrap();
    assert!(path_selection::allowed(&f.r.db, &f.id, "New.md").unwrap());
    assert!(!path_selection::allowed(&f.r.db, &f.id, "Other.docx").unwrap());
    assert_eq!(review::pending(&f.r.db).unwrap().len(), 1);
    let after = cloud::project(&f.r.db, &f.id).unwrap();
    for key in ["enabled", "paused", "auto_sync", "started"] {
        assert_eq!(after[key], settings[key]);
    }
    assert_eq!(
        cloud::rows(&f.r.db, "SELECT * FROM cloud_jobs", &[])
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        fs::read_to_string(f.root.join("Existing_v1.md")).unwrap(),
        "original"
    );
    assert_eq!(before, 1);
    assert!(review::apply(&mut f.r, &req, p["token"].as_str().unwrap()).is_err());
}
#[test]
fn ignored_files_and_desktop_choices_survive_restart_without_losing_history() {
    let mut f = Fixture::new();
    f.add("Unwanted.md");
    let req = f.request("Unwanted.md", "ignore");
    let p = review::preview(&f.r, &req).unwrap();
    review::apply(&mut f.r, &req, p["token"].as_str().unwrap()).unwrap();
    review::set_preference(&f.r.db, "desktop.uploads_paused", true).unwrap();
    review::set_preference(&f.r.db, "desktop.keep_running", false).unwrap();
    f.r = Registry::open_legacy_fixture(&f.r.store.join("test.db")).unwrap();
    assert!(review::pending(&f.r.db).unwrap().is_empty());
    assert!(!path_selection::allowed(&f.r.db, &f.id, "Unwanted.md").unwrap());
    assert!(desktop::uploads_paused(&f.r.db));
    assert!(!review::preference(&f.r.db, "desktop.keep_running", true));
    assert_eq!(
        fs::read_to_string(f.root.join("Unwanted.md")).unwrap(),
        "new document"
    );
    assert_eq!(
        f.r.db
            .query_row("SELECT count(*) FROM document_versions", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}
#[test]
fn review_refuses_changed_files_stale_rules_excluded_folders_and_removed_projects() {
    let mut f = Fixture::new();
    f.add("Secret/Notes.md");
    let req = f.request("Secret/Notes.md", "approve");
    let p = review::preview(&f.r, &req).unwrap();
    fs::write(f.root.join("Secret/Notes.md"), "changed after review").unwrap();
    f.r.refresh(&f.id).unwrap();
    assert!(review::apply(&mut f.r, &req, p["token"].as_str().unwrap()).is_err());
    let p = review::preview(&f.r, &req).unwrap();
    let revision = path_selection::revision(&f.r.db, &f.id).unwrap();
    let mut rules = path_selection::rules(&f.r.db, &f.id).unwrap();
    rules.push(Rule {
        path: path_selection::normalized("Secret"),
        kind: "folder".into(),
    });
    f.r.save_path_selection(&f.id, revision, rules).unwrap();
    assert!(review::pending(&f.r.db).unwrap().is_empty());
    assert!(review::apply(&mut f.r, &req, p["token"].as_str().unwrap()).is_err());
    f.r.remove(&f.id).unwrap();
    assert!(review::preview(&f.r, &req).is_err());
}
#[test]
fn untracked_approval_does_not_enable_tracking() {
    let mut f = Fixture::new();
    f.add("New.md");
    f.r.configure_tracking(&f.id, false, false, vec![]).unwrap();
    let req = f.request("New.md", "approve");
    let p = review::preview(&f.r, &req).unwrap();
    review::apply(&mut f.r, &req, p["token"].as_str().unwrap()).unwrap();
    assert!(!f.r.snapshot().unwrap().projects[0].tracking_enabled);
}
#[test]
fn removed_pending_files_return_for_approval_and_only_tracked_files_show_missing() {
    let mut f = Fixture::new();
    review::set_preference(&f.r.db, "workflow.latest_only", true).unwrap();
    let draft = "Meeting Materials/ContextDock_Draft_v1.docx";
    let tracked = "Existing_v1.md";
    f.add(draft);
    let approve = f.request(draft, "approve");
    let ignore = f.request(draft, "ignore");
    let approval = review::preview(&f.r, &approve).unwrap();
    let ignoring = review::preview(&f.r, &ignore).unwrap();

    fs::remove_file(f.root.join(draft)).unwrap();
    // A stale selection must be rejected even before the watcher sees the move.
    assert!(review::apply(&mut f.r, &ignore, cloud::s(&ignoring, "token")).is_err());
    assert!(review::apply(&mut f.r, &approve, cloud::s(&approval, "token")).is_err());
    fs::remove_file(f.root.join(tracked)).unwrap();
    f.r.refresh_folders().unwrap();

    assert!(review::pending(&f.r.db).unwrap().is_empty());
    assert!(review::preview(&f.r, &ignore).is_err());
    assert!(f.r.preview_forget(&f.id, draft).is_err());
    let snapshot = f.r.snapshot().unwrap();
    assert_eq!(snapshot.projects[0].document_count, 1);
    assert_eq!(snapshot.documents[0].name, tracked);
    assert_eq!(snapshot.documents[0].status, "missing");
    let paths = f.r.path_selection(&f.id).unwrap();
    assert!(paths.entries.iter().all(|entry| entry.path != draft));
    assert!(paths
        .entries
        .iter()
        .any(|entry| entry.path == tracked && entry.status == "missing"));
    let target = f.root.parent().unwrap().join("Replacement");
    fs::create_dir(&target).unwrap();
    let plan = f.r.folder_plan(&f.id, target.to_str().unwrap()).unwrap();
    assert_eq!(plan.missing, vec![tracked]);

    fs::write(f.root.join(draft), "returned document").unwrap();
    f.r.refresh_folders().unwrap();
    let pending = review::pending(&f.r.db).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].path, draft);
    assert!(!path_selection::allowed(&f.r.db, &f.id, draft).unwrap());
    assert!(review::apply(&mut f.r, &ignore, cloud::s(&ignoring, "token")).is_err());
    assert!(review::preview(&f.r, &approve).is_ok());
}
#[test]
fn new_approved_family_versions_are_not_pending_but_unrelated_documents_are() {
    let mut f = Fixture::new();
    f.add("Existing_v2.md");
    assert!(review::pending(&f.r.db).unwrap().is_empty());
    f.add("Unrelated.md");
    assert_eq!(review::pending(&f.r.db).unwrap()[0].path, "Unrelated.md");
}
#[test]
fn notification_batching_watermarks_survive_restart_and_throttle_new_bursts() {
    let mut f = Fixture::new();
    let key = "approval:test";
    assert!(!review::notice_due(&f.r.db, key, "one", 1000, 30).unwrap());
    assert!(!review::notice_due(&f.r.db, key, "one,two", 1020, 30).unwrap());
    assert!(review::notice_due(&f.r.db, key, "one,two", 1030, 30).unwrap());
    review::notice_sent(&f.r.db, key, 1030).unwrap();
    f.r = Registry::open_legacy_fixture(&f.r.store.join("test.db")).unwrap();
    assert!(!review::notice_due(&f.r.db, key, "one,two", 1400, 30).unwrap());
    assert!(!review::notice_due(&f.r.db, key, "three", 1040, 30).unwrap());
    assert!(!review::notice_due(&f.r.db, key, "three", 1100, 30).unwrap());
    assert!(review::notice_due(&f.r.db, key, "three", 1330, 30).unwrap());
}
#[test]
fn schema_eleven_upgrade_preserves_registry_snapshots_and_pending_files() {
    let mut f = Fixture::new();
    f.add("New.md");
    let before = cloud::rows(&f.r.db, "SELECT * FROM document_versions", &[]).unwrap();
    let pending = review::pending(&f.r.db).unwrap().len();
    f.r.db
        .execute_batch(
            "DROP TABLE review_decisions; DROP TABLE desktop_notices; PRAGMA user_version=11;",
        )
        .unwrap();
    f.r = Registry::open_legacy_fixture(&f.r.store.join("test.db")).unwrap();
    assert_eq!(
        before,
        cloud::rows(&f.r.db, "SELECT * FROM document_versions", &[]).unwrap()
    );
    assert_eq!(review::pending(&f.r.db).unwrap().len(), pending);
    assert!(!desktop::uploads_paused(&f.r.db));
    assert!(review::preference(&f.r.db, "desktop.keep_running", true));
}
#[test]
fn notification_routes_allow_only_internal_pages_and_uuid_projects() {
    let id = "8ac018a7-3d59-4042-a228-db5785141ae1";
    assert!(desktop::parse_route(&format!("contextdock://review?project={id}")).is_some());
    assert!(desktop::parse_route("contextdock://review").is_some());
    for url in [
        "https://example.com",
        "contextdock://project",
        "contextdock://review?project=../../secret",
        "contextdock://review?project=8ac018a7-3d59-4042-a228-db5785141ae1&execute=delete",
        "contextdock://delete?project=x",
    ] {
        assert!(desktop::parse_route(url).is_none(), "{url}");
    }
}
#[test]
#[cfg(windows)]
#[ignore = "Explicit Windows startup integration test; uses only a disposable registration"]
fn windows_startup_registration_round_trip_respects_os_override() {
    use windows_registry::CURRENT_USER;
    let name = format!("ContextDock_Verification_{}", uuid::Uuid::new_v4());
    let command = "\"C:\\ContextDock Verification\\contextdock.exe\" --background";
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = crate::startup::set_for(&self.0, "", false);
            if let Ok(k) = CURRENT_USER
                .options()
                .write()
                .open(crate::startup::APPROVED)
            {
                let _ = k.remove_value(&self.0);
            }
        }
    }
    let _cleanup = Cleanup(name.clone());
    assert!(
        !crate::startup::status_for(&name, command)
            .unwrap()
            .registered
    );
    crate::startup::set_for(&name, command, true).unwrap();
    let status = crate::startup::status_for(&name, command).unwrap();
    assert!(status.registered);
    assert_eq!(status.enabled, Some(true));
    let approval = CURRENT_USER.create(crate::startup::APPROVED).unwrap();
    let disabled = [3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    approval
        .set_bytes(&name, windows_registry::Type::Bytes, &disabled)
        .unwrap();
    assert_eq!(
        crate::startup::status_for(&name, command).unwrap().enabled,
        Some(false)
    );
    crate::startup::set_for(&name, command, true).unwrap();
    assert_eq!(&*approval.get_value(&name).unwrap(), &disabled);
    crate::startup::set_for(&name, command, false).unwrap();
    assert!(
        !crate::startup::status_for(&name, command)
            .unwrap()
            .registered
    );
}
#[test]
#[cfg(windows)]
#[ignore = "Explicit native tray smoke test; opens only a blank fixture window"]
fn windows_tray_hidden_tracking_reopen_and_guarded_exit() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    use tauri::{Listener, Manager};
    fn memory_level(window: &tauri::WebviewWindow) -> i32 {
        let (send, receive) = std::sync::mpsc::channel();
        window
            .with_webview(move |view| {
                use webview2_com::Microsoft::Web::WebView2::Win32::{
                    ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
                };
                use windows::core::Interface;
                let value = (|| -> windows::core::Result<i32> {
                    unsafe {
                        let core = view
                            .controller()
                            .CoreWebView2()?
                            .cast::<ICoreWebView2_19>()?;
                        let mut level = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(0);
                        core.MemoryUsageTargetLevel(&mut level)?;
                        Ok(level.0)
                    }
                })();
                let _ = send.send(value.map_err(|error| error.to_string()));
            })
            .unwrap();
        receive
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .unwrap()
    }
    let f = Fixture::new();
    review::set_preference(&f.r.db, "workflow.latest_only", true).unwrap();
    let root = f.root.clone();
    let db = f.r.store.join("test.db");
    let shared = Arc::new(Mutex::new(f.r));
    let for_setup = shared.clone();
    let mut context = tauri::generate_context!();
    context.set_default_window_icon(Some(tauri::image::Image::new_owned(
        vec![90, 130, 220, 255],
        1,
        1,
    )));
    context.config_mut().identifier = "com.contextdock.verification".into();
    context.config_mut().app.windows[0].title = "ContextDock verification (disposable)".into();
    context.config_mut().app.windows[0].url =
        tauri::WebviewUrl::External("about:blank".parse().unwrap());
    let app = tauri::Builder::default()
        .any_thread()
        .on_window_event(desktop::window_event)
        .setup(move |app| {
            app.manage(crate::Store(for_setup.clone()));
            app.manage(crate::drive_commands::DriveRuntime::default());
            app.manage(crate::drive_publication_commands::Publisher::start(
                db.clone(),
                app.handle().clone(),
            )?);
            app.manage(crate::cloud_commands::CloudRuntime::dormant(db.clone())?);
            app.manage(crate::monitor::Monitor::start(for_setup.clone(), |_| {})?);
            app.manage(desktop::start(app.handle(), db.clone())?);
            desktop::tray(app.handle())?;
            Ok(())
        })
        .build(context)
        .unwrap();
    let handle = app.handle().clone();
    let controller = std::thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for _ in 0..100 {
                if handle.get_webview_window("main").is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let w = handle
                .get_webview_window("main")
                .expect("Fixture window was not created");
            assert!(!w.is_visible().unwrap());
            desktop::launch(&handle, &["verification".into(), "--background".into()]);
            assert!(!w.is_visible().unwrap());
            assert_eq!(
                memory_level(&w),
                1,
                "Hidden startup must request low WebView2 memory use."
            );
            desktop::launch(&handle, &["verification".into()]);
            assert!(w.is_visible().unwrap());
            assert_eq!(memory_level(&w), 0);
            desktop::launch(&handle, &["verification".into(), "--background".into()]);
            assert_eq!(
                memory_level(&w),
                0,
                "A duplicate background launch must leave a visible app's normal policy intact."
            );
            desktop::desktop_ready(handle.clone()).unwrap();
            let closes = Arc::new(AtomicUsize::new(0));
            let counter = closes.clone();
            let listener = handle.listen("desktop-close", move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
            });
            w.close().unwrap();
            for _ in 0..100 {
                if closes.load(Ordering::Relaxed) > 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert_eq!(closes.load(Ordering::Relaxed), 1);
            assert!(w.is_visible().unwrap());
            handle.unlisten(listener);
            tauri::async_runtime::block_on(desktop::desktop_complete(
                handle.state::<crate::Store>(),
                handle.clone(),
                "close".into(),
            ))
            .unwrap();
            assert!(!w.is_visible().unwrap());
            assert_eq!(memory_level(&w), 1);
            fs::write(root.join("Existing_v1.md"), "edited while hidden").unwrap();
            fs::write(root.join("Brand_New.md"), "requires review").unwrap();
            let mut observed = false;
            for _ in 0..100 {
                std::thread::sleep(std::time::Duration::from_millis(100));
                let r = shared.lock().unwrap();
                let count: i64 =
                    r.db.query_row("SELECT count(*) FROM document_versions", [], |r| r.get(0))
                        .unwrap();
                if count >= 2
                    && review::pending(&r.db)
                        .unwrap()
                        .iter()
                        .any(|f| f.path == "Brand_New.md")
                {
                    observed = true;
                    break;
                }
            }
            assert!(
                observed,
                "hidden native workers did not reconcile fixture files"
            );
            let id = shared.lock().unwrap().snapshot().unwrap().projects[0]
                .id
                .clone();
            desktop::navigate(&handle, serde_json::json!({"page":"review","project":id}));
            assert!(w.is_visible().unwrap());
            assert_eq!(memory_level(&w), 0);
            assert_eq!(
                desktop::desktop_route(handle.clone()).unwrap()["page"],
                "review"
            );
            tauri::async_runtime::block_on(desktop::desktop_complete(
                handle.state::<crate::Store>(),
                handle.clone(),
                "exit".into(),
            ))
            .unwrap();
        }));
        if outcome.is_err() {
            handle.exit(1);
        }
        outcome
    });
    let code = app.run_return(|_, _| {});
    assert_eq!(code, 0);
    controller.join().unwrap().unwrap();
}

#[test]
fn shared_drive_folder_alert_is_one_durable_batch_and_rearms_after_recovery() {
    let mut f = Fixture::new();
    let projects = (0..4).map(|i| serde_json::json!({"id":format!("00000000-0000-4000-8000-{i:012}"),"name":format!("Project {i}"),"folder_state":"needs_reassignment"})).collect::<Vec<_>>();
    assert!(
        !desktop::folder_notice(&f.r.db, &projects[..1], 1000)
            .unwrap()
            .unwrap()
            .0
    );
    assert!(
        !desktop::folder_notice(&f.r.db, &projects, 1002)
            .unwrap()
            .unwrap()
            .0
    );
    let (due, title, body, route) = desktop::folder_notice(&f.r.db, &projects, 1030)
        .unwrap()
        .unwrap();
    assert!(due);
    assert_eq!(title, "4 project folders unavailable");
    for i in 0..4 {
        assert!(body.contains(&format!("Project {i}")));
    }
    assert!(desktop::parse_route(&route).is_some());
    review::notice_sent(&f.r.db, "problem:unavailable-folders", 1030).unwrap();
    f.r = Registry::open_legacy_fixture(&f.r.store.join("test.db")).unwrap();
    let mut reversed = projects.clone();
    reversed.reverse();
    assert!(
        !desktop::folder_notice(&f.r.db, &reversed, 1400)
            .unwrap()
            .unwrap()
            .0
    );
    assert!(desktop::folder_notice(&f.r.db, &[], 1401)
        .unwrap()
        .is_none());
    assert!(
        !desktop::folder_notice(&f.r.db, &projects, 1500)
            .unwrap()
            .unwrap()
            .0
    );
    assert!(
        desktop::folder_notice(&f.r.db, &projects, 1530)
            .unwrap()
            .unwrap()
            .0
    );
}

#[test]
fn editor_waits_stay_visible_without_muting_independent_problem_notifications() {
    let f = Fixture::new();
    let lock = "Filesystem operation could not complete: The process cannot access the file because it is being used by another process. (os error 32)".to_string();
    f.r.set_tracking_error(&f.id, &[lock.clone(), lock.clone()])
        .unwrap();
    let tracking: String =
        f.r.db
            .query_row(
                "SELECT tracking_error FROM projects WHERE id=?1",
                [&f.id],
                |r| r.get(0),
            )
            .unwrap();
    assert_eq!(tracking, crate::tracking::EDITOR_WAIT);
    let wait =
        serde_json::json!({"tracking_error":tracking,"cloud_error":cloud::SOURCE_BUSY,"failed":0});
    assert!(desktop::problem_signature(&wait).is_none());
    assert_eq!(
        wait["cloud_error"],
        cloud::SOURCE_BUSY,
        "the in-app status is preserved"
    );
    for (field, value) in [
        ("scan_error", serde_json::json!("Folder cannot be read")),
        ("cloud_error", serde_json::json!(cloud::SOURCE_MISSING)),
        (
            "cloud_error",
            serde_json::json!("OpenAI authentication failed"),
        ),
        ("failed", serde_json::json!(1)),
    ] {
        let mut independent = wait.clone();
        independent[field] = value;
        assert!(desktop::problem_signature(&independent).is_some());
    }
    f.r.set_tracking_error(&f.id, &[lock, "Snapshot integrity conflict".into()])
        .unwrap();
    let mixed: String =
        f.r.db
            .query_row(
                "SELECT tracking_error FROM projects WHERE id=?1",
                [&f.id],
                |r| r.get(0),
            )
            .unwrap();
    assert!(desktop::problem_signature(
        &serde_json::json!({"tracking_error":mixed,"cloud_error":cloud::SOURCE_BUSY,"failed":0})
    )
    .is_some());
    f.r.set_tracking_error(
        &f.id,
        &["Filesystem operation could not complete: Access is denied. (os error 5)".into()],
    )
    .unwrap();
    let permission: String =
        f.r.db
            .query_row(
                "SELECT tracking_error FROM projects WHERE id=?1",
                [&f.id],
                |r| r.get(0),
            )
            .unwrap();
    assert!(desktop::problem_signature(
        &serde_json::json!({"tracking_error":permission,"failed":0})
    )
    .is_some());
    assert!(!crate::storage::temporary_editor_read(
        "Filesystem operation could not complete: Access is denied. (os error 5)"
    ));
    f.r.set_tracking_error(&f.id, &[]).unwrap();
    assert!(f
        .r
        .db
        .query_row(
            "SELECT tracking_error FROM projects WHERE id=?1",
            [&f.id],
            |r| r.get::<_, Option<String>>(0)
        )
        .unwrap()
        .is_none());
}
