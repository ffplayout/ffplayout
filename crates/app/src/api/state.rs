use std::sync::Arc;

use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::db::storage::Pool;
use crate::{
    api::file_access::FileAccessState,
    file::catalog_import::CatalogImports,
    player::controller::ChannelController,
    sse::{SseAuthState, broadcast::Broadcaster},
    utils::{mail::MailQueue, system::SystemStat},
};

#[derive(Clone)]
pub struct AppState {
    pub auth_state: Arc<SseAuthState>,
    pub broadcaster: Arc<Broadcaster>,
    pub controller: Arc<RwLock<ChannelController>>,
    pub catalog_imports: Arc<CatalogImports>,
    pub file_access: Arc<FileAccessState>,
    pub mail_queues: Arc<Mutex<Vec<Arc<Mutex<MailQueue>>>>>,
    pub pool: Pool,
    pub shutdown: CancellationToken,
    pub system: SystemStat,
}
