use std::{io, path::Path, sync::Arc};

use bridge::instance::InstanceID;

use crate::{BackendState, cloud_sync::SYNC_LOCK, recently_deleted};

/// Moves a screenshot of an instance to Recently deleted. Waits for a sync that is running.
pub async fn delete(backend: Arc<BackendState>, id: InstanceID, filename: Arc<str>) -> io::Result<()> {
    let _guard = SYNC_LOCK.lock().await;
    let folder = backend
        .instance_state
        .read()
        .instances
        .get(id)
        .map(|instance| instance.dot_minecraft_path.join("screenshots"));
    let folder = folder.ok_or_else(|| io::Error::other("The instance is gone"))?;
    if Path::new(&*filename).file_name().is_none_or(|name| name != &*filename) {
        return Err(io::Error::other("Not a screenshot"));
    }
    recently_deleted::move_in(&backend.directories, &folder.join(&*filename)).map(|_| ())
}
