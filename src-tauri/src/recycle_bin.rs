//! Recycling is an explicit Shell transfer, never DeleteFile/RemoveItem.
use std::path::Path;

pub const SUPPORTED: bool = cfg!(any(windows, target_os = "macos"));
pub const NAME: &str = if cfg!(target_os = "macos") {
    "macOS Trash"
} else {
    "Windows Recycle Bin"
};

#[cfg_attr(not(windows), allow(dead_code))]
pub enum Volume {
    Ntfs,
    Exfat,
    #[cfg(target_os = "macos")]
    Apfs,
}

pub trait Bin {
    fn volume(&self, path: &Path) -> Result<Volume, String>;
    fn planned_receipt(&self, _path: &Path) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn recycle(&self, path: &Path, hash: &str, identity: &str) -> Result<String, String>;
}
pub struct NativeBin;
impl Bin for NativeBin {
    fn volume(&self, path: &Path) -> Result<Volume, String> {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
            };
            const DRIVE_FIXED: u32 = 3;
            let name = path
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>();
            let mut volume = [0u16; 32768];
            let mut filesystem = [0u16; 32];
            unsafe {
                if GetVolumePathNameW(name.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) == 0
                    || GetDriveTypeW(volume.as_ptr()) != DRIVE_FIXED
                    || GetVolumeInformationW(
                        volume.as_ptr(),
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        filesystem.as_mut_ptr(),
                        filesystem.len() as u32,
                    ) == 0
                {
                    return Err("Automatic recycling requires a local fixed NTFS or exFAT drive. Older files stay in place on this drive.".into());
                }
            }
            let filesystem = String::from_utf16_lossy(
                &filesystem[..filesystem
                    .iter()
                    .position(|c| *c == 0)
                    .unwrap_or(filesystem.len())],
            );
            match filesystem.as_str() {
                "NTFS" => Ok(Volume::Ntfs),
                "exFAT" => Ok(Volume::Exfat),
                _ => Err("Automatic recycling supports NTFS and exFAT. Older files stay in place on this drive.".into()),
            }
        }
        #[cfg(target_os = "macos")]
        {
            macos::check_volume(&crate::storage::locked_read(path, false)?)?;
            Ok(Volume::Apfs)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = path;
            Err("Automatic recycling is unavailable on this platform.".into())
        }
    }
    #[cfg(target_os = "macos")]
    fn planned_receipt(&self, path: &Path) -> Result<Option<String>, String> {
        macos::planned_receipt(path).map(Some)
    }
    fn recycle(&self, path: &Path, hash: &str, identity: &str) -> Result<String, String> {
        self.volume(path)?;
        #[cfg(windows)]
        {
            let _ = identity;
            let path = path.to_path_buf();
            let hash = hash.to_owned();
            std::thread::spawn(move || shell_recycle(&path, &hash))
                .join()
                .map_err(|_| {
                    "Windows recycling could not finish. Inspect the safety folder and Recycle Bin."
                        .to_string()
                })?
        }
        #[cfg(target_os = "macos")]
        {
            macos::trash(path, hash, identity)
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (hash, identity);
            Err("Automatic recycling is unavailable on this platform.".into())
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use crate::storage;
    use objc2::{rc::autoreleasepool, rc::Retained};
    use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL};
    use std::{
        ffi::{CStr, CString, OsStr},
        fs::{self, File},
        io,
        mem::MaybeUninit,
        os::{
            fd::AsRawFd,
            unix::{ffi::OsStrExt, fs::MetadataExt},
        },
        path::{Path, PathBuf},
        ptr::NonNull,
    };

    pub fn check_volume(file: &File) -> Result<(), String> {
        let mut stats = MaybeUninit::<libc::statfs>::uninit();
        // fstatfs fills the structure for this open file on success.
        if unsafe { libc::fstatfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
            return Err(format!(
                "Could not verify the Trash volume: {}",
                io::Error::last_os_error()
            ));
        }
        let stats = unsafe { stats.assume_init() };
        let filesystem = unsafe { CStr::from_ptr(stats.f_fstypename.as_ptr()) };
        if filesystem.to_bytes() != b"apfs"
            || (stats.f_flags as i32 & (libc::MNT_LOCAL | libc::MNT_RDONLY)) != libc::MNT_LOCAL
        {
            return Err("Automatic Trash cleanup requires a writable local APFS volume. Older files stay in place on this volume.".into());
        }
        Ok(())
    }

    fn url(path: &Path, directory: bool) -> Result<Retained<NSURL>, String> {
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        // Foundation copies the NUL-terminated filesystem path into the URL.
        Ok(unsafe {
            NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(
                NonNull::new(name.as_ptr().cast_mut()).expect("CString has a non-null pointer"),
                directory,
                None,
            )
        })
    }

    fn url_path(url: &NSURL) -> PathBuf {
        // The filesystem representation remains valid while the URL is alive.
        let name = unsafe { CStr::from_ptr(url.fileSystemRepresentation().as_ptr()) };
        Path::new(OsStr::from_bytes(name.to_bytes())).to_path_buf()
    }

    pub fn trash_directory(directory: &Path, create: bool) -> Result<PathBuf, String> {
        let source = storage::directory_guard(directory)?;
        check_volume(&source)?;
        let trash = autoreleasepool(|_| {
            let url = url(directory, true)?;
            NSFileManager::defaultManager()
                .URLForDirectory_inDomain_appropriateForURL_create_error(
                    NSSearchPathDirectory::TrashDirectory,
                    NSSearchPathDomainMask::UserDomainMask,
                    Some(&url),
                    create,
                )
                .map(|result| url_path(&result))
                .map_err(|e| format!("macOS Trash is unavailable ({e})."))
        })?;
        let target = storage::directory_guard(&trash)?;
        if source.metadata().map_err(|e| e.to_string())?.dev()
            != target.metadata().map_err(|e| e.to_string())?.dev()
        {
            return Err("macOS Trash is on a different volume. The file was retained.".into());
        }
        fs::canonicalize(trash).map_err(|e| e.to_string())
    }

    pub fn planned_receipt(path: &Path) -> Result<String, String> {
        let parent = path.parent().ok_or("The safety file has no folder.")?;
        let name = path.file_name().ok_or("The safety file has no filename.")?;
        let expected = trash_directory(parent, true)?.join(name);
        match fs::symlink_metadata(&expected) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => expected
                .into_os_string()
                .into_string()
                .map_err(|_| "The macOS Trash path is not valid UTF-8.".into()),
            Err(e) => Err(format!(
                "Cannot check the planned macOS Trash location: {e}"
            )),
            Ok(_) => Err(
                "The planned macOS Trash location is already occupied. The file was retained."
                    .into(),
            ),
        }
    }

    pub fn trash(path: &Path, hash: &str, identity: &str) -> Result<String, String> {
        let mut source = storage::locked_read(path, false)?;
        if storage::file_identity(&source)? != identity || storage::hash(&mut source)? != hash {
            return Err("The safety file changed before moving to Trash. It was retained.".into());
        }
        let receipt = autoreleasepool(|_| {
            let url = url(path, false)?;
            let mut result = None;
            NSFileManager::defaultManager()
                .trashItemAtURL_resultingItemURL_error(&url, Some(&mut result))
                .map_err(|e| format!("macOS could not move the file to Trash ({e})."))?;
            result
                .as_deref()
                .map(url_path)
                .ok_or_else(|| "macOS returned no Trash location.".to_string())
        })?;
        let mut trashed = storage::locked_read(&receipt, false)?;
        if storage::file_identity(&trashed)? != identity || storage::hash(&mut trashed)? != hash {
            return Err("The macOS Trash receipt did not match the safety file. Inspect Trash before further cleanup.".into());
        }
        receipt
            .into_os_string()
            .into_string()
            .map_err(|_| "The macOS Trash path is not valid UTF-8.".into())
    }
}
#[cfg(windows)]
fn shell_recycle(path: &Path, hash: &str) -> Result<String, String> {
    use windows::{
        core::HSTRING,
        Win32::{
            System::Com::{
                CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED,
            },
            UI::Shell::{
                BHID_Transfer, FOLDERID_RecycleBinFolder, IShellItem, ITransferSource,
                SHCreateItemFromParsingName, SHGetKnownFolderItem, KF_FLAG_DEFAULT,
                SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
            },
        },
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let err = |e: windows::core::Error| {
        format!(
            "Windows could not confirm recycling ({}). No permanent-delete fallback was attempted.",
            e.code()
        )
    };
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(err)?;
        let _apartment = Apartment;
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };
        // Shell needs delete sharing for its move, but all writes stay denied.
        let mut pinned = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|e| e.to_string())?;
        if crate::scanner::is_link(path) || crate::storage::hash(&mut pinned)? != hash {
            return Err("The file changed before recycling. It was retained.".into());
        }
        let name = HSTRING::from(crate::scanner::explorer_path(&path.to_string_lossy()));
        let item: IShellItem =
            SHCreateItemFromParsingName(&name, None::<&IBindCtx>).map_err(err)?;
        let parent = item.GetParent().map_err(err)?;
        let source: ITransferSource = parent
            .BindToHandler(None::<&IBindCtx>, &BHID_Transfer)
            .map_err(err)?;
        let bin: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None).map_err(err)?;
        // This method only recycles. Unsupported volumes/operations fail here;
        // there is deliberately no DeleteItem or RemoveItem fallback.
        let recycled = source.RecycleItem(&item, &bin, 0).map_err(err)?;
        let location = recycled
            .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
            .map_err(err)?;
        let receipt = location
            .to_string()
            .map_err(|_| "The Recycle Bin returned an invalid receipt.".to_string());
        CoTaskMemFree(Some(location.0.cast()));
        let physical = recycled.GetDisplayName(SIGDN_FILESYSPATH).map_err(err)?;
        let physical_path = physical
            .to_string()
            .map_err(|_| "The Recycle Bin returned an invalid physical location.".to_string());
        CoTaskMemFree(Some(physical.0.cast()));
        let physical_path = physical_path?;
        let mut actual = crate::storage::locked_read(Path::new(&physical_path), false)?;
        if crate::storage::hash(&mut actual)? != hash
            || crate::storage::file_identity(&actual)? != crate::storage::file_identity(&pinned)?
        {
            return Err("The Recycle Bin receipt did not match the guarded file. Inspect it before further cleanup.".into());
        }
        receipt
    }
}

#[cfg(all(test, windows))]
#[test]
#[ignore = "Explicit Windows Recycle Bin acceptance; only a disposable unique Markdown fixture"]
fn windows_recycles_one_disposable_file_without_permanent_delete_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(format!(
        "ContextDock_Recycle_Test_{}_v1.md",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&path, "Disposable ContextDock recycle acceptance marker.").unwrap();
    let hash =
        crate::storage::hash(&mut crate::storage::locked_read(&path, false).unwrap()).unwrap();
    NativeBin.volume(&path).unwrap();
    let receipt = NativeBin.recycle(&path, &hash, "").unwrap();
    assert!(!path.exists());
    assert!(!receipt.is_empty());
    println!("Disposable file reached the Windows Recycle Bin with matching content.");
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn macos_rejects_non_apfs_volumes() {
    let volume = crate::storage::directory_guard(Path::new("/dev")).unwrap();
    assert!(macos::check_volume(&volume).unwrap_err().contains("APFS"));
}
