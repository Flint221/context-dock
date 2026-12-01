//! Narrow, guarded filesystem primitives. No source deletion fallback is permitted.
use crate::{models, scanner};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};
pub type Result<T> = std::result::Result<T, String>;
pub struct CheckedPath {
    pub path: PathBuf,
    _directories: Vec<File>,
}
fn io(e: std::io::Error) -> String {
    format!("Filesystem operation could not complete: {e}")
}
pub fn directory_guard(path: &Path) -> Result<File> {
    if scanner::is_link(path) {
        return Err("Refusing a symbolic link, junction, or reparse-point directory.".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Guard path lookups and renames without requesting directory listing.
        // macOS allows this for Trash even when listing the folder is denied.
        options.custom_flags(libc::O_SEARCH | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        options
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let handle = options.open(path).map_err(io)?;
    let m = handle.metadata().map_err(io)?;
    if !m.is_dir() {
        return Err("Expected a directory.".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err("Refusing a reparse-point directory.".into());
        }
    }
    Ok(handle)
}
/// Pins every traversed directory on Windows, rejecting traversal and reparse points.
pub fn checked(root: &Path, relative: &str, create_parents: bool) -> Result<CheckedPath> {
    let components = Path::new(relative)
        .components()
        .map(|c| match c {
            Component::Normal(n) => Ok(n.to_owned()),
            _ => Err("Unsafe relative path.".to_string()),
        })
        .collect::<Result<Vec<_>>>()?;
    if components.is_empty() {
        return Err("Expected a relative file path.".into());
    }
    let canonical = fs::canonicalize(root).map_err(io)?;
    if models::key(&canonical.to_string_lossy()) != models::key(&root.to_string_lossy()) {
        return Err("The registered root changed location or became a link.".into());
    }
    let mut guards = vec![directory_guard(root)?];
    let mut path = root.to_path_buf();
    for part in &components[..components.len() - 1] {
        path.push(part);
        if create_parents {
            match fs::create_dir(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(io(e)),
            }
        }
        guards.push(directory_guard(&path)?);
    }
    path.push(components.last().ok_or("Missing filename")?);
    if scanner::is_link(&path) {
        return Err("Refusing a symbolic link or reparse-point file.".into());
    }
    Ok(CheckedPath {
        path,
        _directories: guards,
    })
}
/// Sharing/byte-range locks and capture quiet windows are expected editor waits.
/// Permission and other I/O failures remain actionable errors.
pub(crate) fn temporary_editor_read(message: &str) -> bool {
    message.contains("(os error 32)")
        || message.contains("(os error 33)")
        || message == "Document is still being written; capture will be retried."
}
pub fn locked_read(path: &Path, for_move: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::{Foundation::GENERIC_READ, Storage::FileSystem::*};
        opts.share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        if for_move {
            opts.access_mode(GENERIC_READ | DELETE);
        }
    }
    #[cfg(not(windows))]
    let _ = for_move;
    let f = opts.open(path).map_err(io)?;
    let m = f.metadata().map_err(io)?;
    if !m.is_file() {
        return Err("Expected an ordinary document file.".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err("Refusing a reparse-point file.".into());
        }
    }
    Ok(f)
}
pub fn hash(file: &mut File) -> Result<String> {
    file.seek(SeekFrom::Start(0)).map_err(io)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}
pub fn verify(path: &Path, expected: &str) -> Result<()> {
    if hash(&mut locked_read(path, false)?)? != expected {
        return Err(
            "Integrity conflict: bytes do not match the preserved SHA-256 hash. Nothing was moved."
                .into(),
        );
    }
    Ok(())
}
pub fn stamp(m: &fs::Metadata) -> Option<String> {
    m.modified().ok().map(|t| {
        chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
    })
}
pub struct Staged {
    pub temporary: String,
    pub hash: String,
    pub size: i64,
    pub modified: Option<String>,
}
struct UncommittedStage {
    path: PathBuf,
    retained: bool,
}
impl Drop for UncommittedStage {
    fn drop(&mut self) {
        if !self.retained {
            // This is only the newly generated private temporary copy. It has
            // not been returned or referenced by any operation journal yet.
            let _ = fs::remove_file(&self.path);
        }
    }
}
pub fn stage_metadata(root: &Path, relative: &str) -> Result<Staged> {
    let source = checked(root, relative, false)?;
    let first = fs::metadata(&source.path).map_err(io)?;
    let quiet = Duration::from_millis(if cfg!(test) { 5 } else { 650 });
    if first
        .modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age < quiet)
    {
        std::thread::sleep(quiet);
    }
    let mut file = locked_read(&source.path, false)?;
    let before = file.metadata().map_err(io)?;
    if first.len() != before.len() || stamp(&first) != stamp(&before) {
        return Err("Document is still being written; capture will be retried.".into());
    }
    let hash = hash(&mut file)?;
    let after = file.metadata().map_err(io)?;
    if before.len() != after.len() || stamp(&before) != stamp(&after) {
        return Err("Document changed while being captured. Source was left intact.".into());
    }
    Ok(Staged {
        temporary: String::new(),
        hash,
        size: i64::try_from(after.len()).map_err(|_| "Document is too large.")?,
        modified: stamp(&after),
    })
}
pub fn stage(root: &Path, relative: &str, store: &Path) -> Result<Staged> {
    let source = checked(root, relative, false)?;
    let first = fs::metadata(&source.path).map_err(io)?;
    let quiet = Duration::from_millis(if cfg!(test) { 5 } else { 650 });
    if first
        .modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age < quiet)
    {
        std::thread::sleep(quiet);
    }
    let mut file = locked_read(&source.path, false)?;
    let before = file.metadata().map_err(io)?;
    if first.len() != before.len() || stamp(&first) != stamp(&before) {
        return Err("Document is still being written; capture will be retried.".into());
    }
    let temporary = format!("staging/{}.tmp", uuid::Uuid::new_v4());
    let target = checked(store, &temporary, true)?;
    let mut cleanup = UncommittedStage {
        path: target.path.clone(),
        retained: false,
    };
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target.path)
        .map_err(io)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n]).map_err(io)?;
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    output.sync_all().map_err(io)?;
    drop(output);
    let after = file.metadata().map_err(io)?;
    if size != before.len() || before.len() != after.len() || stamp(&before) != stamp(&after) {
        return Err("Document changed while being captured. Source was left intact.".into());
    }
    let hash = format!("{:x}", hasher.finalize());
    verify(&target.path, &hash)?;
    let staged = Staged {
        temporary,
        hash,
        size: i64::try_from(size).map_err(|_| "Document is too large.")?,
        modified: stamp(&after),
    };
    cleanup.retained = true;
    Ok(staged)
}
pub fn snapshot_finalize(
    store: &Path,
    temp: &str,
    final_relative: &str,
    expected: &str,
    already_finalized: bool,
) -> Result<()> {
    let final_path = checked(store, final_relative, true)?;
    let temp_path = checked(store, temp, true)?;
    if final_path.path.exists() {
        let same = same_file::is_same_file(&temp_path.path, &final_path.path).unwrap_or(false);
        if !already_finalized && !same {
            return Err(
                "Snapshot destination collision; existing bytes were not overwritten.".into(),
            );
        }
    } else {
        verify(&temp_path.path, expected)?;
        fs::hard_link(&temp_path.path, &final_path.path).map_err(io)?;
    }
    verify(&final_path.path, expected)?;
    if !fs::metadata(&final_path.path)
        .map_err(io)?
        .permissions()
        .readonly()
    {
        OpenOptions::new()
            .write(true)
            .open(&final_path.path)
            .map_err(io)?
            .sync_all()
            .map_err(io)?;
    }
    Ok(())
}
pub fn snapshot_seal(store: &Path, temp: &str, final_relative: &str) -> Result<()> {
    let final_path = checked(store, final_relative, false)?;
    let temp_path = checked(store, temp, true)?;
    if same_file::is_same_file(&temp_path.path, &final_path.path).unwrap_or(false) {
        fs::remove_file(&temp_path.path).map_err(io)?;
    }
    if fs::metadata(&final_path.path)
        .map_err(io)?
        .permissions()
        .readonly()
    {
        return Ok(());
    }
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&final_path.path)
        .map_err(io)?;
    let mut p = f.metadata().map_err(io)?.permissions();
    p.set_readonly(true);
    f.set_permissions(p).map_err(io)?;
    f.sync_all().map_err(io)?;
    Ok(())
}
pub fn discard_stage(store: &Path, temp: &str) -> Result<()> {
    if temp.is_empty() {
        return Ok(());
    }
    let p = checked(store, temp, false)?;
    fs::remove_file(&p.path).map_err(io)
}
/// Deletes only an explicitly forgotten, unreferenced application snapshot.
pub fn delete_snapshot(store: &Path, relative: &str, expected: &str) -> Result<()> {
    if !relative.starts_with("snapshots/")
        || relative
            .replace('\\', "/")
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == ".." || c.contains(':'))
    {
        return Err("Unsafe snapshot cleanup path.".into());
    }
    match fs::symlink_metadata(store.join(relative)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io(e)),
        Ok(_) => (),
    }
    let checked = checked(store, relative, false)?;
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::{Foundation::GENERIC_READ, Storage::FileSystem::*};
        let mut file = OpenOptions::new()
            .read(true)
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&checked.path)
            .map_err(io)?;
        let metadata = file.metadata().map_err(io)?;
        use std::os::windows::fs::MetadataExt;
        if !metadata.is_file()
            || metadata.file_attributes() & 0x400 != 0
            || hash(&mut file)? != expected
        {
            return Err("Snapshot integrity check failed; bytes were retained.".into());
        }
        // Windows 10+ deletes the verified handle without changing ACLs or the
        // read-only attribute on another hard link to these bytes.
        let info = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        };
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfoEx,
                &info as *const _ as *const _,
                std::mem::size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(io(std::io::Error::last_os_error()));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        verify(&checked.path, expected)?;
        fs::remove_file(&checked.path).map_err(io)
    }
}
/// Windows renames the verified, write/delete-denied handle itself, never a re-resolved filename.
#[cfg(windows)]
pub fn rename_verified(file: &File, destination: &Path) -> Result<()> {
    use std::{
        mem::{offset_of, size_of},
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileRenameInfo, SetFileInformationByHandle, FILE_RENAME_INFO, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Include an explicit terminator even when the flexible buffer lands exactly
    // on an allocation boundary. FileNameLength still excludes that terminator.
    let name: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let size = offset_of!(FILE_RENAME_INFO, FileName) + name.len() * size_of::<u16>();
    let mut buffer = vec![0u64; size.div_ceil(size_of::<u64>())];
    // Buffer is aligned for FILE_RENAME_INFO, sized for its trailing UTF-16 filename.
    let ok = unsafe {
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = ((name.len() - 1) * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            name.len(),
        );
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileRenameInfo,
            info.cast(),
            size as u32,
        )
    };
    if ok == 0 {
        return Err(format!("Safe archive rename failed (including cross-volume or sharing conflicts): {}. Source was not deleted.",std::io::Error::last_os_error()));
    }
    // Keep the original write/delete-denied handle pinned while verifying that
    // the exact requested destination resolves to this same file.
    let destination_file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).open(destination).map_err(|e|format!("The rename completed but its destination could not be verified. Saved snapshots and move identity are retained for recovery: {e}"))?;
    if file_identity(&destination_file)? != file_identity(file)? {
        return Err("Rename destination identity did not match the moved source. Saved snapshots and the move receipt are retained for recovery.".into());
    }
    Ok(())
}
#[cfg(not(windows))]
pub fn rename_verified(_file: &File, _destination: &Path) -> Result<()> {
    Err("Source archival moves currently require Windows handle-based rename. Source was left intact.".into())
}

#[cfg(not(target_os = "macos"))]
pub fn rename_recycle(file: &File, _source: &CheckedPath, destination: &CheckedPath) -> Result<()> {
    rename_verified(file, &destination.path)
}

#[cfg(target_os = "macos")]
pub fn rename_recycle(file: &File, source: &CheckedPath, destination: &CheckedPath) -> Result<()> {
    use std::{
        ffi::{CStr, CString},
        mem::MaybeUninit,
        os::{
            fd::{AsRawFd, RawFd},
            unix::{ffi::OsStrExt, fs::MetadataExt},
        },
    };

    fn entry(path: &CheckedPath) -> Result<(RawFd, CString)> {
        let parent = path
            ._directories
            .last()
            .ok_or("Missing guarded parent directory.")?;
        let name = path.path.file_name().ok_or("Missing filename.")?;
        Ok((
            parent.as_raw_fd(),
            CString::new(name.as_bytes()).map_err(|e| e.to_string())?,
        ))
    }

    fn identity(dir: RawFd, name: &CStr) -> Result<(u64, u64)> {
        let mut stat = MaybeUninit::<libc::stat>::uninit();
        // The name is a single path component and symlinks are not followed.
        if unsafe {
            libc::fstatat(
                dir,
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(io(std::io::Error::last_os_error()));
        }
        let stat = unsafe { stat.assume_init() };
        Ok((stat.st_dev as u64, stat.st_ino))
    }

    fn rename(from: RawFd, name: &CStr, to: RawFd, target: &CStr) -> Result<()> {
        // Both directories stay open. RENAME_EXCL fails if the destination exists.
        if unsafe {
            libc::renameatx_np(from, name.as_ptr(), to, target.as_ptr(), libc::RENAME_EXCL)
        } != 0
        {
            return Err(io(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    let (from, name) = entry(source)?;
    let (to, target) = entry(destination)?;
    let meta = file.metadata().map_err(io)?;
    let expected = (meta.dev(), meta.ino());
    if identity(from, &name)? != expected {
        return Err("The source path changed before the guarded move. It was retained.".into());
    }
    rename(from, &name, to, &target)?;
    if identity(to, &target)? != expected {
        // A pathname can be replaced between the check and rename on macOS.
        // Leave both locations untouched for recovery when identity is uncertain.
        return Err("The moved file did not match the guarded file. Check the original path and safety folder.".into());
    }
    Ok(())
}

pub fn archive_copy(
    snapshot: &Path,
    root: &Path,
    temp_relative: &str,
    dest_relative: &str,
    expected: &str,
    finalized: bool,
    receipt: (Option<&str>, impl FnOnce(&str) -> Result<()>),
) -> Result<()> {
    let dest = checked(root, dest_relative, true)?;
    let temp = checked(root, temp_relative, true)?;
    if dest.path.exists() {
        if !finalized
            && !same_file::is_same_file(&temp.path, &dest.path).unwrap_or(false)
            && !receipt.0.is_some_and(|identity| {
                locked_read(&dest.path, false)
                    .and_then(|f| file_identity(&f))
                    .as_deref()
                    == Ok(identity)
            })
        {
            return Err(
                "Archive destination collision. Existing archive files were not overwritten."
                    .into(),
            );
        }
        return verify(&dest.path, expected);
    }
    let mut source = locked_read(snapshot, false)?;
    if hash(&mut source)? != expected {
        return Err("Snapshot integrity check failed.".into());
    }
    source.rewind().map_err(io)?;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp.path)
        .map_err(io)?;
    std::io::copy(&mut source, &mut out).map_err(io)?;
    out.sync_all().map_err(io)?;
    drop(out);
    drop(source);
    verify(&temp.path, expected)?;
    #[cfg(windows)]
    {
        // Journal the verified staging identity before publishing without replacement.
        // Handle rename works on exFAT too; no hard-link or source deletion is needed.
        let mut staged = locked_read(&temp.path, true)?;
        if hash(&mut staged)? != expected {
            return Err(
                "Archive staging changed before publication. Nothing was overwritten.".into(),
            );
        }
        let identity = file_identity(&staged)?;
        receipt.1(&identity)?;
        rename_verified(&staged, &dest.path)?;
    }
    #[cfg(not(windows))]
    fs::hard_link(&temp.path, &dest.path).map_err(io)?;
    verify(&dest.path, expected)?;
    OpenOptions::new()
        .write(true)
        .open(&dest.path)
        .map_err(io)?
        .sync_all()
        .map_err(io)?;
    Ok(())
}
pub fn cleanup_archive_temp(root: &Path, temp_relative: &str, dest_relative: &str) {
    if let (Ok(temp), Ok(dest)) = (
        checked(root, temp_relative, false),
        checked(root, dest_relative, false),
    ) {
        if same_file::is_same_file(&temp.path, &dest.path).unwrap_or(false) {
            let _ = fs::remove_file(temp.path);
        }
    }
}
#[cfg(windows)]
fn windows_file_information(
    file: &File,
) -> Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // Win32 initializes the entire output structure on success.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io(std::io::Error::last_os_error()));
    }
    Ok(unsafe { info.assume_init() })
}

#[cfg(windows)]
pub fn file_identity(file: &File) -> Result<String> {
    let info = windows_file_information(file)?;
    Ok(format!(
        "{}:{}:{}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

/// exFAT file IDs change across directory moves. The cleanup journal combines
/// this volume and timestamp fingerprint with a SHA-256 check during recovery.
pub fn recycle_identity(file: &File, exfat: bool) -> Result<String> {
    #[cfg(windows)]
    if exfat {
        let info = windows_file_information(file)?;
        let filetime = |time: windows_sys::Win32::Foundation::FILETIME| {
            (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
        };
        return Ok(format!(
            "exfat:{}:{}:{}",
            info.dwVolumeSerialNumber,
            filetime(info.ftCreationTime),
            filetime(info.ftLastWriteTime)
        ));
    }
    #[cfg(not(windows))]
    let _ = exfat;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let volume = mac_volume_uuid(file).ok_or("The Trash volume identity is unavailable.")?;
        let inode = file.metadata().map_err(io)?.ino();
        Ok(format!("macos:{volume}:{inode}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        file_identity(file)
    }
}

#[cfg(unix)]
pub fn file_identity(file: &File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata().map_err(io)?;
    Ok(format!("{}:{}", m.dev(), m.ino()))
}

pub fn folder_identity(file: &File) -> Result<String> {
    #[cfg(target_os = "macos")]
    if let Some(volume) = mac_volume_uuid(file) {
        use std::os::unix::fs::MetadataExt;
        let inode = file.metadata().map_err(io)?.ino();
        return Ok(format!("volume:{volume}:{inode}"));
    }
    file_identity(file)
}

#[cfg(target_os = "macos")]
fn mac_volume_uuid(file: &File) -> Option<uuid::Uuid> {
    use std::os::fd::AsRawFd;

    #[repr(C)]
    struct VolumeAttributes {
        length: u32,
        uuid: [u8; 16],
    }

    let mut attributes = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut result = VolumeAttributes {
        length: 0,
        uuid: [0; 16],
    };
    let size = std::mem::size_of_val(&result);
    // This attribute returns a 32-bit length followed by the 16 UUID bytes.
    // The file descriptor remains open throughout the synchronous query.
    let status = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            (&mut attributes as *mut libc::attrlist).cast(),
            (&mut result as *mut VolumeAttributes).cast(),
            size,
            0,
        )
    };
    (status == 0 && result.length as usize == size && result.uuid != [0; 16])
        .then(|| uuid::Uuid::from_bytes(result.uuid))
}
