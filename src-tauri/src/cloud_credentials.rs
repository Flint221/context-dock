//! Secrets stay in native memory and the platform credential vault.
use zeroize::Zeroizing;
pub fn validate(key: String) -> Result<Zeroizing<String>, String> {
    let key = Zeroizing::new(key);
    if !(20..=4096).contains(&key.len()) || !key.bytes().all(|b| (33..127).contains(&b)) {
        return Err("Enter a valid API key without whitespace.".into());
    }
    Ok(key)
}
#[cfg(windows)]
mod windows {
    use super::*;
    use windows_sys::Win32::Security::Credentials::*;
    fn target(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(Some(0)).collect()
    }
    pub fn read_named(name: &str) -> Result<Option<Zeroizing<String>>, String> {
        let mut credential = std::ptr::null_mut();
        unsafe {
            if CredReadW(target(name).as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
                if windows_sys::Win32::Foundation::GetLastError() == 1168 {
                    return Ok(None);
                }
                return Err("Windows Credential Manager could not be read.".into());
            }
            let c = &*credential;
            let bytes =
                std::slice::from_raw_parts_mut(c.CredentialBlob, c.CredentialBlobSize as usize);
            let result = String::from_utf8(bytes.to_vec())
                .map(Zeroizing::new)
                .map_err(|_| "Saved credential is invalid.".into());
            zeroize::Zeroize::zeroize(bytes);
            CredFree(credential.cast());
            result.map(Some)
        }
    }
    pub fn save_named(target_name: &str, key: &str) -> Result<(), String> {
        if key.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err("The credential exceeds the Windows vault size limit.".into());
        }
        let mut name = target(target_name);
        let c = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: key.len() as u32,
            CredentialBlob: key.as_ptr() as *mut u8,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        if unsafe { CredWriteW(&c, 0) } == 0 {
            return Err("Windows Credential Manager could not save the key.".into());
        }
        Ok(())
    }
    pub fn delete_named(name: &str) -> Result<(), String> {
        if unsafe { CredDeleteW(target(name).as_ptr(), CRED_TYPE_GENERIC, 0) } == 0
            && unsafe { windows_sys::Win32::Foundation::GetLastError() } != 1168
        {
            return Err("Windows Credential Manager could not remove the key.".into());
        }
        Ok(())
    }
}
#[cfg(windows)]
pub use windows::*;
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use security_framework::passwords::{
        delete_generic_password, generic_password, set_generic_password, PasswordOptions,
    };
    const ACCOUNT: &str = "ContextDock";
    const ITEM_NOT_FOUND: i32 = -25300;

    pub fn read_named(service: &str) -> Result<Option<Zeroizing<String>>, String> {
        match generic_password(PasswordOptions::new_generic_password(service, ACCOUNT)) {
            Ok(bytes) => {
                let bytes = Zeroizing::new(bytes);
                let value = std::str::from_utf8(&bytes)
                    .map_err(|_| "The saved Keychain credential is invalid.")?;
                Ok(Some(Zeroizing::new(value.to_owned())))
            }
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(None),
            Err(error) => Err(format!(
                "Could not read the ContextDock Keychain item ({error})."
            )),
        }
    }
    pub fn save_named(service: &str, value: &str) -> Result<(), String> {
        set_generic_password(service, ACCOUNT, value.as_bytes())
            .map_err(|error| format!("Could not save the ContextDock Keychain item ({error})."))
    }
    pub fn delete_named(service: &str) -> Result<(), String> {
        match delete_generic_password(service, ACCOUNT) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(()),
            Err(error) => Err(format!(
                "Could not remove the ContextDock Keychain item ({error})."
            )),
        }
    }
}
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(not(any(windows, target_os = "macos")))]
pub fn read_named(_: &str) -> Result<Option<Zeroizing<String>>, String> {
    Ok(None)
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn save_named(_: &str, _: &str) -> Result<(), String> {
    Err("Windows Credential Manager is required.".into())
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn delete_named(_: &str) -> Result<(), String> {
    Ok(())
}
pub fn read() -> Result<Option<Zeroizing<String>>, String> {
    read_named("ContextDock.OpenAI")
}
pub fn save(key: &str) -> Result<(), String> {
    save_named("ContextDock.OpenAI", key)
}
pub fn delete() -> Result<(), String> {
    delete_named("ContextDock.OpenAI")
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore = "Uses a unique disposable item in the host's login Keychain"]
fn macos_keychain_round_trip() {
    struct Item(String);
    impl Drop for Item {
        fn drop(&mut self) {
            let _ = delete_named(&self.0);
        }
    }
    let item = Item(format!("ContextDock.KeychainTest.{}", uuid::Uuid::new_v4()));
    assert!(read_named(&item.0).unwrap().is_none());
    save_named(&item.0, "disposable test secret").unwrap();
    assert_eq!(
        read_named(&item.0).unwrap().unwrap().as_str(),
        "disposable test secret"
    );
    save_named(&item.0, "updated test secret").unwrap();
    assert_eq!(
        read_named(&item.0).unwrap().unwrap().as_str(),
        "updated test secret"
    );
    delete_named(&item.0).unwrap();
    assert!(read_named(&item.0).unwrap().is_none());
}
