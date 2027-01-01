//! Immutable credential files. Ordinary SQLite snapshots contain only opaque references.
//! The host must keep the private directory out of exports and general backups.
use super::{LlmConfig, Store, StoreError};
use crate::store::generate_uuid_v4;
use std::{fs, io::Write, path::PathBuf};

fn path(store: &Store, id: &str, create: bool) -> Result<PathBuf, StoreError> {
    if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(StoreError::Io("模型凭据引用无效".into()));
    }
    let dir = store.db_path.with_file_name(".secrets");
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(e) = builder.create(&dir) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(e.into());
            }
        }
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() {
        return Err(StoreError::Io("模型凭据目录无效".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || meta.uid() != store.db_path.metadata()?.uid() {
            return Err(StoreError::Io("模型凭据目录权限过宽或所有者不符".into()));
        }
    }
    Ok(dir.join(format!("model-{id}")))
}

pub(super) fn write(store: &Store, cfg: &LlmConfig) -> Result<String, StoreError> {
    let id = generate_uuid_v4();
    let file = path(store, &id, true)?;
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // Bind the secret to the exact saved target even when a DB snapshot is restored or edited.
    let data = serde_json::to_vec(&(&cfg.provider, cfg.effective_base_url(), &cfg.api_key))
        .map_err(|_| StoreError::Io("模型凭据编码失败".into()))?;
    #[cfg(windows)]
    let data = dpapi(&data, true)?;
    let mut handle = options.create_new(true).write(true).open(&file)?;
    let result = (|| {
        handle.write_all(&data)?;
        handle.sync_all()?;
        drop(handle);
        #[cfg(unix)]
        fs::File::open(file.parent().unwrap())?.sync_all()?;
        let key = read(store, &id, cfg)?;
        if key != cfg.api_key {
            return Err(StoreError::Io("模型凭据写入校验失败".into()));
        }
        Ok(id)
    })();
    if result.is_err() {
        let _ = fs::remove_file(file);
    }
    result
}

pub(super) fn read(store: &Store, id: &str, cfg: &LlmConfig) -> Result<String, StoreError> {
    let file = path(store, id, false)?;
    let meta = file.symlink_metadata()?;
    if !meta.is_file() {
        return Err(StoreError::Io("模型凭据文件无效".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || meta.uid() != store.db_path.metadata()?.uid() {
            return Err(StoreError::Io("模型凭据权限过宽或所有者不符".into()));
        }
    }
    let data = fs::read(file)?;
    #[cfg(windows)]
    let data = dpapi(&data, false)?;
    let (provider, url, key): (String, String, String) =
        serde_json::from_slice(&data).map_err(|_| StoreError::Io("模型凭据损坏".into()))?;
    if provider != cfg.provider || url != cfg.effective_base_url() || key.trim().is_empty() {
        return Err(StoreError::Io("模型凭据与目标不符".into()));
    }
    Ok(key)
}

pub(super) fn remove(store: &Store, id: &str) -> Result<(), StoreError> {
    if !store.db_path.with_file_name(".secrets").try_exists()? {
        return Ok(());
    }
    match fs::remove_file(path(store, id, false)?) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, StoreError> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    let input = CRYPT_INTEGER_BLOB {
        cbData: data
            .len()
            .try_into()
            .map_err(|_| StoreError::Io("模型凭据过大".into()))?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI borrows the input only for this call. Copy its output and release it with LocalFree.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 || output.pbData.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}
