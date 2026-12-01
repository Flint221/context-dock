//! Native lifecycle and notifications remain active when the WebView is hidden.
use crate::{
    cloud,
    notifications::{self, Delivery, Queue},
    registry::{error, Result},
    review, Store,
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager,
};

pub struct Runtime {
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
    route: Mutex<Option<Value>>,
    pub tray_ready: AtomicBool,
    pub error: Arc<Mutex<Option<String>>>,
    notification_error: Arc<Mutex<Option<String>>>,
    retry_notifications: AtomicBool,
    ready: AtomicBool,
    pending_close: Mutex<Option<String>>,
}
impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Explicit Exit joins off the UI thread. OS shutdown cannot wait on
        // window queries whose event loop is already exiting.
    }
}
pub fn uploads_paused(db: &rusqlite::Connection) -> bool {
    uploads_paused_for_power(db, battery_saver_active())
}
pub(crate) fn uploads_paused_for_power(db: &rusqlite::Connection, saver: bool) -> bool {
    review::preference(db, "desktop.uploads_paused", false)
        || (saver && review::preference(db, "desktop.pause_on_battery_saver", true))
}
pub fn battery_saver_active() -> bool {
    #[cfg(all(windows, not(test)))]
    {
        crate::power::saving_energy()
    }
    #[cfg(any(not(windows), test))]
    {
        false
    }
}
pub fn parse_route(url: &str) -> Option<Value> {
    let route = url.strip_prefix("contextdock://")?;
    let (page, query) = route.split_once('?').unwrap_or((route, ""));
    let page = page.trim_end_matches('/');
    if !["review", "project"].contains(&page) {
        return None;
    }
    let project = if query.is_empty() {
        None
    } else {
        Some(query.strip_prefix("project=")?)
    };
    if let Some(id) = project {
        uuid::Uuid::parse_str(id).ok()?;
    }
    if page == "project" && project.is_none() {
        return None;
    }
    Some(json!({"page":page,"project":project}))
}
pub fn show(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        webview_memory(&w, false);
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}
pub fn webview_memory(window: &tauri::WebviewWindow, low: bool) {
    #[cfg(windows)]
    let _ = window.with_webview(move |view| {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
        };
        use windows::core::Interface;
        // Best effort on older WebView2 runtimes. Native monitoring and Drive
        // publication continue while the hidden renderer conserves memory.
        unsafe {
            if let Ok(core) = view
                .controller()
                .CoreWebView2()
                .and_then(|core| core.cast::<ICoreWebView2_19>())
            {
                let _ = core.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL(
                    i32::from(low),
                ));
            }
        }
    });
    #[cfg(not(windows))]
    let _ = (window, low);
}
pub fn navigate(app: &tauri::AppHandle, route: Value) {
    if let Some(r) = app.try_state::<Runtime>() {
        if let Ok(mut pending) = r.route.lock() {
            *pending = Some(route.clone());
        }
        if r.ready.load(Ordering::Relaxed) {
            let _ = app.emit("desktop-route", route);
        }
    }
    show(app);
}
pub fn launch(app: &tauri::AppHandle, args: &[String]) {
    if let Some(route) = args.iter().find_map(|a| parse_route(a)) {
        navigate(app, route);
    } else if !args.iter().any(|a| a == "--background") {
        show(app);
    } else if let Some(window) = app.get_webview_window("main") {
        if !window.is_visible().unwrap_or(true) {
            webview_memory(&window, true);
        }
    }
}
pub fn window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
        api.prevent_close();
        request_close(window.app_handle(), "close");
    }
    if matches!(
        event,
        tauri::WindowEvent::Focused(true) | tauri::WindowEvent::Resized(_)
    ) {
        if let Some(webview) = window.app_handle().get_webview_window(window.label()) {
            let low =
                window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(true);
            webview_memory(&webview, low);
        }
    }
    if matches!(event, tauri::WindowEvent::Focused(true)) {
        let _ = window.app_handle().emit("desktop-changed", ());
    }
}
pub fn request_close(app: &tauri::AppHandle, action: &str) {
    if app
        .try_state::<Runtime>()
        .is_some_and(|r| r.stop.load(Ordering::Relaxed))
    {
        return;
    }
    show(app);
    if let Some(runtime) = app.try_state::<Runtime>() {
        if !runtime.ready.load(Ordering::Relaxed) {
            if let Ok(mut pending) = runtime.pending_close.lock() {
                *pending = Some(action.into());
            }
            return;
        }
    }
    let _ = app.emit("desktop-close", action);
}
#[cfg(target_os = "macos")]
pub fn install_mac_menu(app: &tauri::AppHandle) -> tauri::Result<()> {
    let menu = Menu::default(app)?;
    let items = menu.items()?;
    let application_menu = items
        .first()
        .and_then(|item| item.as_submenu())
        .expect("Tauri's default macOS menu starts with the application menu");
    // The default Quit item terminates through AppKit and bypasses the draft
    // guard. Keep the system menus and route this item's shortcut ourselves.
    let quit_index = application_menu.items()?.len() - 1;
    application_menu.remove_at(quit_index)?;
    application_menu.append(&MenuItem::with_id(
        app,
        "contextdock-quit",
        "Quit ContextDock",
        true,
        Some("Cmd+Q"),
    )?)?;
    app.set_menu(menu)?;
    app.on_menu_event(|app, event| {
        if event.id.as_ref() == "contextdock-quit" {
            request_close(app, "exit");
        }
    });
    Ok(())
}
pub fn start(app: &tauri::AppHandle, path: PathBuf) -> std::io::Result<Runtime> {
    let stop = Arc::new(AtomicBool::new(false));
    let error = Arc::new(Mutex::new(None));
    let notification_error = Arc::new(Mutex::new(None));
    let worker_notification_error = notification_error.clone();
    let (worker_stop, worker_error, handle) = (stop.clone(), error.clone(), app.clone());
    let worker = thread::Builder::new()
        .name("contextdock-desktop".into())
        .spawn(move || {
            let Ok(db) = cloud::connect(&path) else {
                return;
            };
            let mut old_pending = String::new();
            let mut notifications = Queue::default();
            while !worker_stop.load(Ordering::Relaxed) {
                if handle
                    .try_state::<Runtime>()
                    .is_some_and(|r| r.retry_notifications.swap(false, Ordering::Relaxed))
                {
                    notifications = Queue::default();
                }
                let result = background_tick(&db, &handle, &mut old_pending, &mut notifications);
                if let Err(e) = result {
                    if let Ok(mut slot) = worker_error.lock() {
                        *slot = Some(e);
                    }
                }
                if let Ok(mut slot) = worker_notification_error.lock() {
                    let current = notifications.error();
                    if *slot != current {
                        *slot = current;
                        let _ = handle.emit("desktop-changed", ());
                    }
                }
                thread::park_timeout(std::time::Duration::from_secs(2));
            }
        })?;
    Ok(Runtime {
        stop,
        worker: Mutex::new(Some(worker)),
        route: Mutex::new(None),
        tray_ready: AtomicBool::new(false),
        error,
        notification_error,
        retry_notifications: AtomicBool::new(false),
        ready: AtomicBool::new(false),
        pending_close: Mutex::new(None),
    })
}
pub fn tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open ContextDock", true, None::<&str>)?;
    let pending = MenuItem::with_id(app, "review", "Pending approvals (0)", true, None::<&str>)?;
    let paused = {
        let state = app.state::<Store>();
        let r = state
            .0
            .lock()
            .map_err(|_| tauri::Error::AssetNotFound("Registry unavailable".into()))?;
        uploads_paused(&r.db)
    };
    let pause = MenuItem::with_id(
        app,
        "pause",
        if paused {
            "Resume uploads"
        } else {
            "Pause uploads"
        },
        true,
        None::<&str>,
    )?;
    let settings = MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?;
    let quit_label = if crate::LOCAL_ONLY {
        "Quit ContextDock"
    } else {
        "Exit ContextDock"
    };
    let exit = MenuItem::with_id(app, "exit", quit_label, true, None::<&str>)?;
    let menu = if crate::LOCAL_ONLY {
        Menu::with_items(app, &[&open, &pending, &settings, &exit])?
    } else {
        Menu::with_items(app, &[&open, &pending, &pause, &settings, &exit])?
    };
    let mut builder = TrayIconBuilder::with_id("contextdock")
        .tooltip("ContextDock · Running in background")
        .menu(&menu)
        .show_menu_on_left_click(crate::LOCAL_ONLY)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show(app),
            "review" => navigate(app, json!({"page":"review","project":null})),
            "settings" => navigate(app, json!({"page":"settings","project":null})),
            "exit" => request_close(app, "exit"),
            "pause" => {
                let store = app.state::<Store>().inner().clone();
                let app = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let result = (|| {
                        let r = store
                            .0
                            .lock()
                            .map_err(|_| "Registry unavailable".to_string())?;
                        review::set_preference(
                            &r.db,
                            "desktop.uploads_paused",
                            !uploads_paused(&r.db),
                        )
                    })();
                    if let Err(e) = result {
                        if let Ok(mut slot) = app.state::<Runtime>().error.lock() {
                            *slot = Some(e);
                        }
                        show(&app);
                    }
                    let _ = app.emit("desktop-changed", ());
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|icon, event| {
            if !crate::LOCAL_ONLY
                && matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                )
            {
                show(icon.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    app.manage(TrayItems { pending, pause });
    app.state::<Runtime>()
        .tray_ready
        .store(true, Ordering::Relaxed);
    Ok(())
}
struct TrayItems {
    pending: MenuItem<tauri::Wry>,
    pause: MenuItem<tauri::Wry>,
}
fn foreground(app: &tauri::AppHandle) -> bool {
    app.get_webview_window("main").is_some_and(|w| {
        w.is_visible().unwrap_or(false)
            && !w.is_minimized().unwrap_or(true)
            && w.is_focused().unwrap_or(false)
    })
}
const FOLDER_NOTICE: &str = "problem:unavailable-folders";
pub(crate) fn folder_notice(
    db: &rusqlite::Connection,
    projects: &[Value],
    now: i64,
) -> Result<Option<(bool, String, String, String)>> {
    let mut unavailable = projects
        .iter()
        .filter(|p| {
            !cloud::s(p, "folder_state").is_empty() && cloud::s(p, "folder_state") != "ready"
        })
        .collect::<Vec<_>>();
    unavailable.sort_by_key(|p| cloud::s(p, "id"));
    if unavailable.is_empty() {
        db.execute("DELETE FROM desktop_notices WHERE key=?1", [FOLDER_NOTICE])
            .map_err(error)?;
        return Ok(None);
    }
    let signature = unavailable
        .iter()
        .map(|p| cloud::s(p, "id"))
        .collect::<Vec<_>>()
        .join("\n");
    let due = review::notice_due(db, FOLDER_NOTICE, &signature, now, 30)?;
    let names = unavailable
        .iter()
        .map(|p| cloud::s(p, "name"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Some((due,
        format!("{} project folder{} unavailable", unavailable.len(), if unavailable.len()==1 {""} else {"s"}),
        format!("{names}. Reconnect the drive or open ContextDock to check the saved folders. Local history is retained."),
        format!("contextdock://project?project={}", cloud::s(unavailable[0], "id")))))
}
/// In-app editor waits stay visible, but are not actionable desktop alerts.
/// Independent scan, tracking, cloud and upload failures retain their alerts.
pub(crate) fn problem_signature(project: &Value) -> Option<String> {
    let tracking = cloud::s(project, "tracking_error");
    let tracking = if tracking == crate::tracking::EDITOR_WAIT {
        ""
    } else {
        tracking
    };
    let remote = cloud::s(project, "cloud_error");
    let remote = if remote == cloud::SOURCE_BUSY {
        ""
    } else {
        remote
    };
    let signature = format!(
        "{}|{}|{}|{}",
        cloud::s(project, "scan_error"),
        tracking,
        remote,
        cloud::n(project, "failed")
    );
    (signature != "|||0").then_some(signature)
}
pub(crate) fn project_problems(db: &rusqlite::Connection) -> Result<Vec<Value>> {
    if !crate::latest_tracking::enabled(db) {
        return cloud::rows(db,"SELECT p.id,p.name,p.folder_state,p.scan_error,p.tracking_error,c.error cloud_error,c.status cloud_status,(SELECT count(*) FROM cloud_jobs j WHERE j.project_id=p.id AND j.desired=1 AND j.state IN ('failed','uncertain') AND (j.error IS NULL OR instr(j.error,?1)=0)) failed FROM projects p LEFT JOIN cloud_projects c ON c.project_id=p.id WHERE p.removed_at IS NULL",&[&cloud::SOURCE_BUSY]);
    }
    let mut projects=cloud::rows(db,"SELECT p.id,p.name,p.folder_state,p.scan_error,p.tracking_error,dp.enabled drive_enabled,dp.error drive_error,ds.blocked drive_blocked,COALESCE((SELECT error FROM drive_cleanup WHERE project_id=p.id),(SELECT COALESCE(error,'An older-file safety move has not finished.') FROM drive_recycle WHERE project_id=p.id AND state IN ('prepared','quarantined','bin_pending','attention') LIMIT 1)) cleanup_error FROM projects p LEFT JOIN drive_projects dp ON dp.project_id=p.id LEFT JOIN drive_schedule ds ON ds.project_id=p.id WHERE p.removed_at IS NULL",&[])?;
    for project in &mut projects {
        let id = cloud::s(project, "id");
        let enabled = cloud::n(project, "drive_enabled") == 1;
        let failed = if enabled {
            let blocked = crate::path_selection::blocked_documents(db, id)?;
            cloud::rows(db,"SELECT dd.document_id FROM drive_documents dd JOIN documents d ON d.id=dd.document_id WHERE dd.project_id=?1 AND dd.state IN ('offline','needs_attention') AND d.tracking_state='tracked' AND d.merged_into IS NULL",&[&id])?.into_iter().filter(|d|!blocked.contains(cloud::s(d,"document_id"))).count()
        } else {
            0
        };
        let remote = if enabled && (failed > 0 || !cloud::s(project, "drive_blocked").is_empty()) {
            cloud::s(project, "drive_error")
        } else {
            ""
        };
        let errors = [remote, cloud::s(project, "cleanup_error")]
            .into_iter()
            .filter(|e| !e.is_empty())
            .collect::<Vec<_>>()
            .join(" | ");
        project["cloud_error"] = json!(errors);
        project["failed"] = json!(failed);
    }
    Ok(projects)
}
fn background_tick(
    db: &rusqlite::Connection,
    app: &tauri::AppHandle,
    old: &mut String,
    notifications: &mut Queue,
) -> Result<()> {
    let entries = review::pending(db)?;
    let total = entries.len();
    let paused = !crate::LOCAL_ONLY && uploads_paused(db);
    let signature = serde_json::to_string(&json!([entries, paused, battery_saver_active()]))
        .map_err(|e| e.to_string())?;
    if signature != *old {
        *old = signature;
        let _ = app.emit("desktop-changed", ());
    }
    if let Some(items) = app.try_state::<TrayItems>() {
        let _ = items
            .pending
            .set_text(format!("Pending approvals ({total})"));
        if !crate::LOCAL_ONLY {
            let _ = items.pause.set_text(if paused {
                "Resume uploads"
            } else {
                "Pause uploads"
            });
        }
    }
    let projects = project_problems(db)?;
    let problems = projects
        .iter()
        .filter(|p| problem_signature(p).is_some())
        .count();
    if let Some(icon) = app.tray_by_id("contextdock") {
        let _ = icon.set_tooltip(Some(format!(
            "ContextDock · {total} pending · {problems} problems{}",
            if paused { " · Uploads paused" } else { "" }
        )));
    }
    if crate::LOCAL_ONLY {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp();
    let active = foreground(app);
    let mut notice_keys = std::collections::HashSet::new();
    if let Some((due, title, body, route)) = folder_notice(db, &projects, now)? {
        let enabled = review::preference(db, "desktop.problem_notifications", true);
        if enabled {
            notice_keys.insert(FOLDER_NOTICE.to_string());
        }
        if due
            && !active
            && enabled
            && notifications.attempt(FOLDER_NOTICE, now, || {
                notifications::send(app, &title, &body, &route, FOLDER_NOTICE)
            })
        {
            review::notice_sent(db, FOLDER_NOTICE, now)?;
        }
    }
    for p in projects {
        let id = cloud::s(&p, "id");
        let files = entries
            .iter()
            .filter(|e| e.project_id == id)
            .collect::<Vec<_>>();
        let key = format!("approval:{id}");
        if files.is_empty() {
            db.execute("DELETE FROM desktop_notices WHERE key=?1", [&key])
                .map_err(error)?;
        } else {
            let signature = files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let due = review::notice_due(db, &key, &signature, now, 30)?;
            let enabled = review::preference(db, "desktop.approval_notifications", true);
            if enabled {
                notice_keys.insert(key.clone());
            }
            if due
                && !active
                && enabled
                && notifications.attempt(&key, now, || {
                    notifications::send(
                        app,
                        &format!("{}: files need approval", cloud::s(&p, "name")),
                        &format!(
                            "{} new files are waiting. Open ContextDock to review them.",
                            files.len()
                        ),
                        &format!("contextdock://review?project={id}"),
                        &key,
                    )
                })
            {
                review::notice_sent(db, &key, now)?;
            }
        }
        let key = format!("problem:{id}");
        if !cloud::s(&p, "folder_state").is_empty() && cloud::s(&p, "folder_state") != "ready" {
            // A single debounced notification covers shared-drive failures.
            db.execute("DELETE FROM desktop_notices WHERE key=?1", [&key])
                .map_err(error)?;
            continue;
        }
        if let Some(signature) = problem_signature(&p) {
            let due = review::notice_due(db, &key, &signature, now, 30)?;
            let enabled = review::preference(db, "desktop.problem_notifications", true);
            if enabled {
                notice_keys.insert(key.clone());
            }
            if due
                && !active
                && enabled
                && notifications.attempt(&key, now, || {
                    notifications::send(
                        app,
                        &format!("{} needs attention", cloud::s(&p, "name")),
                        "Open ContextDock to review a tracking, folder or cloud problem.",
                        &format!("contextdock://project?project={id}"),
                        &key,
                    )
                })
            {
                review::notice_sent(db, &key, now)?;
            }
        } else {
            // Also retire a previously queued error when only an editor wait
            // remains, so it cannot be delivered later while Word is open.
            db.execute("DELETE FROM desktop_notices WHERE key=?1", [&key])
                .map_err(error)?;
        }
    }
    notifications.retain(&notice_keys);
    Ok(())
}
#[tauri::command]
pub async fn desktop_test_notification(app: tauri::AppHandle) -> Result<String> {
    if crate::LOCAL_ONLY {
        return Err("Desktop notifications are unavailable in this Mac build.".into());
    }
    let handle = app.clone();
    let delivery = tauri::async_runtime::spawn_blocking(move || {
        notifications::send(
            &handle,
            "ContextDock notifications are ready",
            "This is a test. Click to open Pending approvals. No files were uploaded or approved.",
            "contextdock://review",
            "test",
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    if delivery == Delivery::Disabled {
        return Err("Windows notifications are disabled. Enable ContextDock in Windows Settings > System > Notifications, then try again.".into());
    }
    let runtime = app.state::<Runtime>();
    if let Ok(mut error) = runtime.notification_error.lock() {
        *error = None;
    }
    runtime.retry_notifications.store(true, Ordering::Relaxed);
    let _ = app.emit("desktop-changed", ());
    Ok("Test notification submitted to Windows. Check the banner or Notification Center (Windows + N); Do not disturb may hide the banner.".into())
}
#[tauri::command]
pub async fn desktop_read(state: tauri::State<'_, Store>, app: tauri::AppHandle) -> Result<Value> {
    let startup = crate::startup::status()?;
    let native_error = app
        .state::<Runtime>()
        .error
        .lock()
        .ok()
        .and_then(|e| e.clone());
    let notification_error = app
        .state::<Runtime>()
        .notification_error
        .lock()
        .ok()
        .and_then(|e| e.clone());
    let native_error = native_error.or(notification_error);
    crate::work(state.inner().clone(), move |r| {
        Ok(json!({
            "keepRunning": review::preference(&r.db, "desktop.keep_running", true),
            "approvalNotifications": review::preference(&r.db, "desktop.approval_notifications", true),
            "problemNotifications": review::preference(&r.db, "desktop.problem_notifications", true),
            "uploadsPaused": !crate::LOCAL_ONLY && uploads_paused(&r.db),
            "uploadsManuallyPaused": review::preference(&r.db, "desktop.uploads_paused", false),
            "pauseOnBatterySaver": review::preference(&r.db, "desktop.pause_on_battery_saver", true),
            "batterySaverActive": battery_saver_active(),
            "startupRegistered": startup.registered,
            "startupEnabled": startup.enabled,
            "pending": review::pending(&r.db)?.len(),
            "error": native_error
        }))
    }).await
}
#[tauri::command]
pub async fn desktop_setting(
    state: tauri::State<'_, Store>,
    app: tauri::AppHandle,
    key: String,
    value: bool,
) -> Result<()> {
    if crate::LOCAL_ONLY && key != "keepRunning" {
        return Err("This background setting is unavailable in the Mac build.".into());
    }
    if key == "startup" {
        crate::startup::set(value)?;
    } else {
        let key = match key.as_str() {
            "keepRunning" => "desktop.keep_running",
            "approvalNotifications" => "desktop.approval_notifications",
            "problemNotifications" => "desktop.problem_notifications",
            "uploadsPaused" => "desktop.uploads_paused",
            "pauseOnBatterySaver" => "desktop.pause_on_battery_saver",
            _ => return Err("Unknown desktop setting.".into()),
        }
        .to_string();
        crate::work(state.inner().clone(), move |r| {
            review::set_preference(&r.db, &key, value)
        })
        .await?;
    }
    let _ = app.emit("desktop-changed", ());
    Ok(())
}
#[tauri::command]
pub fn desktop_ready(app: tauri::AppHandle) -> Result<()> {
    let runtime = app.state::<Runtime>();
    runtime.ready.store(true, Ordering::Relaxed);
    if let Some(action) = runtime.pending_close.lock().ok().and_then(|mut p| p.take()) {
        let _ = app.emit("desktop-close", action);
    }
    Ok(())
}
#[tauri::command]
pub fn desktop_route(app: tauri::AppHandle) -> Option<Value> {
    app.state::<Runtime>()
        .route
        .lock()
        .ok()
        .and_then(|mut r| r.take())
}
#[tauri::command]
pub async fn desktop_complete(
    state: tauri::State<'_, Store>,
    app: tauri::AppHandle,
    action: String,
) -> Result<()> {
    if !["close", "exit"].contains(&action.as_str()) {
        return Err("Invalid close action.".into());
    }
    let keep = if action == "exit" {
        false
    } else {
        crate::work(state.inner().clone(), |r| {
            Ok(review::preference(&r.db, "desktop.keep_running", true))
        })
        .await
        .unwrap_or(true)
    };
    if action == "close" && keep && app.state::<Runtime>().tray_ready.load(Ordering::Relaxed) {
        let window = app.get_webview_window("main").ok_or("Window unavailable")?;
        window.hide().map_err(|e| e.to_string())?;
        webview_memory(&window, true);
    } else {
        app.state::<crate::monitor::Monitor>().request_stop();
        app.state::<crate::drive_commands::DriveRuntime>()
            .cancel_pending();
        let drive = app.state::<crate::drive_publication_commands::Publisher>();
        drive.request_stop();
        let drive_gate = drive.gate.clone();
        let runtime = app.state::<crate::cloud_commands::CloudRuntime>();
        runtime.request_stop();
        let gate = runtime.gate.clone();
        let store = state.inner().clone();
        let desktop = app.state::<Runtime>();
        desktop.stop.store(true, Ordering::Relaxed);
        let worker = desktop
            .worker
            .lock()
            .map_err(|_| "Desktop worker unavailable")?
            .take();
        if let Some(worker) = &worker {
            worker.thread().unpark();
        }
        let _ = app.emit("desktop-stopping", ());
        // Wait off the event thread for the current journaled HTTP/local operation.
        // A stop guard prevents the worker from sending any subsequent request.
        tauri::async_runtime::spawn_blocking(move || {
            let _gate = gate.lock().unwrap_or_else(|e| e.into_inner());
            let _drive_gate = drive_gate.lock().unwrap_or_else(|e| e.into_inner());
            let _registry = store.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(worker) = worker {
                let _ = worker.join();
            }
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| e.to_string())??;
        app.exit(0);
    }
    Ok(())
}
#[tauri::command]
pub async fn pending_read(
    state: tauri::State<'_, Store>,
    app: tauri::AppHandle,
    refresh: Option<bool>,
) -> Result<Vec<review::PendingFile>> {
    let refresh = refresh.unwrap_or(false);
    let files = crate::work(state.inner().clone(), move |r| {
        if refresh {
            r.refresh_folders()?;
        }
        review::pending(&r.db)
    })
    .await?;
    if refresh {
        let _ = app.emit("desktop-changed", ());
    }
    Ok(files)
}
#[tauri::command]
pub async fn pending_preview(
    state: tauri::State<'_, Store>,
    request: review::ReviewRequest,
) -> Result<Value> {
    crate::work(state.inner().clone(), move |r| review::preview(r, &request)).await
}
#[tauri::command]
pub async fn pending_apply(
    state: tauri::State<'_, Store>,
    runtime: tauri::State<'_, crate::cloud_commands::CloudRuntime>,
    app: tauri::AppHandle,
    request: review::ReviewRequest,
    token: String,
) -> Result<()> {
    let store = state.inner().clone();
    let gate = runtime.gate.clone();
    let project = request.project.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _gate = gate.lock().map_err(|_| "Cloud worker unavailable")?;
        let mut r = store.0.lock().map_err(|_| "Registry unavailable")?;
        review::apply(&mut r, &request, &token)
    })
    .await
    .map_err(|e| e.to_string())??;
    let _ = app.emit("registry-changed", &project);
    let _ = app.emit("cloud-changed", &project);
    let _ = app.emit("desktop-changed", ());
    Ok(())
}
