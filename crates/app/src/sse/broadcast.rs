use std::{
    collections::{HashMap, hash_map::Entry},
    convert::Infallible,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use axum::response::{
    IntoResponse,
    sse::{Event, KeepAlive, Sse},
};
use serde_json::{Map, Value, json};
use tokio::{
    sync::{Mutex, mpsc},
    time::{MissedTickBehavior, interval},
};
use tokio_stream::wrappers::ReceiverStream;

use crate::{
    player::{controller::ChannelManager, utils::get_data_map},
    sse::Endpoint,
    utils::system::SystemStat,
};

fn playout_status_message(mut media: Map<String, Value>, running: bool) -> String {
    if running {
        return serde_json::to_string(&media).unwrap_or_default();
    }
    let mut inputs = media.remove("ingest_inputs").unwrap_or_else(|| json!([]));
    if let Some(inputs) = inputs.as_array_mut() {
        for input in inputs {
            input["ready"] = json!(false);
            input["selected"] = json!(false);
            input["session"] = json!("");
            input["listener_phase"] = json!("stopped");
            input["last_error"] = serde_json::Value::Null;
        }
    }

    json!({ "running": false, "ingest_inputs": inputs }).to_string()
}

#[derive(Debug, Clone)]
struct Client {
    manager: ChannelManager,
    endpoint: Endpoint,
    audio_meter: bool,
    sender: mpsc::Sender<Result<Event, Infallible>>,
}

impl Client {
    fn new(
        manager: ChannelManager,
        endpoint: Endpoint,
        audio_meter: bool,
        sender: mpsc::Sender<Result<Event, Infallible>>,
    ) -> Self {
        Self {
            manager,
            endpoint,
            audio_meter,
            sender,
        }
    }

    fn manager_key(&self) -> ManagerKey {
        (
            self.manager.id,
            Arc::as_ptr(&self.manager.is_alive) as usize,
        )
    }
}

fn try_send_event(sender: &mpsc::Sender<Result<Event, Infallible>>, event: Event) -> bool {
    sender.try_send(Ok(event)).is_ok()
}

#[derive(Clone)]
pub struct Broadcaster {
    inner: Arc<Mutex<BroadcasterInner>>,
    pub system: SystemStat,
}

#[derive(Debug, Clone, Default)]
struct BroadcasterInner {
    clients: Vec<Client>,
}

const PLAYOUT_INTERVAL: Duration = Duration::from_millis(250);
const SYSTEM_INTERVAL: Duration = Duration::from_secs(1);

type ManagerKey = (i32, usize);
type PlayoutMessages = HashMap<ManagerKey, String>;

impl Broadcaster {
    /// Constructs a broadcaster and starts both update loops.
    pub fn create(system: SystemStat) -> Arc<Self> {
        let this = Arc::new(Self {
            inner: Arc::new(Mutex::new(BroadcasterInner::default())),
            system,
        });

        let playout = Arc::clone(&this);
        let system = Arc::clone(&this);

        tokio::spawn(Box::pin(async move {
            let mut interval = interval(PLAYOUT_INTERVAL);
            let mut messages = PlayoutMessages::new();

            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

            loop {
                interval.tick().await;
                playout.broadcast_playout(&mut messages).await;
            }
        }));

        // Filesystem queries can block on remote mounts. Keep them out of the
        // playout loop and let at most one system sample run at a time.
        tokio::spawn(Box::pin(async move {
            let mut interval = interval(SYSTEM_INTERVAL);

            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

            loop {
                interval.tick().await;
                system.broadcast_system().await;
            }
        }));

        this
    }

    /// Registers client with broadcaster, returning an SSE response body.
    pub async fn new_client(
        &self,
        manager: ChannelManager,
        endpoint: Endpoint,
        audio_meter: bool,
    ) -> impl IntoResponse {
        let (tx, rx) = mpsc::channel(10);

        tx.send(Ok(Event::default().data("connected")))
            .await
            .unwrap();

        if audio_meter {
            manager.loudness_meter.subscribe();
        }
        let client = Client::new(manager, endpoint, audio_meter, tx);
        self.inner.lock().await.clients.push(client);

        Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default())
    }

    async fn clients_for(&self, endpoint: Endpoint) -> Vec<Client> {
        self.inner
            .lock()
            .await
            .clients
            .iter()
            .filter(|client| client.endpoint == endpoint)
            .cloned()
            .collect()
    }

    async fn broadcast_playout(&self, messages: &mut PlayoutMessages) {
        let clients = self.clients_for(Endpoint::Playout).await;
        let mut failed_clients = Vec::new();

        for client in clients {
            // Distinguish an old subscription from a replacement manager
            // that happens to have the same channel ID.
            let message = match messages.entry(client.manager_key()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let media = get_data_map(&client.manager).await;
                    let running = client.manager.is_alive.load(Ordering::SeqCst);

                    entry.insert(playout_status_message(media, running))
                }
            };

            if !try_send_event(&client.sender, Event::default().data(message)) {
                failed_clients.push(client.sender);
            }
        }

        messages.clear();
        self.remove_failed_clients(failed_clients).await;
    }

    async fn broadcast_system(&self) {
        let clients = self.clients_for(Endpoint::System).await;
        let mut storage_paths = HashMap::new();
        let mut failed_clients = Vec::new();

        for client in &clients {
            if let Entry::Vacant(entry) = storage_paths.entry(client.manager_key()) {
                entry.insert(client.manager.config.read().await.channel.storage.clone());
            }
        }

        let messages: HashMap<_, _> = self
            .system
            .stats_for_paths(storage_paths.values().cloned().collect())
            .await
            .into_iter()
            .map(|(path, stat)| (path, stat.to_string()))
            .collect();

        for client in clients {
            let message = storage_paths
                .get(&client.manager_key())
                .and_then(|path| messages.get(path));

            if client.sender.is_closed()
                || message.is_some_and(|message| {
                    !try_send_event(&client.sender, Event::default().data(message))
                })
            {
                failed_clients.push(client.sender);
            }
        }

        self.remove_failed_clients(failed_clients).await;
    }

    async fn remove_failed_clients(
        &self,
        failed_clients: Vec<mpsc::Sender<Result<Event, Infallible>>>,
    ) {
        if failed_clients.is_empty() {
            return;
        }

        let mut inner = self.inner.lock().await;
        inner.clients.retain(|client| {
            let remove = failed_clients
                .iter()
                .any(|failed| failed.same_channel(&client.sender));
            if remove && client.audio_meter {
                client.manager.loudness_meter.unsubscribe();
            }
            !remove
        });
    }
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;

    use crate::test_support::channel_manager;

    use super::*;

    #[tokio::test]
    async fn system_tick_shares_host_measurements_across_subscribers() {
        let (manager, _) = channel_manager().await;
        let (other, _) = channel_manager().await;
        let broadcaster = Broadcaster {
            inner: Arc::new(Mutex::new(BroadcasterInner::default())),
            system: SystemStat::new(),
        };
        let mut streams = Vec::new();

        for viewer in [manager.clone(), manager, other] {
            let response = broadcaster
                .new_client(viewer, Endpoint::System, false)
                .await;
            let mut stream = response.into_response().into_body().into_data_stream();

            assert_eq!(stream.next().await.unwrap().unwrap(), "data: connected\n\n");
            streams.push(stream);
        }

        broadcaster.broadcast_system().await;

        let mut stats = Vec::new();

        for mut stream in streams {
            let event = stream.next().await.unwrap().unwrap();
            let data = std::str::from_utf8(&event)
                .unwrap()
                .strip_prefix("data: ")
                .unwrap();
            let stat: Value = serde_json::from_str(data.trim_end()).unwrap();

            stats.push(stat);
        }

        assert_eq!(stats[0], stats[1]);
        assert!(stats[0]["sample_time_ms"].as_u64().is_some());

        for metric in ["sample_time_ms", "cpu", "load", "memory", "network", "swap"] {
            assert!(stats[0].get(metric).is_some());
            assert_eq!(stats[0][metric], stats[2][metric]);
        }
    }

    #[tokio::test]
    async fn playout_tick_shares_status_for_viewers_of_the_same_manager() {
        let (manager, _) = channel_manager().await;
        let (replacement, _) = channel_manager().await;
        let broadcaster = Broadcaster {
            inner: Arc::new(Mutex::new(BroadcasterInner::default())),
            system: SystemStat::new(),
        };

        manager.is_alive.store(true, Ordering::SeqCst);

        let mut streams = Vec::new();
        for viewer in [manager.clone(), manager, replacement] {
            let response = broadcaster
                .new_client(viewer, Endpoint::Playout, false)
                .await;
            let mut stream = response.into_response().into_body().into_data_stream();

            assert_eq!(stream.next().await.unwrap().unwrap(), "data: connected\n\n");
            streams.push(stream);
        }

        let mut messages = PlayoutMessages::new();

        broadcaster.broadcast_playout(&mut messages).await;

        let first = streams[0].next().await.unwrap().unwrap();
        let second = streams[1].next().await.unwrap().unwrap();
        let replaced = streams[2].next().await.unwrap().unwrap();

        assert_eq!(first, second);
        assert!(std::str::from_utf8(&first).unwrap().contains("\"elapsed\""));
        assert!(
            std::str::from_utf8(&replaced)
                .unwrap()
                .contains("\"running\":false")
        );
        assert!(messages.is_empty());
    }

    #[tokio::test]
    async fn blocked_system_collection_does_not_delay_playout_updates() {
        let (system_manager, _) = channel_manager().await;
        let (playout_manager, _) = channel_manager().await;
        let config = Arc::clone(&system_manager.config);
        let _blocked = config.write().await;
        let broadcaster = Broadcaster::create(SystemStat::new());
        let system = broadcaster
            .new_client(system_manager, Endpoint::System, false)
            .await;
        let playout = broadcaster
            .new_client(playout_manager, Endpoint::Playout, false)
            .await;
        let mut stream = playout.into_response().into_body().into_data_stream();

        assert_eq!(stream.next().await.unwrap().unwrap(), "data: connected\n\n");

        tokio::time::timeout(Duration::from_secs(3), async {
            // Keep reading past the first scheduled system tick with the system
            // subscriber connected and its storage configuration still locked.
            for _ in 0..6 {
                let event = stream.next().await.unwrap().unwrap();

                assert!(
                    std::str::from_utf8(&event)
                        .unwrap()
                        .contains("\"running\":false")
                );
            }
        })
        .await
        .expect("playout updates should continue during a stalled system sample");

        drop(system);
    }

    #[test]
    fn stopped_playout_still_reports_input_labels_without_a_live_signal() {
        let media = json!({ "audio": { "rms": -5 }, "ingest_inputs": [{
            "id": 3, "name": "Renamed input", "auto_takeover": false,
            "ready": true, "selected": true, "session": "old-session",
            "listener_phase": "retrying", "last_error": "address_in_use"
        }] })
        .as_object()
        .unwrap()
        .clone();
        let message: Value =
            serde_json::from_str(&playout_status_message(media.clone(), false)).unwrap();
        assert_eq!(message["running"], false);
        assert_eq!(message["ingest_inputs"][0]["name"], "Renamed input");
        assert_eq!(message["ingest_inputs"][0]["ready"], false);
        assert_eq!(message["ingest_inputs"][0]["selected"], false);
        assert_eq!(message["ingest_inputs"][0]["session"], "");
        assert_eq!(message["ingest_inputs"][0]["listener_phase"], "stopped");
        assert!(message["ingest_inputs"][0]["last_error"].is_null());
        assert!(message.get("audio").is_none());
        let running: Value =
            serde_json::from_str(&playout_status_message(media.clone(), true)).unwrap();
        assert_eq!(running, json!(media));
    }

    #[test]
    fn full_client_queue_is_rejected_without_waiting() {
        let (sender, _receiver) = mpsc::channel(1);

        assert!(try_send_event(&sender, Event::default().data("first")));
        assert!(!try_send_event(&sender, Event::default().data("second")));
    }

    #[test]
    fn closed_client_queue_is_rejected() {
        let (sender, receiver) = mpsc::channel(1);
        drop(receiver);

        assert!(!try_send_event(&sender, Event::default().data("event")));
    }
}
