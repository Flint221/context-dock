//! Optional, journaled local cleanup after fresh remote and local verification.
use crate::{
    cloud,
    drive_api::DriveApi,
    drive_publish as publication, models,
    recycle_bin::{Bin, Volume},
    registry::{error, Registry},
    storage,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
type Result<T> = std::result::Result<T, String>;

pub fn configure(db: &Connection, project: &str, value: bool) -> Result<()> {
    let tx = db.unchecked_transaction().map_err(error)?;
    let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM drive_projects WHERE project_id=?1 AND (?2=0 OR enabled=1))",params![project,value],|r|r.get(0)).map_err(error)?;
    if !exists {
        return Err("Enable Drive publication before choosing automatic recycling.".into());
    }
    #[cfg(target_os = "macos")]
    if value && !opted_in(&tx, project)? {
        // A failed attempt already rolled back to the original path. A new
        // opt-in permits rechecking it once, without retrying completed moves.
        tx.execute(
            "UPDATE drive_recycle SET state='retry_ready' WHERE project_id=?1 AND state='restored'
             AND error IS NOT NULL AND file_identity LIKE 'macos:%'",
            [project],
        )
        .map_err(error)?;
    }
    tx.execute("UPDATE drive_projects SET recycle=?2,requested=CASE WHEN ?2 THEN 1 ELSE requested END WHERE project_id=?1",params![project,value]).map_err(error)?;
    tx.execute("INSERT INTO drive_cleanup(project_id,error) VALUES(?1,NULL) ON CONFLICT(project_id) DO UPDATE SET error=NULL",[project]).map_err(error)?;
    if value {
        tx.execute(
            "UPDATE drive_documents SET state='queued' WHERE project_id=?1 AND state='synced'",
            [project],
        )
        .map_err(error)?;
        tx.execute(
            "UPDATE drive_schedule SET observed_signature=NULL,settle_until=0 WHERE project_id=?1",
            [project],
        )
        .map_err(error)?;
    }
    let saved: bool = tx
        .query_row(
            "SELECT recycle FROM drive_projects WHERE project_id=?1",
            [project],
            |r| r.get(0),
        )
        .map_err(error)?;
    if saved != value {
        return Err("The recycling preference did not save.".into());
    }
    tx.commit().map_err(error)
}
fn opted_in(db: &Connection, project: &str) -> Result<bool> {
    db.query_row(
        "SELECT recycle FROM drive_projects WHERE project_id=?1",
        [project],
        |r| r.get(0),
    )
    .optional()
    .map(|v| v.unwrap_or(false))
    .map_err(error)
}
fn check(
    r: &Registry,
    p: &str,
    a: &str,
    c: &publication::Current,
    api: &dyn DriveApi,
) -> Result<()> {
    api.checkpoint(true).map_err(|e| e.message)?;
    publication::require_enabled(&r.db, p, a).map_err(|e| e.message)?;
    if !opted_in(&r.db, p)? || crate::desktop::uploads_paused(&r.db) {
        return Err("Older-file recycling is paused. Files are retained.".into());
    }
    let now = publication::current(&r.db, p, &c.document).map_err(|e| e.message)?;
    if publication::generation(&now) != publication::generation(c) {
        return Err("The newest local generation changed. Older files are retained.".into());
    }
    Ok(())
}
pub fn after_publication(
    r: &Registry,
    p: &str,
    a: &str,
    doc: &str,
    parent: &str,
    api: &dyn DriveApi,
) -> bool {
    if !crate::recycle_bin::SUPPORTED {
        return true;
    }
    let result = run(r, p, a, doc, parent, api, &crate::recycle_bin::NativeBin);
    match result {
        Err(failure) => {
            let _ = r.db.execute(
                "INSERT INTO drive_cleanup(project_id,error) VALUES(?1,?2) ON CONFLICT(project_id) DO UPDATE SET error=excluded.error",
                params![p, failure],
            );
            false
        }
        Ok(_) => {
            let _ = r.db.execute(
                "UPDATE drive_cleanup SET error=NULL WHERE project_id=?1 AND error='Automatic recycling requires NTFS. Older files stay in place.'",
                [p],
            );
            true
        }
    }
}
pub(crate) fn run(
    r: &Registry,
    p: &str,
    a: &str,
    doc: &str,
    parent: &str,
    api: &dyn DriveApi,
    bin: &dyn Bin,
) -> Result<usize> {
    if !opted_in(&r.db, p)? {
        return Ok(0);
    }
    #[cfg(target_os = "macos")]
    if needs_recovery(&r.db, p)? {
        return Err(
            "Finish the interrupted Trash recovery before moving other older files.".into(),
        );
    }
    let c = publication::current(&r.db, p, doc).map_err(|e| e.message)?;
    let Some(latest_order) = crate::matching::version_order(&c.name) else {
        return Ok(0);
    };
    let mut candidates = Vec::new();
    for source in r.source_ids(p)? {
        let old = r.source(&source)?;
        if old.document_id != doc
            || old.id == c.source
            || old.disposition != "superseded"
            || old.last_hash.is_none()
            || old.size != old.hashed_size.unwrap_or(-1)
            || old.modified != old.hashed_stamp
            || crate::matching::stem(&old.name).normalized
                != crate::matching::stem(&c.name).normalized
            || !crate::path_selection::allowed(&r.db, p, &old.relative)?
        {
            continue;
        }
        let Some(order) = crate::matching::version_order(&old.name) else {
            continue;
        };
        if order >= latest_order {
            continue;
        }
        let hash = old.last_hash.as_deref().unwrap();
        let attempted: bool =
            r.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM drive_recycle WHERE source_id=?1 AND sha256=?2 AND state!='retry_ready')",
                params![old.id, hash],
                |row| row.get(0),
            )
            .map_err(error)?;
        if attempted {
            continue;
        }
        candidates.push(old);
    }
    if candidates.is_empty() {
        return Ok(0);
    }

    publication::verify_for_cleanup(r, p, a, &c, parent, api).map_err(|e| e.message)?;
    check(r, p, a, &c, api)?;
    let latest_path = storage::checked(Path::new(&c.root), &c.relative, false)?;
    // Windows denies writes through sharing flags. On macOS, recheck the
    // newest pathname, identity and bytes immediately before moving a file.
    let mut latest = storage::locked_read(&latest_path.path, false)?;
    if storage::hash(&mut latest)? != c.hash {
        return Err("The newest local file changed. Older files stay in place.".into());
    }
    let mut count = 0;
    for old in candidates {
        let hash = old.last_hash.as_deref().unwrap();
        check(r, p, a, &c, api)?;
        let original = storage::checked(Path::new(&c.root), &old.relative, false)?;
        let exfat = matches!(bin.volume(&original.path)?, Volume::Exfat);
        let mut file = storage::locked_read(&original.path, true)?;
        if storage::hash(&mut file)? != hash
            || file.metadata().map_err(|e| e.to_string())?.len() != old.size as u64
        {
            return Err(format!(
                "{} changed since it was tracked. It was kept in place.",
                old.name
            ));
        }
        let recovery_identity = storage::recycle_identity(&file, exfat)?;
        let id: String = r.db.query_row(
            "SELECT id FROM drive_recycle WHERE source_id=?1 AND sha256=?2 AND state='retry_ready'",
            params![old.id, hash], |row| row.get(0),
        ).optional().map_err(error)?.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let name = safety_name(&id, &old.name);
        let safety_relative = format!(".contextdock/recycle/{id}/{name}");
        let safety = storage::checked(Path::new(&c.root), &safety_relative, true)?;
        #[cfg(windows)]
        // The checked path pins the staging directory while its attributes
        // are updated. Appearance in Explorer is independent of recycling.
        hide_staging_folder(&Path::new(&c.root).join(".contextdock"));
        // The intent is durable before any rename. A crash after the rename
        // can restore the exact same identity without guessing or overwriting.
        let saved=r.db.execute("INSERT INTO drive_recycle(id,project_id,document_id,source_id,root,relative,safety_relative,sha256,file_identity,generation,created_at)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
            ON CONFLICT(source_id,sha256) DO UPDATE SET root=excluded.root,relative=excluded.relative,
            safety_relative=excluded.safety_relative,file_identity=excluded.file_identity,generation=excluded.generation,
            created_at=excluded.created_at,state='prepared',bin_receipt=NULL,error=NULL
            WHERE drive_recycle.state='retry_ready' AND drive_recycle.id=excluded.id",
            params![id,p,doc,old.id,c.root,old.relative,safety_relative,hash,recovery_identity,publication::generation(&c),models::now()]).map_err(error)?;
        if saved != 1 {
            return Err(
                "The older-file cleanup record changed before staging. The file was kept in place."
                    .into(),
            );
        }
        let moved_identity = {
            let tx = r.db.unchecked_transaction().map_err(error)?;
            // Acquire the write lock before checking the latest settings, so
            // an opt-out cannot be acknowledged before this guarded rename.
            tx.execute(
                "UPDATE drive_recycle SET state='prepared' WHERE id=?1",
                [&id],
            )
            .map_err(error)?;
            check(r, p, a, &c, api)?;
            storage::rename_recycle(&file, &original, &safety)?;
            let identity = storage::file_identity(&file)?;
            tx.execute(
                "UPDATE drive_recycle SET state='quarantined' WHERE id=?1",
                [&id],
            )
            .map_err(error)?;
            tx.commit().map_err(error)?;
            identity
        };
        drop(file);
        let operation = (|| {
            check(r, p, a, &c, api)?;
            #[cfg(target_os = "macos")]
            {
                let mut current = storage::locked_read(&latest_path.path, false)?;
                if storage::file_identity(&current)? != storage::file_identity(&latest)?
                    || storage::hash(&mut current)? != c.hash
                {
                    return Err("The newest local file changed. Older files stay in place.".into());
                }
            }
            let mut pinned = storage::locked_read(&safety.path, false)?;
            if storage::file_identity(&pinned)? != moved_identity
                || storage::hash(&mut pinned)? != hash
            {
                return Err("The safety copy changed. It was retained for review.".into());
            }
            drop(pinned);
            let planned = bin.planned_receipt(&safety.path)?;
            r.db.execute(
                "UPDATE drive_recycle SET state='bin_pending',bin_receipt=?2 WHERE id=?1",
                params![id, planned],
            )
            .map_err(error)?;
            let receipt = bin.recycle(&safety.path, hash, &moved_identity)?;
            let tx = r.db.unchecked_transaction().map_err(error)?;
            tx.execute(
                "UPDATE drive_recycle SET state='recycled',bin_receipt=?2,error=NULL WHERE id=?1",
                params![id, receipt],
            )
            .map_err(error)?;
            tx.execute("UPDATE source_files SET status='archived',disposition='recycled' WHERE id=?1 AND document_id=?2",params![old.id,doc]).map_err(error)?;
            tx.commit().map_err(error)?;
            Ok::<(), String>(())
        })();
        if let Err(failure) = operation {
            let restored = restore(r, &id);
            let message = if let Err(restore_error) = restored {
                format!("{failure} Recovery needs attention: {restore_error}")
            } else {
                failure
            };
            r.db.execute(
                "UPDATE drive_recycle SET error=?2 WHERE id=?1",
                params![id, message],
            )
            .map_err(error)?;
            return Err(message);
        }
        count += 1;
        r.activity(
            p,
            "recycled",
            &format!(
                "{}: unchanged older version verified and sent to {}. Newest local file kept.",
                old.name,
                crate::recycle_bin::NAME
            ),
        )?;
    }
    Ok(count)
}

fn safety_name(id: &str, name: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        // A unique basename makes the intended Trash location recoverable
        // even if the app stops before Foundation returns a receipt.
        let path = Path::new(name);
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
        let end = stem.floor_char_boundary(160);
        let extension = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        format!("{} - ContextDock {id}.{extension}", &stem[..end])
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = id;
        name.to_owned()
    }
}

#[cfg(windows)]
fn hide_staging_folder(path: &Path) {
    use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};

    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let attributes = metadata.file_attributes();
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        return;
    }
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // The checked path keeps this directory open and rejects reparse points.
    unsafe { SetFileAttributesW(name.as_ptr(), attributes | FILE_ATTRIBUTE_HIDDEN) };
}

fn restore(r: &Registry, id: &str) -> Result<()> {
    let row = cloud::rows(&r.db, "SELECT * FROM drive_recycle WHERE id=?1", &[&id])?
        .into_iter()
        .next()
        .ok_or("Recycling intent is missing.")?;
    let project = cloud::s(&row, "project_id");
    let root = cloud::s(&row, "root");
    if r.path(project)? != root {
        return Err(
            "The project root changed. The safety file is retained at the previous root.".into(),
        );
    }
    #[cfg(target_os = "macos")]
    {
        let recorded: Option<String> =
            r.db.query_row(
                "SELECT folder_identity FROM projects WHERE id=?1",
                [project],
                |row| row.get(0),
            )
            .map_err(error)?;
        let (_guard, present) = crate::folder_recovery::root_guard(root)?;
        if recorded.as_deref() != Some(present.as_str()) {
            return Err("The registered folder is on a different volume or has been replaced. Recovery retained the safety file.".into());
        }
    }
    let original = storage::checked(Path::new(root), cloud::s(&row, "relative"), false)?;
    let safety = storage::checked(Path::new(root), cloud::s(&row, "safety_relative"), false)?;
    let identity = cloud::s(&row, "file_identity");
    let exfat = identity.starts_with("exfat:");
    let hash = cloud::s(&row, "sha256");
    #[cfg(target_os = "macos")]
    let from_trash = if !safety.path.exists()
        && matches!(cloud::s(&row, "state"), "bin_pending" | "attention")
    {
        trash_recovery(&original.path, &safety.path, cloud::s(&row, "bin_receipt"))?
    } else {
        None
    };
    #[cfg(not(target_os = "macos"))]
    let from_trash: Option<storage::CheckedPath> = None;
    if let Some(saved) = from_trash
        .as_ref()
        .or_else(|| safety.path.exists().then_some(&safety))
    {
        let mut file = storage::locked_read(&saved.path, true)?;
        if storage::recycle_identity(&file, exfat)? != identity || storage::hash(&mut file)? != hash
        {
            return Err("The safety file no longer matches. It was not moved or deleted.".into());
        }
        if original.path.exists() {
            return Err("The original path is occupied. The safety file was retained without overwriting it.".into());
        }
        storage::rename_recycle(&file, saved, &original)?;
    } else {
        let mut file = storage::locked_read(&original.path, false).map_err(|_| {
            format!(
                "The operation's final location is uncertain. Inspect {}; no deletion was retried.",
                crate::recycle_bin::NAME
            )
        })?;
        if storage::recycle_identity(&file, exfat)? != identity || storage::hash(&mut file)? != hash
        {
            return Err(
                "The original path contains a different file. Nothing was overwritten.".into(),
            );
        }
    }
    let tx = r.db.unchecked_transaction().map_err(error)?;
    tx.execute(
        "UPDATE drive_recycle SET state='restored',bin_receipt=NULL,error=NULL WHERE id=?1",
        [id],
    )
    .map_err(error)?;
    tx.execute("UPDATE source_files SET status='available',disposition='superseded' WHERE id=?1 AND document_id=?2",params![cloud::s(&row,"source_id"),cloud::s(&row,"document_id")]).map_err(error)?;
    tx.commit().map_err(error)
}

#[cfg(target_os = "macos")]
fn trash_recovery(
    original: &Path,
    safety: &Path,
    receipt: &str,
) -> Result<Option<storage::CheckedPath>> {
    if receipt.is_empty() || original.exists() && !Path::new(receipt).exists() {
        return Ok(None);
    }
    let name = safety
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("The safety file has no valid name.")?;
    let parent = original
        .parent()
        .ok_or("The original file has no folder.")?;
    let trash = crate::recycle_bin::macos::trash_directory(parent, false)?;
    if !Path::new(receipt).is_absolute() || trash.join(name) != Path::new(receipt) {
        return Err(
            "The saved receipt no longer points to the expected macOS Trash location.".into(),
        );
    }
    let path = storage::checked(&trash, name, false)?;
    Ok(path.path.exists().then_some(path))
}

fn needs_recovery(db: &Connection, project: &str) -> Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM drive_recycle WHERE project_id=?1 AND (NOT ?2 OR file_identity LIKE 'macos:%') AND state IN ('prepared','quarantined','bin_pending','attention'))",params![project,crate::MAC],|r|r.get(0)).map_err(error)
}
pub fn recover(r: &Registry) -> Result<()> {
    recover_selected(r, None, false)
}
fn recover_selected(r: &Registry, project: Option<&str>, attention: bool) -> Result<()> {
    for row in cloud::rows(&r.db,"SELECT id,project_id FROM drive_recycle WHERE (?1 IS NULL OR project_id=?1) AND (state IN ('prepared','quarantined','bin_pending') OR (?2 AND state='attention')) AND (NOT ?3 OR file_identity LIKE 'macos:%')",&[&project,&attention,&crate::MAC])? {
        let id=cloud::s(&row,"id");
        if let Err(message)=restore(r,id) {
            r.db.execute("UPDATE drive_recycle SET state='attention',error=?2 WHERE id=?1",params![id,message]).map_err(error)?;
            r.db.execute("INSERT INTO drive_cleanup(project_id,error) VALUES(?1,?2) ON CONFLICT(project_id) DO UPDATE SET error=excluded.error",params![cloud::s(&row,"project_id"),message]).map_err(error)?;
        }
    }
    Ok(())
}
pub fn recover_project(r: &Registry, project: &str) -> Result<()> {
    r.path(project)?;
    recover_selected(r, Some(project), true)?;
    if needs_recovery(&r.db, project)? {
        return Err("Some older-file recovery still needs attention. Available safety files were kept; occupied original paths were not overwritten.".into());
    }
    r.db.execute("INSERT INTO drive_cleanup(project_id,error) VALUES(?1,NULL) ON CONFLICT(project_id) DO UPDATE SET error=NULL",[project]).map_err(error)?;
    Ok(())
}
