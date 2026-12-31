use super::*;
use crate::{ClientDeviceCredential, Uuid, generate_credential};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
struct StoredDevice<'a> {
    id: Uuid,
    token: Cow<'a, str>,
    pending: bool,
}

impl SessionStore {
    fn device_path(&self, origin: &ApiOrigin, account: Uuid) -> PathBuf {
        let hash = Sha256::digest(origin.to_string().as_bytes());
        let mut file = self.path.file_name().unwrap_or_default().to_owned();
        file.push(format!(".device.{hash:x}.{account}"));
        self.path.with_file_name(file)
    }

    pub(crate) fn prepare_device(
        &self,
        origin: &ApiOrigin,
        account: Uuid,
    ) -> Result<(ClientDeviceCredential, bool), StoreError> {
        let _lock = self.lock(true)?;
        let path = self.device_path(origin, account);
        if let Some(device) = read_device(&path)? {
            return Ok(device);
        }
        let token = generate_credential(CredentialKind::ClientDevice)
            .map_err(|_| StoreError::UnwritableSession)?;
        let device = ClientDeviceCredential::new(Uuid::new_v4(), token)
            .map_err(|_| StoreError::InvalidSession)?;
        // Persist the proof before opening a request that could commit. A
        // competing process or an uncertain reply reuses this same device.
        write_device(&path, &device, true)?;
        Ok((device, true))
    }

    pub(crate) fn confirm_device(
        &self,
        origin: &ApiOrigin,
        account: Uuid,
        id: Uuid,
    ) -> Result<(), StoreError> {
        let _lock = self.lock(true)?;
        let path = self.device_path(origin, account);
        let (device, pending) = read_device(&path)?
            .filter(|(device, _)| device.id == id)
            .ok_or(StoreError::InvalidSession)?;
        if pending {
            write_device(&path, &device, false)?;
        }
        Ok(())
    }

    /// Forget a removed device only if the stored proof still names it.
    pub fn forget_client_device(
        &self,
        origin: &ApiOrigin,
        account: Uuid,
        id: Uuid,
    ) -> Result<(), StoreError> {
        let _lock = self.lock(true)?;
        let path = self.device_path(origin, account);
        if read_device(&path)?.is_some_and(|(device, _)| device.id == id) {
            fs::remove_file(path).map_err(|_| StoreError::UnremovableSession)?;
        }
        Ok(())
    }
}

fn read_device(path: &Path) -> Result<Option<(ClientDeviceCredential, bool)>, StoreError> {
    let text = match read_private(path, Checked::Directory) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(StoreError::UnreadableSession),
    };
    let StoredDevice { id, token, pending } =
        serde_json::from_str(&text).map_err(|_| StoreError::InvalidSession)?;
    let device = ClientDeviceCredential::new(id, Secret::new(token.into_owned()))
        .map_err(|_| StoreError::InvalidSession)?;
    Ok(Some((device, pending)))
}

fn write_device(
    path: &Path,
    device: &ClientDeviceCredential,
    pending: bool,
) -> Result<(), StoreError> {
    let bytes = Zeroizing::new(
        serde_json::to_vec(&StoredDevice {
            id: device.id,
            token: device.token().expose().into(),
            pending,
        })
        .map_err(|_| StoreError::UnwritableSession)?,
    );
    write_private(path, &bytes).map_err(|_| StoreError::UnwritableSession)
}
